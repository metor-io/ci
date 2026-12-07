//! Project requests (plan 17 §1, §5).

use serde::{Deserialize, Serialize};

use crate::metadata::Metadata;
use crate::project::Project;

/// `POST /projects`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateProject {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Metadata::is_empty")]
    pub metadata: Metadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token_sub: Option<Vec<String>>,
}

impl CreateProject {
    /// Splits the body into the project's name and spec.
    pub fn into_parts(self) -> (String, Project) {
        (
            self.name,
            Project {
                description: self.description,
                metadata: self.metadata,
                id_token_sub: self.id_token_sub,
            },
        )
    }
}

/// `GET /projects` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}
