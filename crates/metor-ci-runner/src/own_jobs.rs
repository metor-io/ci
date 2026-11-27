//! The own-jobs watch (plan 05 §4.4): one watch on `runner_id = me` feeds every job actor the
//! newest version of its job. The filter covers `claimed`, `running` and `cancelling`, and the
//! watch also reports the event that leaves it (D26), so actors see their job turn terminal.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt;
use metor_ci_client::Backoff;
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Job, JobId, Object, RunnerId};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::ControlPlane;

/// Each live actor's event channel. A channel holds only the newest version; events for jobs
/// without an actor are dropped.
#[derive(Clone, Default)]
pub(crate) struct Router {
    inner: Arc<Mutex<HashMap<JobId, watch::Sender<Object<Job>>>>>,
}

impl Router {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<JobId, watch::Sender<Object<Job>>>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the channel for `job`, starting at `job`.
    pub(crate) fn register(&self, job: &Object<Job>) -> watch::Receiver<Object<Job>> {
        let (tx, rx) = watch::channel(job.clone());
        self.lock().insert(job.id, tx);
        rx
    }

    fn ids(&self) -> Vec<JobId> {
        self.lock().keys().copied().collect()
    }

    pub(crate) fn remove(&self, id: JobId) {
        self.lock().remove(&id);
    }

    /// Delivers `obj` if an actor owns it and it is newer than the last delivery.
    pub(crate) fn route(&self, obj: &Object<Job>) {
        if let Some(tx) = self.lock().get(&obj.id) {
            tx.send_if_modified(|cur| {
                let newer = obj.version > cur.version;
                if newer {
                    *cur = obj.clone();
                }
                newer
            });
        }
    }
}

/// Routes this runner's job events from `since` until `stop`. After a watch failure it re-lists
/// with backoff and re-reads any routed job the list no longer contains, since that job turned
/// terminal while the watch was down.
pub(crate) async fn run<C: ControlPlane>(
    cp: C,
    me: RunnerId,
    mut since: i64,
    router: Router,
    stop: CancellationToken,
) {
    let filter = JobFilter {
        runner_id: Some(me),
        ..Default::default()
    };
    let mut backoff = Backoff::default();
    loop {
        let mut watch = cp.watch_jobs(filter.clone(), Some(since));
        loop {
            let ev = tokio::select! {
                _ = stop.cancelled() => return,
                ev = watch.next() => ev,
            };
            match ev {
                Some(Ok(ev)) => {
                    backoff.reset();
                    if let Some(obj) = ev.object() {
                        router.route(obj);
                    }
                }
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "own-jobs watch failed; re-listing");
                    break;
                }
                None => break,
            }
        }
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = backoff.sleep() => {}
            }
            match cp.list_jobs(filter.clone()).await {
                Ok((jobs, as_of)) => {
                    jobs.iter().for_each(|j| router.route(j));
                    // Jobs that left the filter (terminal) are missing from the list.
                    for id in router
                        .ids()
                        .into_iter()
                        .filter(|id| jobs.iter().all(|j| j.id != *id))
                    {
                        if let Ok(j) = cp.job(id).await {
                            router.route(&j);
                        }
                    }
                    since = as_of;
                    break;
                }
                Err(e) => tracing::warn!(error = %e, "listing own jobs failed"),
            }
        }
    }
}
