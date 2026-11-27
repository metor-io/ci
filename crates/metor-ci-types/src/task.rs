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
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    pub cmds: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<TaskKey>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub allow_failure: bool,
    #[serde(default)]
    pub state: TaskState,
}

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
        #[serde(default)]
        finished_at: DateTime<Utc>,
        #[serde(default)]
        artifacts: Vec<serde_json::Value>,
    },
    Failed {
        reason: TaskFailure,
        #[serde(default)]
        finished_at: DateTime<Utc>,
        #[serde(default)]
        artifacts: Vec<serde_json::Value>,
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
pub enum TaskFailure {
    ExitCode {
        code: i32,
    },
    Signal {
        signal: i32,
    },
    Timeout,
    RunnerLost,
    /// The runner couldn't run the task. `code` is a registry id such as `"MCI-4002"`.
    RunnerError {
        code: String,
        message: String,
    },
}

state_kind! {
    /// The discriminant of a [`TaskState`].
    TaskStateKind {
        Pending = "pending", Running = "running", Succeeded = "succeeded",
        Failed = "failed", Cancelled = "cancelled", Skipped = "skipped",
    } terminal [Succeeded, Failed, Cancelled, Skipped]
}

impl TaskState {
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
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(self.id.as_str())
    }

    /// How this task affects tasks that depend on it.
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
