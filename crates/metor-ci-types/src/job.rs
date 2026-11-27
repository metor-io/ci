//! The job object and its lifecycle (D1, D2, D17).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::derive::DepOutcome;
use crate::ids::{JobId, QueueId, RunnerId};
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskStateKind};

/// A fixed DAG of tasks, run by one runner in one working directory.
///
/// After creation everything is immutable except `state` and each task's `state` (D2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Job {
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub state: JobState,
    /// Jobs that must finish before this one may start (D5).
    #[serde(default)]
    pub depends_on: Vec<JobId>,
    /// The job whose task created this one. The parent's state is independent of its children
    /// (D8).
    #[serde(default)]
    pub parent: Option<JobId>,
    /// Reserved; must be `None` until queues land.
    #[serde(default)]
    pub queue: Option<QueueId>,
    /// Which runners may claim the job (D9).
    #[serde(default)]
    pub runner_selector: RunnerSelector,
    /// A failure counts as success for dependents (D5).
    #[serde(default)]
    pub allow_failure: bool,
}

/// The job lifecycle. Every timestamp is server-stamped (D28) and defaults to the epoch, so
/// clients may omit it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Blocked,
    #[default]
    Pending,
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
        #[serde(default)]
        requested_at: DateTime<Utc>,
    },
    Succeeded {
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Failed {
        reason: JobFailure,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Cancelled {
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Skipped {
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
}

/// Why a job failed (D27).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobFailure {
    /// A task failed without `allow_failure`.
    TaskFailed,
    /// The owning runner stopped heartbeating, or abandoned the job on restart.
    RunnerLost,
    /// Every unallowed failure was the runner's, such as a setup failure.
    RunnerError,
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
        Blocked = "blocked", Pending = "pending", Claimed = "claimed", Running = "running",
        Cancelling = "cancelling", Succeeded = "succeeded", Failed = "failed",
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
            Self::Claimed { .. } => JobStateKind::Claimed,
            Self::Running { .. } => JobStateKind::Running,
            Self::Cancelling { .. } => JobStateKind::Cancelling,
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
}

/// Server-computed job fields (D36).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct JobDerived {
    pub task_counts: TaskCounts,
}

impl Job {
    /// The task with this key.
    pub fn task(&self, key: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id.as_str() == key)
    }

    /// The task with this key, mutably.
    pub fn task_mut(&mut self, key: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id.as_str() == key)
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
            let slot = match t.state.kind() {
                TaskStateKind::Pending => &mut c.pending,
                TaskStateKind::Running => &mut c.running,
                TaskStateKind::Succeeded => &mut c.succeeded,
                TaskStateKind::Failed => &mut c.failed,
                TaskStateKind::Cancelled => &mut c.cancelled,
                TaskStateKind::Skipped => &mut c.skipped,
            };
            *slot += 1;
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
