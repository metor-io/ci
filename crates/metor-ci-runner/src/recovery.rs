//! Orphaned-job recovery at startup (plan 05 §7.2, D27).
//!
//! Jobs a previous process of this runner left `claimed`, `running` or `cancelling` are abandoned
//! (`failed{runner_lost}`); the server finalizes their tasks. The reaper would never do it if the
//! restart happened within the stale window, so this runs before the first claim.

use metor_ci_types::api::JobFilter;
use metor_ci_types::{Job, JobStateKind, Object, RunnerId};

use crate::api::ControlPlane;
use crate::error::RunnerError;
use crate::job::sync::{MAX_CONFLICTS, Op};

/// Abandons every job this runner still owns. Returns the list's `as_of`, a gap-free starting
/// point for the own-jobs watch.
pub(crate) async fn abandon_orphans<C: ControlPlane>(
    cp: &C,
    me: RunnerId,
) -> Result<i64, RunnerError> {
    let filter = JobFilter {
        state: Some(vec![
            JobStateKind::Claimed,
            JobStateKind::Running,
            JobStateKind::Cancelling,
        ]),
        runner_id: Some(me),
        ..Default::default()
    };
    let (jobs, as_of) = cp
        .list_jobs(filter)
        .await
        .map_err(|e| RunnerError::Recovery(e.to_string()))?;
    for job in jobs {
        let id = job.id;
        abandon(cp, job, me)
            .await
            .map_err(|e| RunnerError::Recovery(format!("job {id}: {e}")))?;
        tracing::warn!(job = %id, "abandoned a job left over from a previous run");
    }
    Ok(as_of)
}

/// PUTs `failed{runner_lost}` unless the job is already terminal or someone else's, re-reading on
/// 409 up to [`MAX_CONFLICTS`] times. Unlike a job actor's writes, a transient failure here fails
/// startup.
async fn abandon<C: ControlPlane>(
    cp: &C,
    mut job: Object<Job>,
    me: RunnerId,
) -> Result<(), metor_ci_client::Error> {
    for _ in 0..MAX_CONFLICTS {
        let mut body = job.clone();
        if Op::Abandon.apply(&mut body.spec, me).is_none() {
            return Ok(());
        }
        match cp.update_job(&body).await {
            Ok(_) => return Ok(()),
            Err(e) if e.is_conflict() => {
                job = match e.conflict_current() {
                    Some(cur) => cur,
                    None => cp.job(job.id).await?,
                };
            }
            Err(e) => return Err(e),
        }
    }
    Err(metor_ci_client::Error::Aborted(
        "too many version conflicts".into(),
    ))
}

#[cfg(test)]
mod tests {
    use metor_ci_types::{Actor, JobFailure, JobState, TaskStateKind};

    use super::*;
    use crate::fake::{FakeCp, job_spec, task};

    fn owned(cp: &FakeCp, me: RunnerId, state: JobStateKind) -> Object<Job> {
        let mut j = cp.insert_job(job_spec(vec![task("a", &[]), task("b", &["a"])]));
        j.spec.state = JobState::Claimed {
            runner_id: me,
            claimed_at: Default::default(),
        };
        j = cp.write(Actor::Runner(me), &j).unwrap();
        if state == JobStateKind::Claimed {
            return j;
        }
        j.spec.state = JobState::Running {
            runner_id: me,
            started_at: Default::default(),
        };
        j.spec.tasks[0].state = metor_ci_types::TaskState::Running {
            started_at: Default::default(),
        };
        j = cp.write(Actor::Runner(me), &j).unwrap();
        if state == JobStateKind::Cancelling {
            j = cp.cancel(j.id);
        }
        j
    }

    #[tokio::test]
    async fn abandons_claimed_running_cancelling() {
        let cp = FakeCp::default();
        let me = RunnerId(500);
        cp.set_me(me);
        let jobs: Vec<_> = [
            JobStateKind::Claimed,
            JobStateKind::Running,
            JobStateKind::Cancelling,
        ]
        .into_iter()
        .map(|s| owned(&cp, me, s))
        .collect();
        let as_of = abandon_orphans(&cp, me).await.unwrap();
        assert!(as_of > 0);
        for j in jobs {
            let j = cp.get(j.id);
            assert!(
                matches!(
                    j.spec.state,
                    JobState::Failed {
                        reason: JobFailure::RunnerLost,
                        ..
                    }
                ),
                "{j:?}"
            );
            assert!(j.spec.tasks.iter().all(|t| t.state.is_terminal()));
            assert_ne!(j.spec.tasks[1].state.kind(), TaskStateKind::Pending);
        }
    }

    #[tokio::test]
    async fn ignores_terminal_jobs() {
        let cp = FakeCp::default();
        let me = RunnerId(500);
        cp.set_me(me);
        let other = owned(&cp, RunnerId(7), JobStateKind::Running);
        let pending = cp.insert_job(job_spec(vec![task("a", &[])]));
        let mut done = owned(&cp, me, JobStateKind::Claimed);
        done.spec.state = JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::RunnerLost,
            finished_at: Default::default(),
        };
        let done = cp.write(Actor::Runner(me), &done).unwrap();
        let before = cp.lock().puts.len();
        abandon_orphans(&cp, me).await.unwrap();
        assert_eq!(cp.lock().puts.len(), before);
        assert_eq!(cp.get(other.id), other);
        assert_eq!(cp.get(pending.id), pending);
        assert_eq!(cp.get(done.id), done);
    }
}
