//! The object envelope shared by every stored type.

use core::fmt::{Debug, Display};
use core::hash::Hash;

use chrono::{DateTime, TimeDelta, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The kinds of object stored in the `objects` table and named in authorization `resource(..)` facts.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType {
    Job,
    Runner,
    Queue,
    Webhook,
    IdentityProvider,
    RoleBinding,
    JobSpec,
    Project,
    Artifact,
}

impl ObjectType {
    /// Every object type.
    pub const ALL: [ObjectType; 9] = [
        ObjectType::Job,
        ObjectType::Runner,
        ObjectType::Queue,
        ObjectType::Webhook,
        ObjectType::IdentityProvider,
        ObjectType::RoleBinding,
        ObjectType::JobSpec,
        ObjectType::Project,
        ObjectType::Artifact,
    ];

    /// The collection segment in API paths, such as `"jobs"`.
    #[must_use]
    pub const fn url_segment(self) -> &'static str {
        match self {
            Self::Job => "jobs",
            Self::Runner => "runners",
            Self::Queue => "queues",
            Self::Webhook => "webhooks",
            Self::IdentityProvider => "identity_providers",
            Self::RoleBinding => "role_bindings",
            Self::JobSpec => "job_specs",
            Self::Project => "projects",
            Self::Artifact => "artifacts",
        }
    }

    /// Returns the database enum and datalog value, such as `"job"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Runner => "runner",
            Self::Queue => "queue",
            Self::Webhook => "webhook",
            Self::IdentityProvider => "identity_provider",
            Self::RoleBinding => "role_binding",
            Self::JobSpec => "job_spec",
            Self::Project => "project",
            Self::Artifact => "artifact",
        }
    }

    /// Returns `true` if objects of this type have unique names a right can match.
    #[must_use]
    pub const fn is_named(self) -> bool {
        !matches!(self, Self::Job | Self::Artifact)
    }

    /// Returns `true` if this type controls access itself, or sits above the objects access
    /// covers.
    ///
    /// Rights never reach these, so only the admin role can change them (D161).
    #[must_use]
    pub const fn is_access(self) -> bool {
        matches!(
            self,
            Self::IdentityProvider | Self::RoleBinding | Self::Project
        )
    }

    /// Returns `true` if objects of this type belong to a project (D159): jobs, specs,
    /// webhooks, queues, and artifacts, which are in their job's. Names that are unique are
    /// unique within the project.
    #[must_use]
    pub const fn in_project(self) -> bool {
        matches!(
            self,
            Self::Job | Self::JobSpec | Self::Webhook | Self::Queue | Self::Artifact
        )
    }
}

impl Display for ObjectType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What [`Spec::derive`] needs from the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// The project the object belongs to: always set for the types where
    /// [`ObjectType::in_project`] holds, and never for the others (D159).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ids::ProjectId>,
    /// The global version from the shared sequence; a PUT must quote it.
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
    "project",
    "version",
    "created_at",
    "updated_at",
    "derived",
];
