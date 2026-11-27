use core::fmt::{Debug, Display};
use core::hash::Hash;

use chrono::{DateTime, TimeDelta, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The kinds of object stored in the `objects` table.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    Job,
    Runner,
    /// Reserved.
    Webhook,
    /// Reserved.
    Queue,
}

impl ObjectType {
    /// The collection segment in API paths.
    pub const fn url_segment(self) -> &'static str {
        match self {
            Self::Job => "jobs",
            Self::Runner => "runners",
            Self::Webhook => "webhooks",
            Self::Queue => "queues",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Runner => "runner",
            Self::Webhook => "webhook",
            Self::Queue => "queue",
        }
    }
}

/// Inputs for computing derived fields.
#[derive(Clone, Copy, Debug)]
pub struct DeriveCtx {
    pub now: DateTime<Utc>,
    pub runner_stale_after: TimeDelta,
}

/// An object payload type (the part stored in `objects.payload`).
pub trait Spec:
    Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + Sync + 'static
{
    const TYPE: ObjectType;
    type Id: Copy
        + Eq
        + Ord
        + Hash
        + Debug
        + Display
        + Serialize
        + DeserializeOwned
        + From<i64>
        + Into<i64>
        + Send
        + Sync;
    /// Server-computed fields (D36): filled on read and delivery, ignored on write, never stored.
    type Derived: Serialize + DeserializeOwned + Default + Clone + PartialEq + Debug + Send + Sync;

    fn derive(&self, ctx: &DeriveCtx) -> Self::Derived;
}

/// The wire envelope: row columns plus the flattened spec.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct Object<T: Spec> {
    pub id: T::Id,
    pub name: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub derived: T::Derived,
    #[serde(flatten)]
    pub spec: T,
}

impl<T: Spec> Object<T> {
    pub fn with_derived(mut self, ctx: &DeriveCtx) -> Self {
        self.derived = self.spec.derive(ctx);
        self
    }
}

/// Field names used by the envelope; specs must not use them.
pub const ENVELOPE_FIELDS: &[&str] = &[
    "id",
    "name",
    "version",
    "created_at",
    "updated_at",
    "derived",
];
