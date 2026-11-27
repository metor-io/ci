use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{JobId, RunnerId};

/// `GET /info` (D36).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ServerInfo {
    pub api_version: u32,
    pub server_version: String,
    pub runner_stale_after_secs: u64,
    pub event_retention_hours: u64,
    pub now: DateTime<Utc>,
    /// Who the caller's token says they are.
    pub caller: CallerInfo,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum CallerInfo {
    Admin,
    User,
    Runner {
        name: String,
        /// `None` until the runner has registered.
        runner_id: Option<RunnerId>,
        /// Set for job-scoped tokens.
        job_scope: Option<JobId>,
    },
}
