//! The REST collections and how one object is addressed in a path (D19).

use core::fmt::{self, Debug};

use serde::de::{self, DeserializeOwned, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::ApiError;
use super::access::{
    CreateIdentityProvider, CreateRoleBinding, IdentityProviderFilter, RoleBindingFilter,
};
use super::list::{JobFilter, QueueFilter, RunnerFilter};
use super::webhook::{CreateWebhook, WebhookFilter};
use super::write::{CreateJob, CreateQueue, CreateRunner};
use crate::codes::Code;
use crate::identity::{IdentityProvider, RoleBinding};
use crate::ids::{IdentityProviderId, JobId, QueueId, RoleBindingId, RunnerId, WebhookId};
use crate::job::Job;
use crate::object::Spec;
use crate::queue::Queue;
use crate::runner::Runner;
use crate::spec::JobSpec;
use crate::webhook::Webhook;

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

    /// Query pairs a filter carries outside serde, such as a job filter's `meta.*` (D156).
    fn extra_query(_: &Self::Filter) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// Resources whose objects can be addressed by name as well as by id (D19).
pub trait NameAddressable: Resource {}

impl Resource for Job {
    const PATH: &'static str = "jobs";
    type Create = CreateJob;
    type Filter = JobFilter;

    fn check_watch_filter(f: &JobFilter) -> Result<(), ApiError> {
        f.check()
    }

    fn extra_query(f: &JobFilter) -> Vec<(String, String)> {
        f.meta.pairs()
    }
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

impl Resource for Queue {
    const PATH: &'static str = "queues";
    type Create = CreateQueue;
    type Filter = QueueFilter;
}

impl NameAddressable for Queue {}

impl Resource for Webhook {
    const PATH: &'static str = "webhooks";
    type Create = CreateWebhook;
    type Filter = WebhookFilter;
}

impl NameAddressable for Webhook {}

impl Resource for JobSpec {
    const PATH: &'static str = "job_specs";
    type Create = super::CreateJobSpec;
    type Filter = super::list::JobSpecFilter;
}

impl NameAddressable for JobSpec {}

impl Resource for IdentityProvider {
    const PATH: &'static str = "identity_providers";
    type Create = CreateIdentityProvider;
    type Filter = IdentityProviderFilter;
}

impl NameAddressable for IdentityProvider {}

impl Resource for RoleBinding {
    const PATH: &'static str = "role_bindings";
    type Create = CreateRoleBinding;
    type Filter = RoleBindingFilter;
}

impl NameAddressable for RoleBinding {}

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

/// In a body, an id is a JSON number and a name a string.
impl<R: Resource> Serialize for Ref<R> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Id(id) => id.serialize(s),
            Self::Name(n) => s.serialize_str(n),
        }
    }
}

/// Reads a JSON number as an id and a string with [`Ref::parse`].
impl<'de, R: Resource> Deserialize<'de> for Ref<R> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct RefVisitor<R>(core::marker::PhantomData<R>);

        impl<R: Resource> Visitor<'_> for RefVisitor<R> {
            type Value = Ref<R>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an id or a name")
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Ref<R>, E> {
                Ok(Ref::Id(v.into()))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Ref<R>, E> {
                i64::try_from(v)
                    .map(|v| Ref::Id(v.into()))
                    .map_err(|_| E::custom("id out of range"))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Ref<R>, E> {
                Ok(Ref::parse(v))
            }
        }

        d.deserialize_any(RefVisitor(core::marker::PhantomData))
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

impl From<QueueId> for Ref<Queue> {
    fn from(id: QueueId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<Queue> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<Queue> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}

impl From<WebhookId> for Ref<Webhook> {
    fn from(id: WebhookId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<Webhook> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<Webhook> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}

impl From<IdentityProviderId> for Ref<IdentityProvider> {
    fn from(id: IdentityProviderId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<IdentityProvider> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<IdentityProvider> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}

impl From<RoleBindingId> for Ref<RoleBinding> {
    fn from(id: RoleBindingId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<RoleBinding> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<RoleBinding> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}

impl From<crate::ids::JobSpecId> for Ref<JobSpec> {
    fn from(id: crate::ids::JobSpecId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for Ref<JobSpec> {
    fn from(s: &str) -> Self {
        Self::parse(s)
    }
}

impl From<String> for Ref<JobSpec> {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}
