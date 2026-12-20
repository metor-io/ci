//! Job acquisition: the pending jobs this runner could claim, oldest first,
//! and the claim loop with its jitter.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use metor_ci_client::{Backoff, Error as ClientError};
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Coded, Event, Job, JobId, JobState, JobStateKind, Object, RunnerId};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::api::{ControlPlane, JobEvents};
use crate::metadata::Metadata;
use crate::own_jobs::Router;

/// Pending jobs whose selector matches this runner, by id. Ids follow creation order, so
/// iteration is oldest first.
pub(crate) struct Candidates {
    by_id: BTreeMap<JobId, Object<Job>>,
    metadata: Metadata,
    /// The version at which this runner claimed each job, until the watch catches up with it. An
    /// older event would offer the job again, and the runner would claim its own job twice.
    claimed: HashMap<JobId, i64>,
    /// Jobs whose mismatch was already logged.
    mismatched: HashSet<JobId>,
}

impl Candidates {
    pub(crate) fn new(metadata: Metadata) -> Self {
        Self {
            by_id: BTreeMap::new(),
            metadata,
            claimed: HashMap::new(),
            mismatched: HashSet::new(),
        }
    }

    /// Replaces the set with a fresh listing.
    pub(crate) fn reset(&mut self, items: Vec<Object<Job>>) {
        self.by_id.clear();
        self.claimed.clear();
        items.into_iter().for_each(|o| self.upsert(o));
    }

    /// Applies a watch event. The watch also reports jobs leaving `pending`, which removes
    /// them.
    pub(crate) fn apply(&mut self, ev: Event<Job>) {
        match ev {
            Event::Create { object, .. } | Event::Update { object, .. } => self.upsert(object),
            Event::Delete { id, .. } => {
                self.claimed.remove(&id);
                self.remove(id);
            }
        }
    }

    /// Takes out `job`, which this runner just claimed.
    fn claimed(&mut self, job: &Object<Job>) {
        self.remove(job.id);
        self.claimed.insert(job.id, job.version);
    }

    fn upsert(&mut self, obj: Object<Job>) {
        if self.claimed.get(&obj.id).is_some_and(|v| obj.version < *v) {
            return;
        }
        self.claimed.remove(&obj.id);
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

    /// The oldest candidate.
    pub(crate) fn first(&self) -> Option<&Object<Job>> {
        self.by_id.values().next()
    }

    pub(crate) fn get(&self, id: JobId) -> Option<&Object<Job>> {
        self.by_id.get(&id)
    }
}

/// A job this runner claimed, handed to the supervisor.
pub(crate) struct Claimed {
    pub job: Object<Job>,
    /// The newest version of the job, from the own-jobs watch.
    pub events: watch::Receiver<Object<Job>>,
    /// One of `max_concurrent_jobs`; released when the actor ends.
    pub permit: OwnedSemaphorePermit,
}

/// The watch stream failed or ended; the candidates must be listed again.
struct Relist;

/// Lists and watches pending jobs and claims them while slots are free.
pub(crate) struct Acquirer<C> {
    pub cp: C,
    pub me: RunnerId,
    /// The registered metadata, which selectors match against.
    pub metadata: Metadata,
    pub slots: Arc<Semaphore>,
    /// Upper bound of the random delay before each claim.
    pub jitter: Duration,
    pub router: Router,
    pub out: mpsc::Sender<Claimed>,
    /// Stops claiming; a claim in flight still completes.
    pub stop: CancellationToken,
}

impl<C: ControlPlane> Acquirer<C> {
    fn filter() -> JobFilter {
        JobFilter {
            state: Some(vec![JobStateKind::Pending]),
            ..Default::default()
        }
    }

    /// Lists, watches and claims until `stop`, re-listing with backoff whenever the watch fails.
    pub(crate) async fn run(self) {
        let mut cands = Candidates::new(self.metadata.clone());
        let mut backoff = Backoff::default();
        loop {
            let listed = tokio::select! {
                _ = self.stop.cancelled() => return,
                res = self.cp.list_jobs(Self::filter()) => res,
            };
            match listed {
                Ok((items, as_of)) => {
                    cands.reset(items);
                    let watch = self.cp.watch_jobs(Self::filter(), Some(as_of));
                    self.watch_and_claim(&mut cands, watch, &mut backoff).await;
                }
                Err(e) => tracing::warn!(error = %e, "listing pending jobs failed"),
            }
            tokio::select! {
                _ = self.stop.cancelled() => return,
                _ = backoff.sleep() => {}
            }
        }
    }

    /// Applies watch events and claims whenever a slot is free and a candidate exists. Returns
    /// on `stop`, or when the watch fails or ends.
    async fn watch_and_claim(
        &self,
        cands: &mut Candidates,
        mut watch: JobEvents,
        backoff: &mut Backoff,
    ) {
        loop {
            let step = tokio::select! {
                biased;
                _ = self.stop.cancelled() => return,
                item = watch.next() => on_watch_item(cands, item),
                Ok(permit) = self.slots.clone().acquire_owned(), if !cands.is_empty() => {
                    let delay = Duration::from_millis(rand::random_range(
                        0..=self.jitter.as_millis() as u64,
                    ));
                    self.claim(cands, &mut watch, permit, delay, backoff).await
                }
            };
            if step.is_err() {
                return;
            }
        }
    }

