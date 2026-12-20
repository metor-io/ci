//! Server-side state derivation: job readiness, the skip cascade and job results.
//!
//! Everything here is pure. The server calls these after a validated write, inside the same
//! transaction, passing its own clock as `now`.

use chrono::{DateTime, Utc};

use crate::ids::TaskKey;
use crate::job::{Job, JobFailure, JobState};
use crate::task::{Task, TaskFailure, TaskState};
use crate::validate::topo_order;

/// How a dependency affects the jobs or tasks that depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepOutcome {
    /// Succeeded, or failed with `allow_failure`.
    Satisfied,
    /// Failed, cancelled or skipped: dependents are skipped.
    Poisoned,
    /// Not finished yet.
    Waiting,
}

/// What a job should do given the outcomes of its dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    Blocked,
    Skip,
}

impl Readiness {
    /// Any poisoned dependency skips, any unfinished one blocks, otherwise the job is ready.
    pub fn of<'a>(deps: impl IntoIterator<Item = &'a Job>) -> Readiness {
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
}

/// The side effects of [`Job::reconcile`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Reconciled {
    /// Tasks skipped by the cascade.
    pub skipped_tasks: Vec<TaskKey>,
    /// The job is terminal after reconciling. Callers only reconcile non-terminal jobs, so this
    /// means the job finished in this write.
    pub became_terminal: bool,
}

impl Job {
    /// Moves a blocked or pending job according to `r`. Once ready, a gate opens instead of
    /// becoming pending, so no runner sees it. Returns whether anything changed.
    pub fn apply_readiness(&mut self, r: Readiness, now: DateTime<Utc>) -> bool {
        match (&self.state, r) {
            (JobState::Blocked | JobState::Pending, Readiness::Ready) if self.gate.is_some() => {
                self.state = JobState::AwaitingInput { since: now };
            }
            (JobState::Blocked, Readiness::Ready) => self.state = JobState::Pending,
            (JobState::Pending, Readiness::Blocked) => self.state = JobState::Blocked,
            (JobState::Blocked | JobState::Pending, Readiness::Skip) => {
                self.state = JobState::Skipped {
                    runner_id: None,
                    started_at: None,
                    finished_at: now,
                };
                set_pending_tasks(
                    &mut self.tasks,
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

    /// The terminal state of a running or cancelling job whose tasks are all terminal, or `None`
    /// if the job isn't finished.
    ///
    /// Failures not covered by `allow_failure` give `failed`: `runner_error` if every such failure
    /// is a runner error, else `task_failed`. Otherwise any cancelled task gives `cancelled`, and
    /// anything else `succeeded`. The result carries the run history of the current state.
    pub fn derive_result(&self, now: DateTime<Utc>) -> Option<JobState> {
        let mut result = self.result_kind(now)?;
        result.inherit_run(&self.state);
        Some(result)
    }

    fn result_kind(&self, now: DateTime<Utc>) -> Option<JobState> {
        if !matches!(
            self.state,
            JobState::Running { .. } | JobState::Cancelling { .. }
        ) || !self.tasks.iter().all(|t| t.state.is_terminal())
        {
            return None;
        }
        let failures: Vec<&TaskFailure> = self
            .tasks
            .iter()
            .filter(|t| !t.allow_failure)
            .filter_map(|t| match &t.state {
                TaskState::Failed { reason, .. } => Some(reason),
                _ => None,
            })
            .collect();
        if !failures.is_empty() {
            let all_runner = failures
                .iter()
                .all(|f| matches!(f, TaskFailure::RunnerError { .. }));
            let reason = if all_runner {
                JobFailure::RunnerError
            } else {
                JobFailure::TaskFailed
            };
            return Some(JobState::Failed {
                reason,
                runner_id: None,
                started_at: None,
                finished_at: now,
            });
        }
        let cancelled = self
            .tasks
            .iter()
            .any(|t| matches!(t.state, TaskState::Cancelled { .. }));
        Some(if cancelled {
            JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: now,
            }
        } else {
            JobState::Succeeded {
                runner_id: None,
                started_at: None,
                finished_at: now,
            }
        })
    }

    /// Fails a job whose runner is gone: the job becomes `failed{runner_lost}`, running
    /// tasks fail with `runner_lost` and pending tasks are skipped.
    ///
    /// A job that is already `failed{runner_lost}` (a runner's abandon PUT) still has its tasks
    /// finalized. Any other terminal job is left alone and `false` is returned.
    pub fn finalize_lost(&mut self, now: DateTime<Utc>) -> bool {
        let abandoned = matches!(
            self.state,
            JobState::Failed {
                reason: JobFailure::RunnerLost,
                ..
            }
        );
        if self.state.is_terminal() && !abandoned {
            return false;
        }
        if !abandoned {
            let mut lost = JobState::Failed {
                reason: JobFailure::RunnerLost,
                runner_id: None,
                started_at: None,
                finished_at: now,
            };
            lost.inherit_run(&self.state);
            self.state = lost;
        }
        for t in &mut self.tasks {
            t.state = match t.state {
                TaskState::Running { started_at } => TaskState::Failed {
                    reason: TaskFailure::RunnerLost,
                    started_at: Some(started_at),
                    finished_at: now,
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

    /// Applies the server's side effects to a validated job PUT: cancels the tasks of an
    /// unclaimed job that was cancelled, finalizes an abandoned job, runs the skip cascade and
    /// derives the job result.
    pub fn reconcile(&mut self, now: DateTime<Utc>) -> Reconciled {
        match self.state {
            JobState::Cancelled { .. } => set_pending_tasks(
                &mut self.tasks,
                TaskState::Cancelled {
                    started_at: None,
                    finished_at: now,
                },
            ),
            JobState::Failed {
                reason: JobFailure::RunnerLost,
                ..
            } => {
                self.finalize_lost(now);
            }
            _ => {}
        }
        let skipped_tasks = task_skip_cascade(&mut self.tasks, now);
        if let Some(result) = self.derive_result(now) {
            self.state = result;
        }
        Reconciled {
            skipped_tasks,
            became_terminal: self.state.is_terminal(),
        }
    }

    /// Whether a PUT carrying this spec would leave the job terminal once reconciled.
    ///
    /// The server asks before locking, so it can lock a queued job's queue first and keep the
    /// ascending lock order. Reconciling is deterministic and stamping doesn't change its
    /// outcome, so the answer matches what the server's own reconcile will report.
    pub fn would_finish(&self) -> bool {
        self.clone().reconcile(DateTime::UNIX_EPOCH).became_terminal
    }
}

/// Skips every pending task with a poisoned dependency, transitively. Returns the skipped keys.
pub fn task_skip_cascade(tasks: &mut [Task], now: DateTime<Utc>) -> Vec<TaskKey> {
    // Walking in dependency order makes one pass enough. An invalid graph never gets this far,
    // so the fallback order is only a safety net.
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

fn set_pending_tasks(tasks: &mut [Task], state: TaskState) {
    for t in tasks.iter_mut().filter(|t| t.state == TaskState::Pending) {
        t.state = state.clone();
    }
}
