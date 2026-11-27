//! JobSync: the single, serialized write path for one job (plan 05 §5.4).
//!
//! Mutations are data ([`Op`]) so they can be re-applied to a fresh object after a 409. Queued
//! ops go out together in one PUT; at most one PUT is in flight.

use std::collections::{HashSet, VecDeque};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use metor_ci_client::{Backoff, Error as ClientError};
use metor_ci_types::{
    Code, Coded, Job, JobFailure, JobState, Object, RunnerId, TaskFailure, TaskKey, TaskState,
};

use super::schedule::ready;
use crate::api::{ControlPlane, get_job_retrying};

/// How many 409s one write tolerates before it gives up. A 409 comes from another writer, so
/// this many in a row means the job is being fought over, not merely edited.
pub(crate) const MAX_CONFLICTS: usize = 20;

/// One mutation of the job.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    /// `claimed → running`.
    Run,
    /// `pending → running` for each key that is still ready.
    Start(Vec<TaskKey>),
    /// `running → state`.
    Finish(TaskKey, TaskState),
    /// Every pending task `→ cancelled`, while the job is cancelling.
    CancelPending,
    /// `pending | running → failed{reason}` for each listed task, while the job is running and
    /// ours (D27).
    Fail(Vec<TaskKey>, TaskFailure),
    /// `→ failed{runner_lost}`; always sent alone (D27).
    Abandon,
}

impl Op {
    /// Applies the op if it still applies; returns the task keys it changed (empty for job-level
    /// ops), or `None` if it no longer applies.
    pub(crate) fn apply(&self, job: &mut Job, me: RunnerId) -> Option<Vec<TaskKey>> {
        let changed = match self {
            Op::Run => match job.state {
                JobState::Claimed { runner_id, .. } if runner_id == me => {
                    job.state = JobState::Running {
                        runner_id,
                        started_at: Default::default(),
                    };
                    return Some(Vec::new());
                }
                _ => return None,
            },
            Op::Abandon => {
                if job.state.owner() != Some(me) {
                    return None;
                }
                job.state = JobState::Failed {
                    runner_id: None,
                    started_at: None,
                    reason: JobFailure::RunnerLost,
                    finished_at: Default::default(),
                };
                return Some(Vec::new());
            }
            Op::Start(keys) => {
                let ready: HashSet<TaskKey> = ready(job, &HashSet::new()).into_iter().collect();
                let moved: Vec<TaskKey> = keys
                    .iter()
                    .filter(|k| ready.contains(*k))
                    .cloned()
                    .collect();
                for k in &moved {
                    set(
                        job,
                        k,
                        TaskState::Running {
                            started_at: Default::default(),
                        },
                    );
                }
                moved
            }
            Op::Finish(k, state) => {
                let running = job
                    .task(k.as_str())
                    .is_some_and(|t| matches!(t.state, TaskState::Running { .. }));
                if running && job.state.owner() == Some(me) {
                    set(job, k, state.clone());
                    vec![k.clone()]
                } else {
                    vec![]
                }
            }
            Op::CancelPending => {
                if !matches!(job.state, JobState::Cancelling { runner_id, .. } if runner_id == me) {
                    return None;
                }
                let keys: Vec<TaskKey> = job
                    .tasks
                    .iter()
                    .filter(|t| t.state == TaskState::Pending)
                    .map(|t| t.id.clone())
                    .collect();
                for k in &keys {
                    set(
                        job,
                        k,
                        TaskState::Cancelled {
                            started_at: None,
                            finished_at: Default::default(),
                        },
                    );
                }
                keys
            }
            Op::Fail(keys, reason) => {
                if !matches!(job.state, JobState::Running { runner_id, .. } if runner_id == me) {
                    return None;
                }
                let keys: Vec<TaskKey> = keys
                    .iter()
                    .filter(|k| job.task(k.as_str()).is_some_and(|t| !t.state.is_terminal()))
                    .cloned()
                    .collect();
                for k in &keys {
                    let state = TaskState::Failed {
                        reason: reason.clone(),
                        started_at: None,
                        finished_at: Default::default(),
                        artifacts: vec![],
                    };
                    set(job, k, state);
                }
                keys
            }
        };
        (!changed.is_empty()).then_some(changed)
    }
}

fn set(job: &mut Job, k: &TaskKey, state: TaskState) {
    if let Some(t) = job.task_mut(k.as_str()) {
        t.state = state;
    }
}

/// The result of one batch.
#[derive(Debug)]
pub(crate) struct Applied {
    /// The server's object after the batch (post-cascade), or the fresh object if nothing applied.
    pub job: Object<Job>,
    /// Each op with what it changed (`None`: dropped).
    pub ops: Vec<(Op, Option<Vec<TaskKey>>)>,
    /// The error if the server rejected the PUT (403/422, logged as `MCI-4006`); `job` is then
    /// the re-read object and every op was dropped.
    pub rejection: Option<ClientError>,
}

/// Owns the newest known job object and the queue of writes.
pub(crate) struct JobSync<C> {
    cp: C,
    me: RunnerId,
    job: Object<Job>,
    queue: VecDeque<Op>,
    inflight: Option<BoxFuture<'static, Result<Applied, ClientError>>>,
}

