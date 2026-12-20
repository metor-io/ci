//! The job object and its lifecycle.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::derive::DepOutcome;
use crate::gate::{Gate, Submission};
use crate::ids::{JobId, QueueEntryId, QueueId, RunnerId};
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::principal::Principal;
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskStateKind};
use crate::trigger::Trigger;

/// A fixed DAG of tasks, run by one runner in one working directory, or a [`Gate`] that waits for
/// a person.
///
/// After creation everything is immutable except `state`, each task's `state` and a gate's submission.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Job {
    /// Empty for a gate, and only for a gate.
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Makes the job a gate, whose children are the jobs its submission creates (D279).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
    #[serde(default)]
    pub state: JobState,
    /// Jobs that must finish before this one may start.
    #[serde(default)]
    pub depends_on: Vec<JobId>,
    /// The job whose task created this one. A parent waits for its children to finish.
    #[serde(default)]
    pub parent: Option<JobId>,
    /// The queue this job was popped from, or whose slot it shares with an ancestor.
    /// A job in a queue has no `depends_on`.
    #[serde(default)]
    pub queue: Option<QueueId>,
    /// The queue entry this job was popped from. Server-set.
    #[serde(default)]
    pub queue_entry: Option<QueueEntryId>,
    /// When the entry this job was popped from was enqueued. Server-set.
    #[serde(default)]
    pub enqueued_at: Option<DateTime<Utc>>,
    /// The controller that created the job, such as a webhook. Server-set.
    #[serde(default)]
    pub trigger: Option<Trigger>,
    /// The caller that created the job, or the queue entry it was popped from.
    /// Server-set.
    #[serde(default)]
    pub created_by: Option<Principal>,
    /// The spec run that created the job, or that its parent belongs to. Server-set and
    /// immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_run: Option<crate::spec::SpecRunRef>,
    /// Which runners may claim the job.
    #[serde(default)]
    pub runner_selector: RunnerSelector,
    /// A failure counts as success for dependents.
    #[serde(default)]
    pub allow_failure: bool,
    /// Labels such as a commit or a link (plan 16, D150).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
    /// On a root job, the task counts of it and every job below it, kept current by the server
    /// whenever a task in the tree changes (D178). `None` on child jobs. Server-set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtree: Option<TaskCounts>,
}

