//! The REST collections and how one object is addressed in a path (D19).

use core::fmt::{self, Debug};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::ApiError;
use super::list::{JobFilter, RunnerFilter};
use super::write::{CreateJob, CreateRunner};
use crate::codes::Code;
use crate::ids::{JobId, RunnerId};
use crate::job::Job;
use crate::object::Spec;
use crate::runner::Runner;

/// An object type exposed as a REST collection.
pub trait Resource: Spec {
    /// The collection path segment: `"jobs"`, `"runners"`.
    const PATH: &'static str;
    /// The `POST` body.
    type Create: Serialize + DeserializeOwned + Debug + Clone + Send + Sync;
    /// The list and watch filter query parameters.
    type Filter: Serialize + DeserializeOwned + Debug + Clone + Default + Send + Sync;

    /// Rejects filters that can't be served on a watch.
    fn check_watch_filter(_: &Self::Filter) -> Result<(), ApiError> {
        Ok(())
    }
}

/// Resources whose objects can be addressed by name as well as by id (D19).
pub trait NameAddressable: Resource {}

impl Resource for Job {
    const PATH: &'static str = "jobs";
    type Create = CreateJob;
    type Filter = JobFilter;
}

impl Resource for Runner {
    const PATH: &'static str = "runners";
    type Create = CreateRunner;
    type Filter = RunnerFilter;

    fn check_watch_filter(f: &RunnerFilter) -> Result<(), ApiError> {
        match f.online {
            Some(_) => Err(ApiError::new(
                Code::FilterNotWatchable,
                "online can't be watched: heartbeats emit no events",
            )
            .with_details(serde_json::json!({"field": "online"}))),
            None => Ok(()),
        }
    }
}

impl NameAddressable for Runner {}

/// A path reference to one object: an id, or a name for [`NameAddressable`] types.
///
/// `Clone`, `Debug` and `PartialEq` are implemented by hand so they don't require `R` itself to
/// implement them.
pub enum Ref<R: Resource> {
    Id(R::Id),
    Name(String),
}

impl<R: Resource> Ref<R> {
    /// Parses a path segment: all digits is an id, anything else a name. Names can't be all
    /// digits (D34), so this is unambiguous.
    pub fn parse(segment: &str) -> Self {
        match segment.parse::<i64>() {
            Ok(n) if segment.bytes().all(|b| b.is_ascii_digit()) => Self::Id(n.into()),
            _ => Self::Name(segment.to_string()),
        }
    }
}

impl<R: Resource> Clone for Ref<R> {
    fn clone(&self) -> Self {
        match self {
            Self::Id(id) => Self::Id(*id),
            Self::Name(n) => Self::Name(n.clone()),
        }
    }
}

impl<R: Resource> Debug for Ref<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "Ref::Id({id})"),
            Self::Name(n) => write!(f, "Ref::Name({n:?})"),
        }
    }
}

impl<R: Resource> PartialEq for Ref<R> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Id(a), Self::Id(b)) => a == b,
            (Self::Name(a), Self::Name(b)) => a == b,
            _ => false,
        }
    }
}

/// The path segment: the decimal id, or the percent-encoded name.
impl<R: Resource> fmt::Display for Ref<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            Self::Name(n) => {
                for b in n.bytes() {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                        write!(f, "{}", b as char)?;
                    } else {
                        write!(f, "%{b:02X}")?;
                    }
                }
                Ok(())
            }
        }
    }
}

impl From<JobId> for Ref<Job> {
    fn from(id: JobId) -> Self {
        Self::Id(id)
    }
}

impl From<RunnerId> for Ref<Runner> {
    fn from(id: RunnerId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<Runner> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<Runner> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}