impl<C: ControlPlane> JobSync<C> {
    pub(crate) fn new(cp: C, me: RunnerId, job: Object<Job>) -> Self {
        Self {
            cp,
            me,
            job,
            queue: VecDeque::new(),
            inflight: None,
        }
    }

    /// The newest object seen.
    pub(crate) fn job(&self) -> &Object<Job> {
        &self.job
    }

    /// Adopts `obj` if it is newer than what we have.
    pub(crate) fn observe(&mut self, obj: Object<Job>) -> bool {
        let newer = obj.version > self.job.version;
        if newer {
            self.job = obj;
        }
        newer
    }

    pub(crate) fn push(&mut self, op: Op) {
        self.queue.push_back(op);
    }

    /// Drops queued (not in-flight) ops.
    pub(crate) fn clear_queue(&mut self) {
        self.queue.clear();
    }

    /// Nothing queued and nothing in flight.
    pub(crate) fn idle(&self) -> bool {
        self.inflight.is_none() && self.queue.is_empty()
    }

    /// Drives the in-flight PUT, starting the next batch if none is in flight. Cancel-safe.
    /// Never resolves while [`idle`](Self::idle).
    pub(crate) async fn next(&mut self) -> Result<Applied, ClientError> {
        let fut = match &mut self.inflight {
            Some(fut) => fut,
            None => {
                let batch = self.take_batch();
                if batch.is_empty() {
                    return std::future::pending().await;
                }
                let put = put_batch(self.cp.clone(), self.job.clone(), batch, self.me);
                self.inflight.insert(put.boxed())
            }
        };
        let res = fut.await;
        self.inflight = None;
        if let Ok(a) = &res {
            self.observe(a.job.clone());
        }
        res
    }

    /// Everything queued up to the next `Abandon`, which always goes out alone.
    fn take_batch(&mut self) -> Vec<Op> {
        if self.queue.front() == Some(&Op::Abandon) {
            return self.queue.pop_front().into_iter().collect();
        }
        let n = self
            .queue
            .iter()
            .position(|op| *op == Op::Abandon)
            .unwrap_or(self.queue.len());
        self.queue.drain(..n).collect()
    }
}

