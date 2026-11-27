//! Pure in-job scheduling (plan 05 §5.2): which tasks may start, and which terminal state a
//! finished process maps to.

use std::collections::HashSet;

use metor_ci_types::derive::DepOutcome;
use metor_ci_types::{Code, Coded, Job, JobState, TaskFailure, TaskKey, TaskState};

use crate::error::ExecError;
use crate::executor::ExitOutcome;

/// Why the runner killed a task. It decides the terminal state regardless of the exit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillReason {
    Timeout,
    Cancel,
}

/// Pending tasks whose dependencies are all satisfied (succeeded, or failed with
/// `allow_failure`), excluding `local` ones, in declaration order. Empty unless the job is
/// running.
pub(crate) fn ready(job: &Job, local: &HashSet<TaskKey>) -> Vec<TaskKey> {
    if !matches!(job.state, JobState::Running { .. }) {
        return Vec::new();
    }
    job.tasks
        .iter()
        .filter(|t| t.state == TaskState::Pending && !local.contains(&t.id))
        .filter(|t| {
            t.depends_on.iter().all(|d| {
                job.task(d.as_str())
                    .is_some_and(|d| d.dep_outcome() == DepOutcome::Satisfied)
            })
        })
        .map(|t| t.id.clone())
        .collect()
}

/// Pending tasks without dependencies.
pub(crate) fn pending_roots(job: &Job) -> Vec<TaskKey> {
    job.tasks
        .iter()
        .filter(|t| t.state == TaskState::Pending && t.depends_on.is_empty())
        .map(|t| t.id.clone())
        .collect()
}

/// A `runner_error` failure carrying `code` as its `MCI-4xxx` string (D47).
pub(crate) fn runner_error(code: Code, message: impl Into<String>) -> TaskFailure {
    TaskFailure::RunnerError {
        code: code.as_str().into(),
        message: message.into(),
    }
}