/// The job lifecycle. Every timestamp is server-stamped and defaults to the epoch, so
/// clients may omit it.
///
/// Finished states record the runner that ran the job and when it started. The server
/// copies both from the state the job finished from, overriding the client; they are `None` if
/// the job never ran.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Blocked,
    #[default]
    Pending,
    /// A gate whose dependencies have succeeded, waiting for someone to submit it. No runner
    /// owns it.
    AwaitingInput {
        #[serde(default)]
        since: DateTime<Utc>,
    },
    Claimed {
        runner_id: RunnerId,
        #[serde(default)]
        claimed_at: DateTime<Utc>,
    },
    Running {
        runner_id: RunnerId,
        #[serde(default)]
        started_at: DateTime<Utc>,
    },
    Cancelling {
        runner_id: RunnerId,
        /// When the job started running; `None` if it was cancelled while claimed.
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        requested_at: DateTime<Utc>,
    },
    /// The job's own tasks have finished, but some of its child jobs haven't. No runner
    /// owns it; it settles when its last child does.
    Waiting {
        /// The runner that ran the tasks.
        #[serde(default)]
        runner_id: Option<RunnerId>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        tasks_finished_at: DateTime<Utc>,
        /// How the job's own tasks failed; `None` if they succeeded.
        #[serde(default)]
        failure: Option<JobFailure>,
    },
    Succeeded {
        #[serde(default)]
        runner_id: Option<RunnerId>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Failed {
        reason: JobFailure,
        #[serde(default)]
        runner_id: Option<RunnerId>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Cancelled {
        #[serde(default)]
        runner_id: Option<RunnerId>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Skipped {
        #[serde(default)]
        runner_id: Option<RunnerId>,
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
}

/// Why a job failed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobFailure {
    /// A task failed without `allow_failure`.
    TaskFailed,
    /// The owning runner stopped heartbeating, or abandoned the job on restart.
    RunnerLost,
    /// Every unallowed failure was the runner's, such as a setup failure.
    RunnerError,
    /// The job's tasks succeeded, but a child job failed or was cancelled.
    ChildFailed,
}

/// Defines a state-kind enum (the discriminant of a state enum) with its wire names, the set of
/// terminal kinds and the error its [`FromStr`](core::str::FromStr) impl returns.
macro_rules! state_kind {
    (
        $(#[$m:meta])* $kind:ident { $($v:ident = $s:literal),* $(,)? }
        terminal [$($t:ident),*]
        $(#[$em:meta])* error $err:ident($noun:literal)
    ) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[serde(rename_all = "snake_case")]
        pub enum $kind { $($v),* }

        $(#[$em])*
        #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
        #[error("unknown {noun} state {input:?}", noun = $noun, input = .0)]
        pub struct $err(pub String);

        impl $kind {
            /// Every kind, in lifecycle order.
            pub const ALL: &[$kind] = &[$($kind::$v),*];
            /// The kinds nothing moves out of.
            pub const TERMINAL: &[$kind] = &[$($kind::$t),*];

            /// The wire name, such as `"running"`.
            pub const fn as_str(self) -> &'static str {
                match self { $($kind::$v => $s),* }
            }

            pub fn is_terminal(self) -> bool {
                Self::TERMINAL.contains(&self)
            }
        }

        impl core::fmt::Display for $kind {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl core::str::FromStr for $kind {
            type Err = $err;
            fn from_str(s: &str) -> Result<Self, $err> {
                Self::ALL.iter().copied().find(|k| k.as_str() == s).ok_or_else(|| $err(s.to_owned()))
            }
        }
    };
}
pub(crate) use state_kind;

state_kind! {
    /// The discriminant of a [`JobState`].
    JobStateKind {
        Blocked = "blocked", Pending = "pending", AwaitingInput = "awaiting_input",
        Claimed = "claimed", Running = "running",
        Cancelling = "cancelling", Waiting = "waiting", Succeeded = "succeeded", Failed = "failed",
        Cancelled = "cancelled", Skipped = "skipped",
    } terminal [Succeeded, Failed, Cancelled, Skipped]
    /// A string that names no [`JobStateKind`].
    error UnknownJobState("job")
}

impl JobState {
    pub fn kind(&self) -> JobStateKind {
        match self {
            Self::Blocked => JobStateKind::Blocked,
            Self::Pending => JobStateKind::Pending,
            Self::AwaitingInput { .. } => JobStateKind::AwaitingInput,
            Self::Claimed { .. } => JobStateKind::Claimed,
            Self::Running { .. } => JobStateKind::Running,
            Self::Cancelling { .. } => JobStateKind::Cancelling,
            Self::Waiting { .. } => JobStateKind::Waiting,
            Self::Succeeded { .. } => JobStateKind::Succeeded,
            Self::Failed { .. } => JobStateKind::Failed,
            Self::Cancelled { .. } => JobStateKind::Cancelled,
            Self::Skipped { .. } => JobStateKind::Skipped,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.kind().is_terminal()
    }

    /// The runner that owns the job, if it is claimed, running or cancelling.
    pub fn owner(&self) -> Option<RunnerId> {
        match self {
            Self::Claimed { runner_id, .. }
            | Self::Running { runner_id, .. }
            | Self::Cancelling { runner_id, .. } => Some(*runner_id),
            _ => None,
        }
    }

    /// The runner that owns the job or last owned it, in any state.
    pub fn ran_by(&self) -> Option<RunnerId> {
        match self {
            Self::Blocked | Self::Pending | Self::AwaitingInput { .. } => None,
            Self::Claimed { runner_id, .. }
            | Self::Running { runner_id, .. }
            | Self::Cancelling { runner_id, .. } => Some(*runner_id),
            Self::Waiting { runner_id, .. }
            | Self::Succeeded { runner_id, .. }
            | Self::Failed { runner_id, .. }
            | Self::Cancelled { runner_id, .. }
            | Self::Skipped { runner_id, .. } => *runner_id,
        }
    }

    /// When the job started running, if it has.
    pub fn started_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Blocked | Self::Pending | Self::AwaitingInput { .. } | Self::Claimed { .. } => {
                None
            }
            Self::Running { started_at, .. } => Some(*started_at),
            Self::Cancelling { started_at, .. }
            | Self::Waiting { started_at, .. }
            | Self::Succeeded { started_at, .. }
            | Self::Failed { started_at, .. }
            | Self::Cancelled { started_at, .. }
            | Self::Skipped { started_at, .. } => *started_at,
        }
    }

    /// When the job finished, if it has.
    pub fn finished_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Succeeded { finished_at, .. }
            | Self::Failed { finished_at, .. }
            | Self::Cancelled { finished_at, .. }
            | Self::Skipped { finished_at, .. } => Some(*finished_at),
            _ => None,
        }
    }

    /// Copies the run history from `prev`, the state this one replaces: a finished state's
    /// `runner_id` and `started_at`, or a cancelling state's `started_at`. Other states have
    /// no such fields.
    pub fn inherit_run(&mut self, prev: &JobState) {
        self.set_run(prev.ran_by(), prev.started_at());
    }

    /// `self` without its run history, for comparing states while ignoring server-owned fields.
    pub(crate) fn without_run(mut self) -> Self {
        self.set_run(None, None);
        self
    }

    fn set_run(&mut self, ran_by: Option<RunnerId>, started: Option<DateTime<Utc>>) {
        match self {
            Self::Blocked
            | Self::Pending
            | Self::AwaitingInput { .. }
            | Self::Claimed { .. }
            | Self::Running { .. } => {}
            Self::Cancelling { started_at, .. } => *started_at = started,
            Self::Waiting {
                runner_id,
                started_at,
                ..
            }
            | Self::Succeeded {
                runner_id,
                started_at,
                ..
            }
            | Self::Failed {
                runner_id,
                started_at,
                ..
            }
            | Self::Cancelled {
                runner_id,
                started_at,
                ..
            }
            | Self::Skipped {
                runner_id,
                started_at,
                ..
            } => {
                *runner_id = ran_by;
                *started_at = started;
            }
        }
    }
}

/// The number of tasks in each state.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TaskCounts {
    pub pending: u32,
    pub running: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub skipped: u32,
    /// Tasks that failed or were cancelled with `allow_failure`, counted here rather than in
    /// `failed` or `cancelled` (D217). Absent from counts stored before it existed.
    #[serde(default)]
    pub allowed: u32,
}

