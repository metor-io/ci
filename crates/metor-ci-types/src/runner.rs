//! The runner object: a process that claims and runs jobs.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::RunnerId;
use crate::object::{DeriveCtx, ObjectType, Spec};

/// A runner's self-description. The runner owns `metadata` and replaces it on every start.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Runner {
    /// Free-form facts that [`RunnerSelector`](crate::RunnerSelector)s match against. See
    /// [`well_known`] for the keys every runner reports.
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
    /// Server-stamped on every PUT the runner makes to itself.
    #[serde(default)]
    pub last_seen: DateTime<Utc>,
}

/// Server-computed runner fields.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RunnerDerived {
    /// `last_seen` is within the server's stale threshold.
    pub online: bool,
}

impl Runner {
    /// Returns `true` if `last_seen` is within `stale_after` of `now`.
    #[must_use]
    pub fn is_online(&self, now: DateTime<Utc>, stale_after: TimeDelta) -> bool {
        self.last_seen + stale_after > now
    }
}

impl Spec for Runner {
    const TYPE: ObjectType = ObjectType::Runner;
    type Id = RunnerId;
    type Derived = RunnerDerived;

    fn derive(&self, ctx: &DeriveCtx) -> RunnerDerived {
        RunnerDerived {
            online: self.is_online(ctx.now, ctx.runner_stale_after),
        }
    }
}

/// Metadata keys every runner reports.
pub mod well_known {
    pub const OS: &str = "os";
    pub const ARCH: &str = "arch";
    pub const CORE_COUNT: &str = "core_count";
    pub const MEMORY: &str = "memory";
    pub const TAGS: &str = "tags";
}
