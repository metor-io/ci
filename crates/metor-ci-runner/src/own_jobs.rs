//! The own-jobs watch (plan 05 §4.4): one watch on `runner_id = me` feeds every job actor the
//! newest version of its job. The filter covers `claimed`, `running` and `cancelling`, and the
//! watch also reports the event that leaves it (D26), so actors see their job turn terminal. A
//! deleted job's channel is closed instead.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt;
use metor_ci_client::Backoff;
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Event, Job, JobId, Object, RunnerId};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{ControlPlane, get_job_retrying};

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

    /// Closes the channel for `id`; its actor sees the events end.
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
/// terminal, or was deleted, while the watch was down.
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
                    match ev {
                        Event::Create { object, .. } | Event::Update { object, .. } => {
                            router.route(&object)
                        }
                        Event::Delete { id, .. } => router.remove(id),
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
            let (jobs, as_of) = match cp.list_jobs(filter.clone()).await {
                Ok(listed) => listed,
                Err(e) => {
                    tracing::warn!(error = %e, "listing own jobs failed");
                    continue;
                }
            };
            jobs.iter().for_each(|j| router.route(j));
            // A routed job missing from the list left the filter: its actor must see the final
            // object, so the read retries until it answers or the runner stops.
            let missing = router
                .ids()
                .into_iter()
                .filter(|id| jobs.iter().all(|j| j.id != *id));
            for id in missing {
                let read = tokio::select! {
                    _ = stop.cancelled() => return,
                    res = get_job_retrying(&cp, id) => res,
                };
                match read {
                    Ok(j) => router.route(&j),
                    Err(e) if e.is_not_found() => router.remove(id),
                    Err(e) => tracing::warn!(job = %id, error = %e, "re-reading an own job failed"),
                }
            }
            since = as_of;
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metor_ci_types::{Actor, JobFailure, JobState};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::fake::{FakeCp, job_spec, net_err, task};

    const ME: RunnerId = RunnerId(42);

    struct Watching {
        cp: FakeCp,
        job: Object<Job>,
        router: Router,
        events: watch::Receiver<Object<Job>>,
        stop: CancellationToken,
        watcher: JoinHandle<()>,
    }

    /// A job claimed by `ME`, routed, with the watcher running and subscribed.
    async fn watching() -> Watching {
        let cp = FakeCp::default();
        cp.set_me(ME);
        let mut job = cp.insert_job(job_spec(vec![task("a", &[])]));
        job.spec.state = JobState::Claimed {
            runner_id: ME,
            claimed_at: Default::default(),
        };
        let job = cp.write(Actor::Runner(ME), &job).unwrap();
        let router = Router::default();
        let events = router.register(&job);
        let stop = CancellationToken::new();
        let watcher = tokio::spawn(run(
            cp.clone(),
            ME,
            job.version,
            router.clone(),
            stop.clone(),
        ));
        tokio::task::yield_now().await;
        Watching {
            cp,
            job,
            router,
            events,
            stop,
            watcher,
        }
    }

    impl Watching {
        /// Fails the watch, then changes the job while it is down.
        fn fail_watch_then(&self, f: impl FnOnce(&FakeCp, &Object<Job>)) {
            self.cp.resync();
            f(&self.cp, &self.job);
        }

        async fn stop(self) {
            self.stop.cancel();
            self.watcher.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn rereads_terminal_job_until_the_read_succeeds() {
        let mut w = watching().await;
        w.fail_watch_then(|cp, job| {
            let mut reaped = job.clone();
            reaped.spec.state = JobState::Failed {
                runner_id: None,
                started_at: None,
                reason: JobFailure::RunnerLost,
                finished_at: Default::default(),
            };
            cp.write(Actor::Server, &reaped).unwrap();
            cp.lock().job_errors.extend([net_err(), net_err()]);
        });
        tokio::time::timeout(Duration::from_secs(120), w.events.changed())
            .await
            .expect("the actor learns the job ended")
            .unwrap();
        assert!(w.events.borrow().spec.state.is_terminal());
        assert_eq!(w.cp.lock().job_gets, 3, "two failures, then success");
        w.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn deleted_job_is_dropped_from_the_router() {
        let mut w = watching().await;
        w.fail_watch_then(|cp, job| {
            cp.lock().jobs.remove(&job.id);
        });
        tokio::time::timeout(Duration::from_secs(120), w.events.changed())
            .await
            .expect("the channel closes")
            .expect_err("no object is routed for a deleted job");
        assert!(w.router.ids().is_empty());
        w.stop().await;
    }
}