impl TaskCounts {
    /// Every task counted.
    #[must_use]
    pub fn total(&self) -> u32 {
        self.pending + self.running + self.finished()
    }

    /// The tasks in a terminal state, allowed failures included.
    #[must_use]
    pub fn finished(&self) -> u32 {
        self.succeeded + self.failed + self.cancelled + self.skipped + self.allowed
    }

    /// Counts one task in `state`, under `allowed` if it failed or was cancelled with
    /// `allow_failure`.
    pub fn add(&mut self, state: TaskStateKind, allow_failure: bool) {
        let slot = match state {
            TaskStateKind::Failed | TaskStateKind::Cancelled if allow_failure => &mut self.allowed,
            TaskStateKind::Pending => &mut self.pending,
            TaskStateKind::Running => &mut self.running,
            TaskStateKind::Succeeded => &mut self.succeeded,
            TaskStateKind::Failed => &mut self.failed,
            TaskStateKind::Cancelled => &mut self.cancelled,
            TaskStateKind::Skipped => &mut self.skipped,
        };
        *slot += 1;
    }
}

impl std::ops::AddAssign for TaskCounts {
    fn add_assign(&mut self, other: Self) {
        self.pending += other.pending;
        self.running += other.running;
        self.succeeded += other.succeeded;
        self.failed += other.failed;
        self.cancelled += other.cancelled;
        self.skipped += other.skipped;
        self.allowed += other.allowed;
    }
}

impl std::iter::Sum for TaskCounts {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::default(), |mut sum, c| {
            sum += c;
            sum
        })
    }
}

/// Server-computed job fields.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct JobDerived {
    pub task_counts: TaskCounts,
}

impl Job {
    /// Returns the task with the given key, if present.
    #[must_use]
    pub fn task(&self, key: impl AsRef<str>) -> Option<&Task> {
        let key = key.as_ref();
        self.tasks.iter().find(|t| t.id.as_str() == key)
    }

