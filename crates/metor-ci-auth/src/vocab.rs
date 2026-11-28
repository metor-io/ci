//! The datalog vocabulary shared by minting, the policy and the server's request facts.

use std::str::FromStr;
use std::time::Duration;

/// A mintable token role (D30). There is no job role: job tokens are attenuated runner tokens.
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

    /// The datalog value used in `role(..)`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Runner => "runner",
            Role::User => "user",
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

/// An operation named in the `operation(..)` fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    Create,
    Read,
    Update,
    Delete,
    Watch,
    LogsAppend,
    LogsRead,
}

impl Operation {
    /// Every operation.
    pub const ALL: [Operation; 7] = [
        Operation::Create,
        Operation::Read,
        Operation::Update,
        Operation::Delete,
        Operation::Watch,
        Operation::LogsAppend,
        Operation::LogsRead,
    ];

    /// The datalog value, such as `"logs_append"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Operation::Create => "create",
            Operation::Read => "read",
            Operation::Update => "update",
            Operation::Delete => "delete",
            Operation::Watch => "watch",
            Operation::LogsAppend => "logs_append",
            Operation::LogsRead => "logs_read",
        }
    }
}

/// The kind of object a request acts on, named in the `resource(..)` fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Job,
    Runner,
    Queue,
    Webhook,
}

impl ResourceKind {
    /// The datalog value, such as `"job"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ResourceKind::Job => "job",
            ResourceKind::Runner => "runner",
            ResourceKind::Queue => "queue",
            ResourceKind::Webhook => "webhook",
        }
    }
}

/// Block context prefix of a job-token block; the job id follows (`metor-ci:job:42`).
pub const JOB_CONTEXT_PREFIX: &str = "metor-ci:job:";

/// Backstop lifetime of a job token (D31).
pub const JOB_TOKEN_TTL: Duration = Duration::from_secs(24 * 3600);