    /// Claims the oldest candidate after `delay`, unless the watch changed it meanwhile.
    async fn claim(
        &self,
        cands: &mut Candidates,
        watch: &mut JobEvents,
        permit: OwnedSemaphorePermit,
        delay: Duration,
        backoff: &mut Backoff,
    ) -> Result<(), Relist> {
        let Some(picked) = cands.first().cloned() else {
            return Ok(());
        };
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                _ = self.stop.cancelled() => return Ok(()),
                item = watch.next() => on_watch_item(cands, item)?,
            }
        }
        if cands.get(picked.id).map(|o| o.version) != Some(picked.version) {
            return Ok(());
        }
        let mut body = picked;
        body.spec.state = JobState::Claimed {
            runner_id: self.me,
            claimed_at: Default::default(),
        };
        let id = body.id;
        // Registered before the PUT so that no own-jobs event for this job is missed.
        let events = self.router.register(&body);
        match self.cp.update_job(&body).await {
            Ok(job) if job.spec.state.owner() == Some(self.me) => {
                self.hand_off(cands, backoff, job, events, permit).await;
                return Ok(());
            }
            Ok(_) => cands.remove(id),
            Err(e) if e.is_conflict() => {
                // If an earlier attempt timed out after the server committed our claim, the
                // conflict's current object is already owned by us — adopt it rather than
                // orphaning it.
                if let Some(job) = e.conflict_current::<Object<Job>>()
                    && job.spec.state.owner() == Some(self.me)
                {
                    tracing::info!(job = %id, "recovered claim committed before transient error");
                    self.hand_off(cands, backoff, job, events, permit).await;
                    return Ok(());
                }
                tracing::debug!(job = %id, "lost the claim race");
                cands.remove(id);
            }
            Err(e) if e.is_transient() => {
                tracing::warn!(job = %id, error = %e, "claim failed; retrying");
                self.router.remove(id);
                backoff.sleep().await;
                return Ok(());
            }
            Err(e) => {
                if e.http_status() == 422 {
                    tracing::warn!(job = %id, error = %e, "claim rejected");
                }
                cands.remove(id);
            }
        }
        self.router.remove(id);
        Ok(())
    }

    async fn hand_off(
        &self,
        cands: &mut Candidates,
        backoff: &mut Backoff,
        job: Object<Job>,
        events: watch::Receiver<Object<Job>>,
        permit: OwnedSemaphorePermit,
    ) {
        let id = job.id;
        cands.claimed(&job);
        backoff.reset();
        self.router.route(&job);
        tracing::info!(job = %id, "claimed");
        let claimed = Claimed {
            job,
            events,
            permit,
        };
        if self.out.send(claimed).await.is_err() {
            tracing::error!(job = %id, "supervisor gone; job left claimed");
        }
    }
}

/// Applies one item of the pending watch.
fn on_watch_item(
    cands: &mut Candidates,
    item: Option<Result<Event<Job>, ClientError>>,
) -> Result<(), Relist> {
    match item {
        Some(Ok(ev)) => {
            cands.apply(ev);
            Ok(())
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "pending watch failed; re-listing");
            Err(Relist)
        }
        None => Err(Relist),
    }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::RunnerSelector;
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
        let a = Acquirer {
            cp: cp.clone(),
            me: ME,
            metadata: meta(),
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
                runner_id: None,
                started_at: None,
                finished_at: Default::default(),
            }
        });
        cands.apply(Event::Update {
            seq: 9,
            object: gone,
        });
        assert!(cands.is_empty());
    }

    /// A watch that lags behind the claim must not offer the job again: claiming it twice takes a
    /// second slot for it.
    #[tokio::test]
    async fn a_late_event_does_not_offer_a_claimed_job_again() {
        let cp = FakeCp::default();
        let (a, mut rx) = acquirer(&cp, 2);
        let j = pending(&cp);
        let mut cands = Candidates::new(meta());
        cands.reset(vec![j.clone()]);
        let mut watch = cp.watch_jobs(Acquirer::<FakeCp>::filter(), None);
        let permit = a.slots.clone().acquire_owned().await.unwrap();
        let mut backoff = Backoff::default();
        let claimed = a
            .claim(&mut cands, &mut watch, permit, Duration::ZERO, &mut backoff)
            .await;
        assert!(claimed.is_ok());
        let claimed = rx.recv().await.unwrap().job;
        cands.apply(Event::Create {
            seq: 1,
            object: j.clone(),
        });
        assert!(cands.is_empty());
        // The claim's own event, and then a newer one that hands the job back.
        let seen = |object: &Object<Job>| Event::Update {
            seq: 2,
            object: object.clone(),
        };
        cands.apply(seen(&claimed));
        assert!(cands.is_empty());
        cands.apply(seen(&Object {
            version: claimed.version + 1,
            ..j
        }));
        assert!(!cands.is_empty());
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
                        runner_id: None,
                        started_at: None,
                        finished_at: Default::default(),
                    }
                });
            })
        };
        let permit = a.slots.clone().acquire_owned().await.unwrap();
        let mut backoff = Backoff::new(Duration::from_millis(1), Duration::from_millis(1));
        let claimed = a
            .claim(
                &mut cands,
                &mut watch,
                permit,
                Duration::from_millis(100),
                &mut backoff,
            )
            .await;
        assert!(claimed.is_ok());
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
