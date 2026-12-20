//! The authorization vocabulary shared by tokens and role bindings: operations, resource kinds,
//! and what a role binding grants.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// An operation named in the `operation(..)` fact.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Create,
    Read,
    Update,
    Delete,
    Watch,
    LogsAppend,
    LogsRead,
    /// Running a JobSpec, which creates the jobs its program returns.
    Run,
    /// Submitting a gate, which is a job (D287).
    Submit,
}

impl Operation {
    /// Every operation.
    pub const ALL: [Operation; 9] = [
        Operation::Create,
        Operation::Read,
        Operation::Update,
        Operation::Delete,
        Operation::Watch,
        Operation::LogsAppend,
        Operation::LogsRead,
        Operation::Run,
        Operation::Submit,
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
            Operation::Run => "run",
            Operation::Submit => "submit",
        }
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`Operation`] or [`ResourceKind`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {kind} {value:?}")]
pub struct UnknownVocab {
    pub kind: &'static str,
    pub value: String,
}

/// Parses the datalog value, such as `"logs_read"`.
impl FromStr for Operation {
    type Err = UnknownVocab;
    fn from_str(s: &str) -> Result<Self, UnknownVocab> {
        Operation::ALL
            .into_iter()
            .find(|o| o.as_str() == s)
            .ok_or_else(|| UnknownVocab {
                kind: "operation",
                value: s.to_owned(),
            })
    }
}

/// The kind of object a request acts on, named in the `resource(..)` fact.
pub type ResourceKind = crate::object::ObjectType;

/// Parses the datalog value, such as `"role_binding"`.
impl FromStr for ResourceKind {
    type Err = UnknownVocab;
    fn from_str(s: &str) -> Result<Self, UnknownVocab> {
        ResourceKind::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownVocab {
                kind: "resource",
                value: s.to_owned(),
            })
    }
}

/// A role a grant may carry: only human roles (`user` or `admin`), never `runner`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum GrantRole {
    User,
    Admin,
}

impl GrantRole {
    /// Returns the datalog value, such as `"admin"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            GrantRole::User => "user",
            GrantRole::Admin => "admin",
        }
    }
}

impl fmt::Display for GrantRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a role binding, or a provider's default, grants a session.
///
/// Rights add to the role; neither narrows the other.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    #[serde(default)]
    pub role: Option<GrantRole>,
    #[serde(default)]
    pub rights: Vec<Right>,
}

impl Grant {
    /// Returns `true` if this grant carries neither a role nor any rights.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.role.is_none() && self.rights.is_empty()
    }

    /// Joins two grants: the higher role and the union of rights in a stable order.
    #[must_use]
    pub fn join(mut self, other: &Grant) -> Grant {
        self.role = self.role.max(other.role);
        self.rights.extend(other.rights.iter().cloned());
        self.rights.sort();
        self.rights.dedup();
        self
    }
}

/// One operation on one kind of resource, optionally only on names matching a glob.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Right {
    pub op: Operation,
    pub resource: ResourceKind,
    /// A glob over object names, with `*` and `?`. `None` matches every object, and also
    /// requests with no named target, such as lists and job creates.
    #[serde(default)]
    pub name: Option<String>,
}

/// The regex that stands for "any object" in a `right(..)` fact.
pub const ANY_NAME: &str = ".*";

impl Right {
    /// The characters a name glob may use besides `*` and `?`.
    pub fn glob_char_ok(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '*' | '?')
    }

    /// The anchored regex for the `right(..)` fact: [`ANY_NAME`] without a glob. Characters
    /// outside [`Right::glob_char_ok`] are escaped, so a glob never smuggles in regex syntax.
    pub fn pattern(&self) -> String {
        let Some(glob) = &self.name else {
            return ANY_NAME.to_owned();
        };
        let mut re = String::from("^");
        for c in glob.chars() {
            match c {
                '*' => re.push_str(".*"),
                '?' => re.push('.'),
                c if c.is_ascii_alphanumeric() || c == '_' => re.push(c),
                c => {
                    re.push('\\');
                    re.push(c);
                }
            }
        }
        re.push('$');
        re
    }
}

