//! Job acquisition (plan 05 §4.2–4.3): pending candidates oldest first, jitter, claim (D9, D44.8).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use metor_ci_client::Error as ClientError;
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Coded, Event, Job, JobId, JobState, JobStateKind, Object};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::api::{Backoff, ControlPlane, JobEvents};
use crate::metadata::Metadata;
use crate::own_jobs::Router;
use crate::registration::RunnerHandle;

/// Pending jobs this runner could claim, by id (ids follow creation order).
pub(crate) struct Candidates {
    by_id: BTreeMap<JobId, Object<Job>>,
    metadata: Metadata,
    mismatched: HashSet<JobId>,
}

impl Candidates {
    pub(crate) fn new(metadata: Metadata) -> Self {
        Self {
            by_id: BTreeMap::new(),
            metadata,
            mismatched: HashSet::new(),
        }
    }

    pub(crate) fn reset(&mut self, items: Vec<Object<Job>>) {
        self.by_id.clear();
        items.into_iter().for_each(|o| self.upsert(o));
    }

    pub(crate) fn apply(&mut self, ev: Event<Job>) {
        match ev {
            Event::Create { object, .. } | Event::Update { object, .. } => self.upsert(object),
            Event::Delete { id, .. } => self.remove(id),
        }
    }

    fn upsert(&mut self, obj: Object<Job>) {
        if obj.spec.state != JobState::Pending {
            return self.remove(obj.id);
        }
        if !obj.spec.runner_selector.matches(&self.metadata) {
            if self.mismatched.insert(obj.id) {
                tracing::debug!(job = %obj.id, "runner_selector does not match this runner");
            }
            return self.remove(obj.id);
        }
        self.by_id.insert(obj.id, obj);
    }

    pub(crate) fn remove(&mut self, id: JobId) {
        self.by_id.remove(&id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    pub(crate) fn first(&self) -> Option<&Object<Job>> {
        self.by_id.values().next()
    }

    pub(crate) fn get(&self, id: JobId) -> Option<&Object<Job>> {
        self.by_id.get(&id)
    }
}

/// A successfully claimed job, handed to the supervisor.
pub(crate) struct Claimed {
    pub job: Object<Job>,
    pub events: watch::Receiver<Object<Job>>,
    /// Holds one of `max_concurrent_jobs` slots until the actor ends.
    pub permit: OwnedSemaphorePermit,
}

pub(crate) struct Acquirer<C> {
    pub cp: C,
    pub handle: Arc<RunnerHandle>,
    pub slots: Arc<Semaphore>,
    pub jitter: Duration,
    pub router: Router,
    pub out: mpsc::Sender<Claimed>,
    pub stop: CancellationToken,
}

enum Step {
    Event(Option<Result<Box<Event<Job>>, ClientError>>),
    Slot(OwnedSemaphorePermit),
}

impl<C: ControlPlane> Acquirer<C> {
    fn filter() -> JobFilter {
        JobFilter {
            state: Some(vec![JobStateKind::Pending]),
            ..Default::default()
        }
    }

    /// Lists, watches and claims until `stop`. A claim in flight always completes.
    pub(crate) async fn run(self) {
        let mut cands = Candidates::new(self.handle.metadata.clone());
        let mut backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(30));
        'relist: loop {
            let listed = tokio::select! {
                _ = self.stop.cancelled() => return,
                res = self.cp.list_jobs(Self::filter()) => res,
            };
            let as_of = match listed {
                Ok((items, as_of)) => {
                    cands.reset(items);
                    as_of
                }
                Err(e) => {
                    tracing::warn!(error = %e, "listing pending jobs failed");
                    tokio::select! {
                        _ = self.stop.cancelled() => return,
                        _ = backoff.sleep() => continue 'relist,
                    }
                }
            };
            let mut watch = self.cp.watch_jobs(Self::filter(), Some(as_of));
            loop {
                let step = tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => return,
                    ev = watch.next() => Step::Event(ev.map(|r| r.map(Box::new))),
                    permit = self.slots.clone().acquire_owned(), if !cands.is_empty() => match permit {
                        Ok(p) => Step::Slot(p),
                        Err(_) => return,
                    },
                };
                let ok = match step {
                    Step::Event(ev) => on_event(&mut cands, ev.map(|r| r.map(|e| *e))),
                    Step::Slot(permit) => {
                        let delay = Duration::from_millis(rand::random_range(
                            0..=self.jitter.as_millis() as u64,
                        ));
                        self.claim(&mut cands, &mut watch, permit, delay, &mut backoff)
                            .await
                    }
                };
                if !ok {
                    tokio::select! {
                        _ = self.stop.cancelled() => return,
                        _ = backoff.sleep() => continue 'relist,
                    }
                }
            }
        }
    }

    /// Claims the oldest candidate after `delay`, unless it changed meanwhile. Returns false if
    /// the watch needs a re-list.
    pub(crate) async fn claim(
        &self,
        cands: &mut Candidates,
        watch: &mut JobEvents,
        permit: OwnedSemaphorePermit,
        delay: Duration,
        backoff: &mut Backoff,
    ) -> bool {
        let Some(picked) = cands.first().cloned() else {
            return true;
        };
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                _ = self.stop.cancelled() => return true,
                ev = watch.next() => if !on_event(cands, ev) { return false },
            }
        }
        if cands.get(picked.id).map(|o| o.version) != Some(picked.version) {
            return true;
        }
        let me = self.handle.id;
        let mut body = picked;
        body.spec.state = JobState::Claimed {
            runner_id: me,
            claimed_at: Default::default(),
        };
        let events = self.router.register(&body);
        let id = body.id;
        match self.cp.update_job(&body).await {
            Ok(job) if job.spec.state.owner() == Some(me) => {
                cands.remove(id);
                backoff.reset();
                self.router.route(&job);
                tracing::info!(job = %id, "claimed");
                if self
                    .out
                    .send(Claimed {
                        job,
                        events,
                        permit,
                    })
                    .await
                    .is_err()
                {
                    tracing::error!(job = %id, "supervisor gone; job left claimed");
                }
                return true;
            }
            Ok(_) => cands.remove(id),
            Err(e) if e.is_conflict() => {
                tracing::debug!(job = %id, "lost the claim race");
                cands.remove(id);
            }
            Err(e) if e.is_transient() => {
                tracing::warn!(job = %id, error = %e, "claim failed; retrying");
                self.router.remove(id);
                backoff.sleep().await;
                return true;
            }
            Err(e) => {
                if e.http_status() == 422 {
                    tracing::warn!(job = %id, error = %e, "claim rejected");
                }
                cands.remove(id);
            }
        }
        self.router.remove(id);
        true
    }
}

