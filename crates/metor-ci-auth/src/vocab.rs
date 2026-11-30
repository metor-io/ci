//! The datalog vocabulary shared by minting, the policy, and the server's request facts.
//! [`Operation`] and [`ResourceKind`] live in `metor-ci-types` because role bindings grant them.

use std::str::FromStr;
use std::time::Duration;

use metor_ci_types::GrantRole;
pub use metor_ci_types::{Operation, ResourceKind};

/// A mintable token role. There is no job role: job tokens are attenuated runner tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Admin,
    Runner,
    User,
}

/// A string that names no [`Role`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown role {0:?}")]
pub struct UnknownRole(pub String);

impl Role {
    /// Every role, for iteration in tests and CLIs.
    pub const ALL: [Role; 3] = [Role::Admin, Role::Runner, Role::User];

    /// Returns the datalog value used in `role(..)`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Runner => "runner",
            Role::User => "user",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<GrantRole> for Role {
    fn from(r: GrantRole) -> Self {
        match r {
            GrantRole::User => Role::User,
            GrantRole::Admin => Role::Admin,
        }
    }
}

/// Parses the datalog value, such as `"runner"`.
impl FromStr for Role {
    type Err = UnknownRole;
    fn from_str(s: &str) -> Result<Self, UnknownRole> {
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownRole(s.to_owned()))
    }
}

/// Block context prefix of a job-token block; the job id follows (`metor-ci:job:42`).
pub const JOB_CONTEXT_PREFIX: &str = "metor-ci:job:";

/// Backstop lifetime of a job token.
pub const JOB_TOKEN_TTL: Duration = Duration::from_secs(24 * 3600);