    /// Returns a mutable reference to the task with the given key, if present.
    #[must_use]
    pub fn task_mut(&mut self, key: impl AsRef<str>) -> Option<&mut Task> {
        let key = key.as_ref();
        self.tasks.iter_mut().find(|t| t.id.as_str() == key)
    }

    /// Turns a just-derived `succeeded` or `failed` into `waiting`, for a job with unfinished
    /// children. Other states are left alone: a cancelled job doesn't wait.
    pub fn wait_for_children(&mut self) {
        let (runner_id, started_at, finished_at, failure) = match &self.state {
            JobState::Succeeded {
                runner_id,
                started_at,
                finished_at,
            } => (*runner_id, *started_at, *finished_at, None),
            JobState::Failed {
                reason,
                runner_id,
                started_at,
                finished_at,
            } => (*runner_id, *started_at, *finished_at, Some(*reason)),
            _ => return,
        };
        self.state = JobState::Waiting {
            runner_id,
            started_at,
            tasks_finished_at: finished_at,
            failure,
        };
    }

    /// Whether this is an optional gate, which no other job waits for (D288).
    #[must_use]
    pub fn is_optional_gate(&self) -> bool {
        self.gate.as_ref().is_some_and(|g| g.optional)
    }

    /// Records the submission of an open gate. The gate then waits for the jobs the submission created,
    /// or succeeds if it created none. Returns `false`, changing nothing, if the job isn't an
    /// open gate.
    pub fn submit(&mut self, submission: Submission, created_jobs: bool) -> bool {
        let JobState::AwaitingInput { .. } = self.state else {
            return false;
        };
        let Some(gate) = &mut self.gate else {
            return false;
        };
        let at = submission.submitted_at;
        gate.submission = Some(submission);
        self.state = if created_jobs {
            JobState::Waiting {
                runner_id: None,
                started_at: None,
                tasks_finished_at: at,
                failure: None,
            }
        } else {
            JobState::Succeeded {
                runner_id: None,
                started_at: None,
                finished_at: at,
            }
        };
        true
    }

    /// Settles a `waiting` job once its children have all finished. Its own failure wins;
    /// otherwise `child_failed` (a direct child failed without `allow_failure`, or was cancelled)
    /// fails it. Returns whether the state changed.
    pub fn settle(&mut self, child_failed: bool, now: DateTime<Utc>) -> bool {
        let JobState::Waiting {
            runner_id,
            started_at,
            failure,
            ..
        } = &self.state
        else {
            return false;
        };
        let (runner_id, started_at) = (*runner_id, *started_at);
        let reason = failure.or(child_failed.then_some(JobFailure::ChildFailed));
        self.state = match reason {
            Some(reason) => JobState::Failed {
                reason,
                runner_id,
                started_at,
                finished_at: now,
            },
            None => JobState::Succeeded {
                runner_id,
                started_at,
                finished_at: now,
            },
        };
        true
    }

    /// Whether this job, now finished, fails a parent that waited for it.
    pub fn fails_parent(&self) -> bool {
        match self.state {
            JobState::Failed { .. } => !self.allow_failure,
            JobState::Cancelled { .. } => true,
            _ => false,
        }
    }

    /// How this job affects the jobs that depend on it.
    pub fn dep_outcome(&self) -> DepOutcome {
        match self.state {
            JobState::Succeeded { .. } => DepOutcome::Satisfied,
            JobState::Failed { .. } if self.allow_failure => DepOutcome::Satisfied,
            JobState::Failed { .. } | JobState::Cancelled { .. } | JobState::Skipped { .. } => {
                DepOutcome::Poisoned
            }
            _ => DepOutcome::Waiting,
        }
    }

    pub fn task_counts(&self) -> TaskCounts {
        let mut c = TaskCounts::default();
        for t in &self.tasks {
            c.add(t.state.kind(), t.allow_failure);
        }
        c
    }
}

impl Spec for Job {
    const TYPE: ObjectType = ObjectType::Job;
    type Id = JobId;
    type Derived = JobDerived;

    fn derive(&self, _ctx: &DeriveCtx) -> JobDerived {
        JobDerived {
            task_counts: self.task_counts(),
        }
    }
}