impl Right {
    /// Whether this right covers `op` on a `resource` named `name` (`None` for unnamed targets,
    /// which only rights without a glob cover). The same rule as the policy's.
    pub fn covers(&self, op: Operation, resource: ResourceKind, name: Option<&str>) -> bool {
        self.op == op
            && self.resource == resource
            && match (&self.name, name) {
                (None, _) => true,
                (Some(glob), Some(n)) => glob_match(glob.as_bytes(), n.as_bytes()),
                (Some(_), None) => false,
            }
    }
}

impl Grant {
    /// Whether a right, not the role, covers `op` on `resource` named `name`.
    pub fn rights_cover(&self, op: Operation, resource: ResourceKind, name: Option<&str>) -> bool {
        self.rights.iter().any(|r| r.covers(op, resource, name))
    }
}

/// `*` matches any run of bytes, `?` any single byte; everything else matches literally.
fn glob_match(glob: &[u8], s: &[u8]) -> bool {
    let (mut gi, mut si) = (0, 0);
    let (mut star_g, mut star_s) = (None, 0);
    while si < s.len() {
        if gi < glob.len() && (glob[gi] == b'?' || glob[gi] == s[si]) {
            gi += 1;
            si += 1;
        } else if gi < glob.len() && glob[gi] == b'*' {
            star_g = Some(gi);
            gi += 1;
            star_s = si;
        } else if let Some(sg) = star_g {
            gi = sg + 1;
            star_s += 1;
            si = star_s;
        } else {
            return false;
        }
    }
    while gi < glob.len() && glob[gi] == b'*' {
        gi += 1;
    }
    gi == glob.len()
}

impl fmt::Display for Right {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.op, self.resource)?;
        if let Some(n) = &self.name {
            write!(f, " {n:?}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn right(name: Option<&str>) -> Right {
        Right {
            op: Operation::Update,
            resource: ResourceKind::Queue,
            name: name.map(str::to_owned),
        }
    }

    #[test]
    fn globs_become_anchored_regexes() {
        assert_eq!(right(None).pattern(), ".*");
        assert_eq!(right(Some("bench-*")).pattern(), "^bench\\-.*$");
        assert_eq!(right(Some("a.b?")).pattern(), "^a\\.b.$");
    }

    #[test]
    fn covers_matches_globs_like_the_policy() {
        use crate::ObjectType::Queue;
        use Operation::Update;
        let r = right(Some("bench-*"));
        assert!(r.covers(Update, Queue, Some("bench-1")));
        assert!(r.covers(Update, Queue, Some("bench-")));
        assert!(!r.covers(Update, Queue, Some("xbench-1")));
        assert!(!r.covers(Update, Queue, None));
        assert!(!r.covers(Operation::Delete, Queue, Some("bench-1")));
        assert!(right(Some("a?c")).covers(Update, Queue, Some("abc")));
        assert!(!right(Some("a?c")).covers(Update, Queue, Some("ac")));
        assert!(right(None).covers(Update, Queue, None));
        // Pathological multi-star glob finishes in polynomial time, not exponential backtracking.
        let stars = format!("{}x", "*".repeat(60));
        let target = "a".repeat(60);
        assert!(!right(Some(&stars)).covers(Update, Queue, Some(&target)));
    }

    #[test]
    fn join_takes_the_higher_role_and_the_union_of_rights() {
        let a = Grant {
            role: Some(GrantRole::User),
            rights: vec![right(Some("b")), right(None)],
        };
        let b = Grant {
            role: Some(GrantRole::Admin),
            rights: vec![right(None)],
        };
        let j = a.join(&b);
        assert_eq!(j.role, Some(GrantRole::Admin));
        assert_eq!(j.rights, [right(None), right(Some("b"))]);
        assert!(Grant::default().is_empty());
    }

    #[test]
    fn vocab_round_trips() {
        for o in Operation::ALL {
            assert_eq!(o.as_str().parse::<Operation>().unwrap(), o);
            assert_eq!(serde_json::to_value(o).unwrap(), o.as_str());
        }
        for r in ResourceKind::ALL {
            assert_eq!(r.as_str().parse::<ResourceKind>().unwrap(), r);
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
        }
    }
}
