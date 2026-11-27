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

id_newtype!(JobId);
id_newtype!(RunnerId);
id_newtype!(
    /// Reserved; queues are not implemented yet.
    QueueId
);

/// A task's key, unique within its job: `[a-z0-9_-]{1,64}`. Deserialization doesn't check the
/// format; `validate_job_spec` reports `BadTaskKey`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(transparent)]
pub struct TaskKey(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid task key {0:?}")]
pub struct InvalidTaskKey(pub String);
coded_diagnostic!(InvalidTaskKey, |_e| Code::BadTaskKey);

impl TaskKey {
    pub fn new(s: impl Into<String>) -> Result<Self, InvalidTaskKey> {
        let s = s.into();
        if Self::is_valid(&s) {
            Ok(Self(s))
        } else {
            Err(InvalidTaskKey(s))
        }
    }

    pub fn is_valid(s: &str) -> bool {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    }

    pub fn as_str(&self) -> &str {
        &self.0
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