/// Applies a watch item; false means re-list.
fn on_event(cands: &mut Candidates, ev: Option<Result<Event<Job>, ClientError>>) -> bool {
    match ev {
        Some(Ok(ev)) => {
            cands.apply(ev);
            true
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "pending watch failed; re-listing");
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::{RunnerId, RunnerSelector};
    use serde_json::json;

    use super::*;
    use crate::fake::{FakeCp, api_err, job_spec, task};

    const ME: RunnerId = RunnerId(900);

    fn meta() -> Metadata {
        Metadata::from([("os".into(), json!("linux"))])
    }

    fn acquirer(cp: &FakeCp, slots: usize) -> (Acquirer<FakeCp>, mpsc::Receiver<Claimed>) {
        cp.set_me(ME);
        let (out, rx) = mpsc::channel(64);
        let handle = Arc::new(RunnerHandle {
            id: ME,
            name: "r".into(),
            metadata: meta(),
        });
        let a = Acquirer {
            cp: cp.clone(),
            handle,
            slots: Arc::new(Semaphore::new(slots)),
            jitter: Duration::ZERO,
            router: Router::default(),
            out,
            stop: CancellationToken::new(),
        };
        (a, rx)
    }

    fn pending(cp: &FakeCp) -> Object<Job> {
        cp.insert_job(job_spec(vec![task("a", &[])]))
    }

    #[test]
    fn candidates_oldest_first() {
        let cp = FakeCp::default();
        let (a, b, c) = (pending(&cp), pending(&cp), pending(&cp));
        let mut cands = Candidates::new(meta());
        cands.reset(vec![c, a.clone(), b]);
        assert_eq!(cands.first().map(|o| o.id), Some(a.id));
    }

    #[test]
    fn selector_mismatch_not_inserted() {
        let cp = FakeCp::default();
        let mut spec = job_spec(vec![task("a", &[])]);
        spec.runner_selector = RunnerSelector::exact("os", "macos");
        let j = cp.insert_job(spec);
        let mut cands = Candidates::new(meta());
        cands.apply(Event::Create { seq: 1, object: j });
        assert!(cands.is_empty());
    }

    #[test]
    fn leaving_pending_removes() {
        let cp = FakeCp::default();
        let j = pending(&cp);
        let mut cands = Candidates::new(meta());
        cands.reset(vec![j.clone()]);
        let gone = cp.user(j.id, |s| {
            s.state = JobState::Cancelled {
                finished_at: Default::default(),
            }
        });
        cands.apply(Event::Update {
            seq: 9,
            object: gone,
        });
        assert!(cands.is_empty());
    }

    #[tokio::test]
    async fn resync_clears_and_relists() {
        let cp = FakeCp::default();
        let (a, mut rx) = acquirer(&cp, 1);
        let stop = a.stop.clone();
        let task = tokio::spawn(a.run());
        tokio::time::sleep(Duration::from_millis(20)).await;
        cp.resync();
        tokio::time::sleep(Duration::from_millis(400)).await;
        // After the re-list the acquirer still sees new jobs.
        let j = pending(&cp);
        let claimed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.job.id, j.id);
        assert!(cp.lock().lists >= 2);
        stop.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn capacity_blocks_claim() {
        let cp = FakeCp::default();
        let (a, mut rx) = acquirer(&cp, 1);
        let (j1, j2) = (pending(&cp), pending(&cp));
        let stop = a.stop.clone();
        let task = tokio::spawn(a.run());
        let first = rx.recv().await.unwrap();
        assert_eq!(first.job.id, j1.id);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err());
        assert_eq!(cp.get(j2.id).spec.state, JobState::Pending);
        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.job.id, j2.id);
        stop.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn conflict_drops_candidate() {
        let cp = FakeCp::default();
        let (a, mut rx) = acquirer(&cp, 1);
        let j = pending(&cp);
        cp.lock().update_errors.push_back(Some(api_err(
            metor_ci_types::Code::VersionConflict,
            "x",
            json!({}),
        )));
        let stop = a.stop.clone();
        let task = tokio::spawn(a.run());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(rx.try_recv().is_err());
        assert_eq!(cp.lock().puts.len(), 1);
        assert_eq!(cp.get(j.id).spec.state, JobState::Pending);
        stop.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn jitter_rechecks_version() {
        let cp = FakeCp::default();
        let (a, _rx) = acquirer(&cp, 1);
        let j = pending(&cp);
        let mut cands = Candidates::new(meta());
        cands.reset(vec![j.clone()]);
        let mut watch = cp.watch_jobs(Acquirer::<FakeCp>::filter(), None);
        let user = {
            let cp = cp.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                cp.user(j.id, |s| {
                    s.state = JobState::Cancelled {
                        finished_at: Default::default(),
                    }
                });
            })
        };
        let permit = a.slots.clone().acquire_owned().await.unwrap();
        let mut backoff = Backoff::new(Duration::from_millis(1), Duration::from_millis(1));
        assert!(
            a.claim(
                &mut cands,
                &mut watch,
                permit,
                Duration::from_millis(100),
                &mut backoff
            )
            .await
        );
        user.await.unwrap();
        assert!(cp.lock().puts.is_empty());
        assert!(cands.is_empty());
    }

    #[tokio::test]
    async fn claim_body_has_no_timestamps() {
        let cp = FakeCp::default();
        let (a, mut rx) = acquirer(&cp, 1);
        pending(&cp);
        let stop = a.stop.clone();
        let task = tokio::spawn(a.run());
        let claimed = rx.recv().await.unwrap();
        let body = cp.lock().puts[0].clone();
        assert_eq!(
            body.spec.state,
            JobState::Claimed {
                runner_id: ME,
                claimed_at: Default::default()
            }
        );
        assert!(
            matches!(claimed.job.spec.state, JobState::Claimed { claimed_at, .. } if claimed_at.timestamp() > 0)
        );
        stop.cancel();
        task.await.unwrap();
    }
}
