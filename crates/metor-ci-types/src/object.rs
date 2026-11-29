//! The object envelope shared by every stored type (D3, D36).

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
    Webhook,
    Queue,
    IdentityProvider,
    RoleBinding,
    JobSpec,
}

impl ObjectType {
    /// The collection segment in API paths, such as `"jobs"`.
    pub const fn url_segment(self) -> &'static str {
        match self {
            Self::Job => "jobs",
            Self::Runner => "runners",
            Self::Webhook => "webhooks",
            Self::Queue => "queues",
            Self::IdentityProvider => "identity_providers",
            Self::RoleBinding => "role_bindings",
            Self::JobSpec => "job_specs",
        }
    }

    /// The database enum value, such as `"job"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Runner => "runner",
            Self::Webhook => "webhook",
            Self::Queue => "queue",
            Self::IdentityProvider => "identity_provider",
            Self::RoleBinding => "role_binding",
            Self::JobSpec => "job_spec",
        }
    }
}

/// What [`Spec::derive`] needs from the server.
#[derive(Clone, Copy, Debug)]
pub struct DeriveCtx {
    pub now: DateTime<Utc>,
    /// A runner is offline once `last_seen` is older than this.
    pub runner_stale_after: TimeDelta,
}

/// A stored object's payload: the part of [`Object`] kept in `objects.payload`.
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
    /// Server-computed fields: filled on read and delivery, ignored on write, never stored.
    type Derived: Serialize + DeserializeOwned + Default + Clone + PartialEq + Debug + Send + Sync;

    fn derive(&self, ctx: &DeriveCtx) -> Self::Derived;
}

/// An object as it appears on the wire: the row columns with the spec flattened beside them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct Object<T: Spec> {
    pub id: T::Id,
    pub name: String,
    /// The global version from the shared sequence; a PUT must quote it (D3, D33).
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub derived: T::Derived,
    #[serde(flatten)]
    pub spec: T,
}

impl<T: Spec> Object<T> {
    /// Recomputes `derived` for `ctx`.
    pub fn with_derived(mut self, ctx: &DeriveCtx) -> Self {
        self.derived = self.spec.derive(ctx);
        self
    }
}

/// Field names the envelope owns. A spec's fields must not collide with them, or flattening
/// would be ambiguous.
pub const ENVELOPE_FIELDS: &[&str] = &[
    "id",
    "name",
    "version",
    "created_at",
    "updated_at",
    "derived",
];
