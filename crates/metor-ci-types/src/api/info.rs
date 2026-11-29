//! `GET /info` (D36, D55).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::grant::Grant;
use crate::ids::{JobId, RunnerId, SessionId};

/// What the server tells every authenticated caller about itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ServerInfo {
    pub api_version: u32,
    pub server_version: String,
    /// A runner is offline once `last_seen` is older than this.
    pub runner_stale_after_secs: u64,
    /// Events older than this are pruned; watchers that fall behind must resync.
    pub event_retention_hours: u64,
    /// The server's clock, for comparing against server-stamped timestamps.
    pub now: DateTime<Utc>,
    /// Who the caller's token says they are.
    pub caller: CallerInfo,
    /// When the caller's token expires: its earliest time check, or `None` if it has none.
    #[serde(default)]
    pub token_expires_at: Option<DateTime<Utc>>,
    /// The server's public URL, which providers redirect back to; `None` when unset (D108).
    #[serde(default)]
    pub public_url: Option<String>,
}

/// The caller as resolved from their token.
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
    /// Someone signed in through an identity provider (D109, D110).
    Session {
        session_id: SessionId,
        /// The provider's name.
        provider: String,
        subject: String,
        name: String,
        grant: Grant,
    },
}
