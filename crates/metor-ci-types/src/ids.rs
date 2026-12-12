//! Object ids and task keys.
//!
//! Every object id comes from one global Postgres sequence, so the newtypes are plain `i64`s
//! that appear as JSON numbers.

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::coded_diagnostic;
use crate::codes::Code;

macro_rules! id_newtype {
    ($(#[$m:meta])* $n:ident) => {
        $(#[$m])*
        #[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $n(pub i64);

        impl From<i64> for $n {
            fn from(v: i64) -> Self {
                Self(v)
            }
        }

        impl From<$n> for i64 {
            fn from(v: $n) -> Self {
                v.0
            }
        }

        impl fmt::Display for $n {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $n {
            type Err = core::num::ParseIntError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.parse().map(Self)
            }
        }
    };
}

id_newtype!(
    /// The id of a [`Job`](crate::Job).
    JobId
);
id_newtype!(
    /// The id of a [`Runner`](crate::Runner).
    RunnerId
);
id_newtype!(
    /// The id of a [`JobSpec`](crate::spec::JobSpec).
    JobSpecId
);
id_newtype!(
    /// The id of a [`Queue`](crate::Queue).
    QueueId
);
id_newtype!(
    /// The id of a waiting [`QueueEntry`](crate::QueueEntry): the seq of the write that enqueued
    /// it, so it is unique across all queues.
    QueueEntryId
);
id_newtype!(
    /// The id of a webhook.
    WebhookId
);
id_newtype!(
    /// The id of an [`Artifact`](crate::artifact::Artifact).
    ArtifactId
);
id_newtype!(
    /// The id of a received webhook delivery, from the `webhook_deliveries` table.
    DeliveryId
);
id_newtype!(
    /// The id of an [`IdentityProvider`](crate::IdentityProvider).
    IdentityProviderId
);
id_newtype!(
    /// The id of a [`RoleBinding`](crate::RoleBinding).
    RoleBindingId
);
id_newtype!(
    /// The id of a [`Project`](crate::Project).
    ProjectId
);
id_newtype!(
    /// The id of a sign-in session, from the `sessions` table.
    SessionId
);
id_newtype!(
    /// The id of a sign-in attempt, from the `login_attempts` table.
    LoginAttemptId
);

/// A task's key, unique within its job and matching `[a-z0-9_-]{1,64}`.
///
/// Deserialization doesn't check the format, so a job read from the wire may hold invalid keys
/// until `validate_job_spec` reports `BadTaskKey`. [`TaskKey::new`] and [`FromStr`] do check.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(transparent)]
pub struct TaskKey(String);

/// The rejected key from [`TaskKey::new`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid task key {0:?}")]
pub struct InvalidTaskKey(pub String);
coded_diagnostic!(InvalidTaskKey, |_e| Code::BadTaskKey);

impl TaskKey {
    /// Checks the format and wraps the key.
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidTaskKey> {
        let s = s.into();
        if Self::is_valid(&s) {
            Ok(Self(s))
        } else {
            Err(InvalidTaskKey(s))
        }
    }

    /// Whether `s` matches `[a-z0-9_-]{1,64}`.
    pub fn is_valid(s: &str) -> bool {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for TaskKey {
    type Err = InvalidTaskKey;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl fmt::Display for TaskKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for TaskKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
