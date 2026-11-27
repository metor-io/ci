//! Server-side derivations: readiness, skip cascade, job results.

use chrono::{DateTime, Utc};

use crate::ids::TaskKey;
use crate::job::{Job, JobFailure, JobState};
use crate::task::{Task, TaskFailure, TaskState};
use crate::validate::topo_order;

/// How a finished (or unfinished) dependency affects its dependents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepOutcome {
    /// Succeeded, or failed with `allow_failure`.
    Satisfied,
    /// Failed, cancelled or skipped.
    Poisoned,
    /// Not finished yet.
    Waiting,
}
/// What a job should do given its dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    Blocked,
    Skip,
}

/// Any poisoned dependency skips; any unfinished one blocks; otherwise ready.
pub fn job_readiness<'a>(deps: impl IntoIterator<Item = &'a Job>) -> Readiness {
    let mut r = Readiness::Ready;
    for d in deps {
        match d.dep_outcome() {
            DepOutcome::Poisoned => return Readiness::Skip,
            DepOutcome::Waiting => r = Readiness::Blocked,
            DepOutcome::Satisfied => {}
        }
    }
    r
}

/// Applies readiness to a blocked or pending job. Returns whether anything changed.
pub fn apply_readiness(job: &mut Job, r: Readiness, now: DateTime<Utc>) -> bool {
    match (&job.state, r) {
        (JobState::Blocked, Readiness::Ready) => job.state = JobState::Pending,
        (JobState::Pending, Readiness::Blocked) => job.state = JobState::Blocked,
        (JobState::Blocked | JobState::Pending, Readiness::Skip) => {
            job.state = JobState::Skipped { finished_at: now };
            set_pending_tasks(
                &mut job.tasks,
                TaskState::Skipped {
                    started_at: None,
                    finished_at: now,
                },
            );
        }
        _ => return false,
    }
    true
}

/// Skips pending tasks with a poisoned dependency, transitively. Returns the skipped keys.
pub fn task_skip_cascade(tasks: &mut [Task], now: DateTime<Utc>) -> Vec<TaskKey> {
    let order = topo_order(tasks).unwrap_or_else(|_| (0..tasks.len()).collect());
    let mut skipped = Vec::new();
    for i in order {
        if tasks[i].state != TaskState::Pending {
            continue;
        }
        let poisoned = tasks[i].depends_on.iter().any(|d| {
            tasks
                .iter()
                .find(|t| &t.id == d)
                .is_some_and(|t| t.dep_outcome() == DepOutcome::Poisoned)
        });
        if poisoned {
            tasks[i].state = TaskState::Skipped {
                started_at: None,
                finished_at: now,
            };
            skipped.push(tasks[i].id.clone());
        }
    }
    skipped
}

/// The terminal state of a running or cancelling job whose tasks are all terminal.
///
/// Non-allowed failures give `failed` (`runner_error` only if every such failure is a runner
/// error, else `task_failed`); otherwise any cancelled task gives `cancelled`; else `succeeded`.
pub fn derive_job_result(job: &Job, now: DateTime<Utc>) -> Option<JobState> {
    if !matches!(
        job.state,
        JobState::Running { .. } | JobState::Cancelling { .. }
    ) || !job.tasks.iter().all(|t| t.state.is_terminal())
    {
        return None;
    }
    let failures: Vec<&TaskFailure> = job
        .tasks
        .iter()
        .filter(|t| !t.allow_failure)
        .filter_map(|t| match &t.state {
            TaskState::Failed { reason, .. } => Some(reason),
            _ => None,
        })
        .collect();
    Some(if !failures.is_empty() {
        let all_runner = failures
            .iter()
            .all(|f| matches!(f, TaskFailure::RunnerError { .. }));
        let reason = if all_runner {
            JobFailure::RunnerError
        } else {
            JobFailure::TaskFailed
        };
        JobState::Failed {
            reason,
            finished_at: now,
        }
    } else if job
        .tasks
        .iter()
        .any(|t| matches!(t.state, TaskState::Cancelled { .. }))
    {
        JobState::Cancelled { finished_at: now }
    } else {
        JobState::Succeeded { finished_at: now }
    })
}

/// Fails a job whose runner is gone: running tasks fail with `runner_lost`, pending tasks are
/// skipped. Returns false if the job was already terminal (and leaves it alone).
pub fn finalize_lost_job(job: &mut Job, now: DateTime<Utc>) -> bool {
    let abandoned = matches!(
        job.state,
        JobState::Failed {
            reason: JobFailure::RunnerLost,
            ..
        }
    );
    if job.state.is_terminal() && !abandoned {
        return false;
    }
    if !abandoned {
        job.state = JobState::Failed {
            reason: JobFailure::RunnerLost,
            finished_at: now,
        };
    }
    for t in &mut job.tasks {
        t.state = match t.state {
            TaskState::Running { started_at } => TaskState::Failed {
                reason: TaskFailure::RunnerLost,
                started_at: Some(started_at),
                finished_at: now,
                artifacts: vec![],
            },
            TaskState::Pending => TaskState::Skipped {
                started_at: None,
                finished_at: now,
            },
            _ => continue,
        };
    }
    true
}

/// The side effects of a validated job PUT.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Reconciled {
    pub skipped_tasks: Vec<TaskKey>,
    /// The job is terminal after reconciling (callers only reconcile non-terminal old jobs).
    pub became_terminal: bool,
}

/// Applies server side effects after validation: cancels the tasks of an unclaimed cancelled
/// job, finalizes an abandoned job, skip-cascades tasks, and derives the job result.
pub fn reconcile_job(job: &mut Job, now: DateTime<Utc>) -> Reconciled {
    match job.state {
        JobState::Cancelled { .. } => set_pending_tasks(
            &mut job.tasks,
            TaskState::Cancelled {
                started_at: None,
                finished_at: now,
            },
        ),
        JobState::Failed {
            reason: JobFailure::RunnerLost,
            ..
        } => {
            finalize_lost_job(job, now);
        }
        _ => {}
    }
    let skipped_tasks = task_skip_cascade(&mut job.tasks, now);
    if let Some(result) = derive_job_result(job, now) {
        job.state = result;
    }
    Reconciled {
        skipped_tasks,
        became_terminal: job.state.is_terminal(),
    }
}

fn set_pending_tasks(tasks: &mut [Task], state: TaskState) {
    for t in tasks.iter_mut().filter(|t| t.state == TaskState::Pending) {
        t.state = state.clone();
    }
}
