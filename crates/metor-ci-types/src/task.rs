//! Tasks: the scripts inside a job.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::derive::DepOutcome;
use crate::ids::TaskKey;
use crate::job::state_kind;

/// One script inside a job. Everything but `state` is fixed at job creation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Task {
    pub id: TaskKey,
    /// A display label; see [`Task::display_name`].
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    /// Joined into one script and run with `bash -eo pipefail`.
    pub cmds: Vec<String>,
    /// Keys of tasks in the same job that must succeed first.
    #[serde(default)]
    pub depends_on: Vec<TaskKey>,
    /// Enforced by the runner; `None` for no limit.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// A failure counts as success for dependents and the job result.
    #[serde(default)]
    pub allow_failure: bool,
    /// Globs of files the runner uploads as artifacts once the task's process exits, relative
    /// to the job's work directory (plan 20 §3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    /// Globs of JUnit XML reports the runner parses and uploads as test reports (D186).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junit: Vec<String>,
    #[serde(default)]
    pub state: TaskState,
    /// Labels such as a commit or a link (plan 16, D150).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
}

/// The task lifecycle. Every timestamp is server-stamped and defaults to the epoch, so
/// clients may omit it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    #[default]
    Pending,
    Running {
        #[serde(default)]
        started_at: DateTime<Utc>,
    },
    Succeeded {
        /// When the task started running; `None` if it never ran.
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Failed {
        reason: TaskFailure,
        /// When the task started running; `None` if it never ran (e.g. a setup failure).
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Cancelled {
        /// When the task started running; `None` if it never ran.
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
    Skipped {
        /// When the task started running; `None` if it never ran.
        #[serde(default)]
        started_at: Option<DateTime<Utc>>,
        #[serde(default)]
        finished_at: DateTime<Utc>,
    },
}

/// Why a task failed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskFailure {
    /// The script exited with a non-zero status.
    ExitCode { code: i32 },
    /// The script was killed by a signal.
    Signal { signal: i32 },
    /// `timeout_secs` elapsed.
    Timeout,
    /// The owning runner disappeared while the task was running.
    RunnerLost,
    /// The runner couldn't run the task at all. `code` is a registry id such as `"MCI-4002"`.
    RunnerError { code: String, message: String },
}

state_kind! {
    /// The discriminant of a [`TaskState`].
    TaskStateKind {
        Pending = "pending", Running = "running", Succeeded = "succeeded",
        Failed = "failed", Cancelled = "cancelled", Skipped = "skipped",
    } terminal [Succeeded, Failed, Cancelled, Skipped]
    /// A string that names no [`TaskStateKind`].
    error UnknownTaskState("task")
}

impl TaskState {
    /// When the task started running, if it has.
    pub fn started_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Pending => None,
            Self::Running { started_at } => Some(*started_at),
            Self::Succeeded { started_at, .. }
            | Self::Failed { started_at, .. }
            | Self::Cancelled { started_at, .. }
            | Self::Skipped { started_at, .. } => *started_at,
        }
    }

    /// When the task finished, if it has.
    pub fn finished_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Pending | Self::Running { .. } => None,
            Self::Succeeded { finished_at, .. }
            | Self::Failed { finished_at, .. }
            | Self::Cancelled { finished_at, .. }
            | Self::Skipped { finished_at, .. } => Some(*finished_at),
        }
    }

    pub fn kind(&self) -> TaskStateKind {
        match self {
            Self::Pending => TaskStateKind::Pending,
            Self::Running { .. } => TaskStateKind::Running,
            Self::Succeeded { .. } => TaskStateKind::Succeeded,
            Self::Failed { .. } => TaskStateKind::Failed,
            Self::Cancelled { .. } => TaskStateKind::Cancelled,
            Self::Skipped { .. } => TaskStateKind::Skipped,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.kind().is_terminal()
    }
}

impl Task {
    /// `name` if set, else the key.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(self.id.as_str())
    }

    /// How this task affects the tasks that depend on it.
    pub fn dep_outcome(&self) -> DepOutcome {
        match self.state {
            TaskState::Succeeded { .. } => DepOutcome::Satisfied,
            TaskState::Failed { .. } if self.allow_failure => DepOutcome::Satisfied,
            TaskState::Failed { .. } | TaskState::Cancelled { .. } | TaskState::Skipped { .. } => {
                DepOutcome::Poisoned
            }
            _ => DepOutcome::Waiting,
        }
    }
}
