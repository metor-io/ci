//! The own-jobs watcher (plan 05 §4.4): routes `runner_id = me` events to job actors.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Job, JobId, Object, RunnerId};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{Backoff, ControlPlane};

/// Each live actor's event channel, which keeps only the newest version.
#[derive(Clone, Default)]
pub(crate) struct Router {
    inner: Arc<Mutex<HashMap<JobId, watch::Sender<Object<Job>>>>>,
}

impl Router {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<JobId, watch::Sender<Object<Job>>>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens a channel for `job`, starting at `job`.
    pub(crate) fn register(&self, job: &Object<Job>) -> watch::Receiver<Object<Job>> {
        let (tx, rx) = watch::channel(job.clone());
        self.map().insert(job.id, tx);
        rx
    }

    fn ids(&self) -> Vec<JobId> {
        self.map().keys().copied().collect()
    }

    pub(crate) fn remove(&self, id: JobId) {
        self.map().remove(&id);
    }

    /// Delivers `obj` if an actor owns it and it is newer than the last delivery.
    pub(crate) fn route(&self, obj: &Object<Job>) {
        if let Some(tx) = self.map().get(&obj.id) {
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

/// Watches this runner's jobs from `since` until `stop`, re-listing after any watch failure.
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
    let mut backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(30));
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
