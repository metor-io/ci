//! Projects: groups of jobs, specs, webhooks and queues with their own names (plan 17, D159,
//! D161).

use serde::{Deserialize, Serialize};

use crate::ids::ProjectId;
use crate::metadata::Metadata;
use crate::object::{DeriveCtx, ObjectType, Spec};

/// The project the migration creates and moves every existing object into. It can't be
/// deleted, but is otherwise an ordinary project.
pub const DEFAULT_PROJECT: &str = "default";

/// A project. Its name is its envelope name; it can't be renamed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Project {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Labels for the whole project. Its `git.repo` links commits in every object of the
    /// project that has none closer (D151).
    #[serde(default, skip_serializing_if = "Metadata::is_empty")]
    pub metadata: Metadata,
    /// The claim keys that make up its ID tokens' `sub`, joined as `key:value` (D243). `None`
    /// means the default subject. Admins set it; it applies to tokens minted afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token_sub: Option<Vec<String>>,
}

impl Spec for Project {
    const TYPE: ObjectType = ObjectType::Project;
    type Id = ProjectId;
    type Derived = ();

    fn derive(&self, _ctx: &DeriveCtx) {}
}