/// The task state for a finished process; timestamps are left for the server (D28).
pub(crate) fn map_result(
    killed_for: Option<KillReason>,
    res: &Result<ExitOutcome, ExecError>,
) -> TaskState {
    let failed = |reason| TaskState::Failed {
        reason,
        started_at: None,
        finished_at: Default::default(),
        artifacts: vec![],
    };
    match (killed_for, res) {
        (Some(KillReason::Timeout), _) => failed(TaskFailure::Timeout),
        (Some(KillReason::Cancel), _) => TaskState::Cancelled {
            started_at: None,
            finished_at: Default::default(),
        },
        (None, Err(e)) => failed(runner_error(e.code(), e.to_string())),
        (None, Ok(ExitOutcome::Exited(0))) => TaskState::Succeeded {
            started_at: None,
            finished_at: Default::default(),
            artifacts: vec![],
        },
        (None, Ok(ExitOutcome::Exited(code))) => failed(TaskFailure::ExitCode { code: *code }),
        (None, Ok(ExitOutcome::Signaled(signal))) => {
            failed(TaskFailure::Signal { signal: *signal })
        }
    }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::{JobStateKind, RunnerId, TaskStateKind};

    use super::*;
    use crate::fake::{job_spec, key, task};

    fn running(mut j: Job) -> Job {
        j.state = JobState::Running {
            runner_id: RunnerId(1),
            started_at: Default::default(),
        };
        j
    }

    fn set(j: &mut Job, k: &str, s: TaskState) {
        j.task_mut(k).unwrap().state = s;
    }

    fn done() -> TaskState {
        TaskState::Succeeded {
            started_at: None,
            finished_at: Default::default(),
            artifacts: vec![],
        }
    }

    fn failed() -> TaskState {
        TaskState::Failed {
            reason: TaskFailure::ExitCode { code: 1 },
            started_at: None,
            finished_at: Default::default(),
            artifacts: vec![],
        }
    }

    fn keys(v: &[&str]) -> Vec<TaskKey> {
        v.iter().map(|s| key(s)).collect()
    }

    fn diamond() -> Job {
        running(job_spec(vec![
            task("a", &[]),
            task("b", &["a"]),
            task("c", &["a"]),
            task("d", &["b", "c"]),
        ]))
    }

    #[test]
    fn ready_respects_deps() {
        let mut j = diamond();
        assert_eq!(ready(&j, &HashSet::new()), keys(&["a"]));
        set(&mut j, "a", done());
        assert_eq!(ready(&j, &HashSet::new()), keys(&["b", "c"]));
        set(&mut j, "b", done());
        assert_eq!(ready(&j, &HashSet::new()), keys(&["c"]));
    }

    #[test]
    fn ready_allow_failure_dep_satisfies() {
        let mut j = diamond();
        j.task_mut("a").unwrap().allow_failure = true;
        set(&mut j, "a", failed());
        assert_eq!(ready(&j, &HashSet::new()), keys(&["b", "c"]));
        j.task_mut("a").unwrap().allow_failure = false;
        assert!(ready(&j, &HashSet::new()).is_empty());
    }

    #[test]
    fn ready_ignores_skipped_and_running() {
        let mut j = diamond();
        set(&mut j, "a", done());
        set(
            &mut j,
            "b",
            TaskState::Running {
                started_at: Default::default(),
            },
        );
        set(
            &mut j,
            "c",
            TaskState::Skipped {
                started_at: None,
                finished_at: Default::default(),
            },
        );
        assert!(ready(&j, &HashSet::new()).is_empty());
        set(&mut j, "b", TaskState::Pending);
        assert!(ready(&j, &HashSet::from([key("b")])).is_empty());
    }

    #[test]
    fn ready_empty_when_cancelling() {
        let mut j = diamond();
        j.state = JobState::Cancelling {
            started_at: None,
            runner_id: RunnerId(1),
            requested_at: Default::default(),
        };
        assert!(ready(&j, &HashSet::new()).is_empty());
        j.state = JobState::Claimed {
            runner_id: RunnerId(1),
            claimed_at: Default::default(),
        };
        assert!(ready(&j, &HashSet::new()).is_empty());
        assert_eq!(j.state.kind(), JobStateKind::Claimed);
    }

    #[test]
    fn ready_preserves_declaration_order() {
        let j = running(job_spec(vec![
            task("z", &[]),
            task("m", &[]),
            task("a", &[]),
        ]));
        assert_eq!(ready(&j, &HashSet::new()), keys(&["z", "m", "a"]));
        assert_eq!(pending_roots(&j), keys(&["z", "m", "a"]));
    }

    #[test]
    fn result_mapping_table() {
        let k = |r| map_result(None, &Ok(r)).kind();
        assert_eq!(k(ExitOutcome::Exited(0)), TaskStateKind::Succeeded);
        assert!(matches!(
            map_result(None, &Ok(ExitOutcome::Exited(3))),
            TaskState::Failed {
                reason: TaskFailure::ExitCode { code: 3 },
                ..
            }
        ));
        assert!(matches!(
            map_result(None, &Ok(ExitOutcome::Signaled(9))),
            TaskState::Failed {
                reason: TaskFailure::Signal { signal: 9 },
                ..
            }
        ));
        assert!(matches!(
            map_result(Some(KillReason::Timeout), &Ok(ExitOutcome::Exited(0))),
            TaskState::Failed {
                reason: TaskFailure::Timeout,
                ..
            }
        ));
        assert_eq!(
            map_result(Some(KillReason::Cancel), &Ok(ExitOutcome::Signaled(15))).kind(),
            TaskStateKind::Cancelled
        );
        match map_result(None, &Err(ExecError::Wait("pipe".into()))) {
            TaskState::Failed {
                reason: TaskFailure::RunnerError { code, .. },
                ..
            } => assert_eq!(code, "MCI-4003"),
            s => panic!("{s:?}"),
        }
    }
}
