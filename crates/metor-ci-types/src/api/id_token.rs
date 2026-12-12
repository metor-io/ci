//! ID token requests (plan 23 §1, §6).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{JobId, TaskKey};

/// `POST /jobs/{id}/id_tokens`, with the job's own token. Every field is optional.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct CreateIdToken {
    /// The relying party, such as `sts.amazonaws.com`. Defaults to
    /// `{public_url}/projects/{project}` (D244).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// Defaults to [`DEFAULT_LIFETIME_SECS`](crate::id_token::DEFAULT_LIFETIME_SECS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifetime_secs: Option<u32>,
    /// The calling task's key. Self-reported, since a job token covers the whole job, so it is
    /// recorded for audit and never becomes a claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskKey>,
}

/// The answer to [`CreateIdToken`] (201).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IssuedIdToken {
    /// The signed JWT.
    pub token: String,
    pub jti: String,
    pub expires_at: DateTime<Utc>,
}

/// One issued token, as the audit list shows it (D245). Never the token itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IdTokenRecord {
    pub jti: String,
    pub job_id: JobId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskKey>,
    pub audience: String,
    pub sub: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// `GET /jobs/{id}/id_tokens`: every token issued to the job, oldest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct IdTokenList {
    pub items: Vec<IdTokenRecord>,
}