/// Applies `ops` to `base` and PUTs once; re-applies to the server's object on 409, backs off on
/// transient errors forever, and adopts the server's object on a rejection.
///
/// After [`MAX_CONFLICTS`] 409s the batch fails with [`ClientError::Aborted`], which the actor
/// treats like any other unrecoverable write error.
async fn put_batch<C: ControlPlane>(
    cp: C,
    mut base: Object<Job>,
    ops: Vec<Op>,
    me: RunnerId,
) -> Result<Applied, ClientError> {
    let mut backoff = Backoff::default();
    let mut conflicts = 0;
    loop {
        let mut obj = base.clone();
        let changed: Vec<Option<Vec<TaskKey>>> =
            ops.iter().map(|op| op.apply(&mut obj.spec, me)).collect();
        let zip = |job, changed: Vec<_>, rejection| Applied {
            job,
            ops: ops.iter().cloned().zip(changed).collect(),
            rejection,
        };
        if changed.iter().all(Option::is_none) {
            return Ok(zip(base, changed, None));
        }
        match cp.update_job(&obj).await {
            Ok(o) => return Ok(zip(o, changed, None)),
            Err(e) if e.is_conflict() => {
                conflicts += 1;
                if conflicts >= MAX_CONFLICTS {
                    tracing::error!(job = %base.id, conflicts, "job update keeps conflicting; giving up");
                    return Err(ClientError::Aborted("too many version conflicts".into()));
                }
                base = match e.conflict_current() {
                    Some(cur) => cur,
                    None => get_job_retrying(&cp, base.id).await?,
                };
            }
            Err(e) if e.is_transient() => {
                tracing::warn!(job = %base.id, error = %e, "job update failed; retrying");
                backoff.sleep().await;
            }
            Err(e) if matches!(e.http_status(), 403 | 422) => {
                tracing::error!(
                    job = %base.id,
                    code = Code::UnexpectedTransitionRejected.as_str(),
                    error = %e,
                    "server rejected a transition; adopting its object"
                );
                let fresh = get_job_retrying(&cp, base.id).await?;
                let none = vec![None; ops.len()];
                return Ok(zip(fresh, none, Some(e)));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use metor_ci_types::{Actor, TaskStateKind};

    use super::*;
    use crate::fake::{FakeCp, api_err, job_spec, key, net_err, task};

    fn running_job(cp: &FakeCp) -> Object<Job> {
        cp.set_me(RunnerId(100));
        let j = cp.insert_job(job_spec(vec![
            task("a", &[]),
            task("b", &[]),
            task("c", &["a"]),
        ]));
        let mut claim = j.clone();
        claim.spec.state = JobState::Running {
            runner_id: RunnerId(100),
            started_at: Default::default(),
        };
        cp.write(Actor::Runner(RunnerId(100)), &claim).unwrap()
    }

    async fn drain(sync: &mut JobSync<FakeCp>) -> Vec<Applied> {
        let mut out = vec![];
        while !sync.idle() {
            out.push(sync.next().await.unwrap());
        }
        out
    }

    fn done() -> TaskState {
        TaskState::Succeeded {
            started_at: None,
            finished_at: Default::default(),
            artifacts: vec![],
        }
    }

    #[tokio::test]
    async fn serializes_single_inflight_put() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        *cp.put_delay.lock().unwrap() = Duration::from_millis(20);
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j);
        sync.push(Op::Start(vec![key("a")]));
        let first = tokio::time::timeout(Duration::from_millis(5), sync.next()).await;
        assert!(first.is_err(), "still in flight");
        sync.push(Op::Start(vec![key("b")]));
        let applied = drain(&mut sync).await;
        assert_eq!(applied.len(), 2);
        assert_eq!(cp.max_inflight.load(Ordering::SeqCst), 1);
        assert_eq!(cp.lock().puts.len(), 2);
    }

    #[tokio::test]
    async fn coalesces_queued_mutations() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j);
        sync.push(Op::Start(vec![key("a")]));
        drain(&mut sync).await;
        sync.push(Op::Finish(key("a"), done()));
        sync.push(Op::Start(vec![key("c")]));
        sync.push(Op::Start(vec![key("b")]));
        let applied = drain(&mut sync).await;
        assert_eq!(applied.len(), 1);
        assert_eq!(cp.lock().puts.len(), 2);
        assert_eq!(
            sync.job().spec.task("c").unwrap().state.kind(),
            TaskStateKind::Running
        );
        let job = &sync.job().spec;
        assert_eq!(
            job.task("a").unwrap().state.kind(),
            TaskStateKind::Succeeded
        );
        assert_eq!(job.task("b").unwrap().state.kind(), TaskStateKind::Running);
        assert_eq!(applied[0].ops[0].1, Some(vec![key("a")]));
    }

    #[tokio::test]
    async fn reapplies_closure_on_409() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j.clone());
        // A concurrent writer bumps the version: our PUT conflicts and is re-applied.
        cp.cancel(j.id);
        sync.push(Op::Start(vec![key("a")]));
        sync.push(Op::CancelPending);
        let applied = drain(&mut sync).await;
        assert_eq!(
            applied[0].ops[0].1, None,
            "start dropped once the job is cancelling"
        );
        assert_eq!(applied[0].ops[1].1.as_ref().map(Vec::len), Some(3));
        assert_eq!(cp.lock().puts.len(), 2);
        assert_eq!(
            sync.job().spec.state.kind(),
            metor_ci_types::JobStateKind::Cancelled
        );
    }

    #[tokio::test]
    async fn skip_drops_mutation_without_put() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j);
        sync.push(Op::Finish(key("a"), done()));
        sync.push(Op::Start(vec![key("c")]));
        let applied = drain(&mut sync).await;
        assert!(applied[0].ops.iter().all(|(_, c)| c.is_none()));
        assert!(cp.lock().puts.is_empty());
    }

    #[tokio::test]
    async fn adopts_server_object_on_422() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        cp.lock().update_errors.push_back(Some(net_err()));
        cp.lock().update_errors.push_back(Some(api_err(
            Code::IllegalTransition,
            "nope",
            serde_json::Value::Null,
        )));
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j.clone());
        sync.push(Op::Start(vec![key("a")]));
        tokio::time::pause();
        let applied = sync.next().await.unwrap();
        assert!(applied.rejection.is_some());
        assert_eq!(applied.job, cp.get(j.id));
        assert_eq!(cp.lock().puts.len(), 2);
    }

    /// A 409 whose `details.current` is the unchanged object, so the retry conflicts again.
    fn conflict(current: &Object<Job>) -> ClientError {
        api_err(
            Code::VersionConflict,
            "conflict",
            serde_json::json!({ "current": current }),
        )
    }

    #[tokio::test]
    async fn gives_up_after_max_conflicts() {
        let cp = FakeCp::default();
        let j = running_job(&cp);
        cp.lock()
            .update_errors
            .extend((0..MAX_CONFLICTS - 1).map(|_| Some(conflict(&j))));
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j.clone());
        sync.push(Op::Start(vec![key("a")]));
        let applied = sync.next().await.unwrap();
        assert_eq!(
            applied.ops[0].1,
            Some(vec![key("a")]),
            "one short of the cap"
        );
        assert_eq!(cp.lock().puts.len(), MAX_CONFLICTS);

        let j = cp.get(j.id);
        cp.lock()
            .update_errors
            .extend((0..MAX_CONFLICTS).map(|_| Some(conflict(&j))));
        let mut sync = JobSync::new(cp.clone(), RunnerId(100), j);
        sync.push(Op::Start(vec![key("b")]));
        let err = sync.next().await.unwrap_err();
        assert!(matches!(err, ClientError::Aborted(_)), "{err}");
        assert_eq!(cp.lock().puts.len(), 2 * MAX_CONFLICTS);
        assert_eq!(
            cp.get(sync.job().id).spec.task("b").unwrap().state.kind(),
            TaskStateKind::Pending
        );
    }
}
