use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::derive::DepOutcome;
use crate::ids::{JobId, QueueId, RunnerId};
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskStateKind};

/// A job: a fixed DAG of tasks run by one runner in one environment.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Job {
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub state: JobState,
    #[serde(default)]
    pub depends_on: Vec<JobId>,
    #[serde(default)]
    pub parent: Option<JobId>,
    /// Reserved; must be `None` until queues land.
    #[serde(default)]
    pub queue: Option<QueueId>,
    #[serde(default)]
    pub runner_selector: RunnerSelector,
    #[serde(default)]
    pub allow_failure: bool,
}

/// Job lifecycle. Every timestamp is server-stamped (D28) and defaults to the epoch, so clients
/// may omit it.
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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobFailure {
    TaskFailed,
    RunnerLost,
    RunnerError,
}

macro_rules! state_kind {
    ($(#[$m:meta])* $kind:ident { $($v:ident = $s:literal),* $(,)? } terminal [$($t:ident),*]) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[serde(rename_all = "snake_case")]
        pub enum $kind { $($v),* }

        impl $kind {
            pub const ALL: &[$kind] = &[$($kind::$v),*];
            pub const TERMINAL: &[$kind] = &[$($kind::$t),*];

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
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                Self::ALL.iter().copied().find(|k| k.as_str() == s).ok_or_else(|| format!("unknown state {s:?}"))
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

/// Number of tasks in each state.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TaskCounts {
    pub pending: u32,
    pub running: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub skipped: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct JobDerived {
    pub task_counts: TaskCounts,
}

impl Job {
    pub fn task(&self, key: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id.as_str() == key)
    }

    pub fn task_mut(&mut self, key: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id.as_str() == key)
    }

    /// How this job affects a job that depends on it.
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
