//! `GET /{collection}`: paging, ordering and filters.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::codes::Code;
use crate::ids::{JobId, JobSpecId, QueueId, RunnerId, WebhookId};
use crate::job::{Job, JobStateKind};
use crate::object::Object;

pub const DEFAULT_LIMIT: u32 = 100;
pub const MAX_LIMIT: u32 = 1000;

/// Paging query parameters.
///
/// Query structs are never `#[serde(flatten)]`ed into each other: serde_urlencoded loses number
/// types through `flatten`.
#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Exclusive id cursor in the direction of `order`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Order>,
}

impl PageParams {
    /// The effective page size: `limit` clamped to `1..=MAX_LIMIT`, or [`DEFAULT_LIMIT`].
    pub fn limit(&self) -> u32 {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }

    /// The effective order; newest first by default.
    pub fn order(&self) -> Order {
        self.order.unwrap_or_default()
    }
}

/// Id order of a listing.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    Asc,
    /// Newest first.
    #[default]
    Desc,
}

/// One page of a listing.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "T: Serialize + DeserializeOwned")]
pub struct ListResponse<T> {
    pub items: Vec<T>,
    /// Pass as `after` for the next page; `None` on the last page.
    pub next_after: Option<i64>,
    /// The event high-water mark at read time. Passing it as the watch `since` gives a gap-free
    /// list-then-watch.
    pub as_of: i64,
}

/// One cursor-paged slice of non-object records, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CursorPage<T> {
    pub items: Vec<T>,
    /// Pass as `after` for the next page; `None` on the last.
    #[serde(default)]
    pub next_after: Option<i64>,
}

/// `GET /jobs` filters. Every field is optional and ANDed.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobFilter {
    /// Only objects in this project. Nested routes set it from the path (D165).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ids::ProjectId>,
    /// `?state=pending,blocked`. Matches old or new state on watch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub state: Option<Vec<JobStateKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<JobId>,
    /// `true` for jobs without a parent, `false` for child jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<bool>,
    /// Jobs that list this one in their `depends_on`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<JobId>,
    /// The runner that owns the job now: it is claimed, running or cancelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<RunnerId>,
    /// The runner that owns or last owned the job, in any state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_by: Option<RunnerId>,
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Jobs popped from, or sharing a slot in, this queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueId>,
    /// Jobs created by this webhook's deliveries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookId>,
    /// Jobs created by running this action (D188).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<crate::ids::ArtifactId>,
    /// `?ids=4,7,9`: these jobs, at most [`MAX_FILTER_IDS`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub ids: Option<Vec<JobId>>,
    /// `?linked_to=4,7`: jobs whose `parent`, or one of whose `depends_on`, is in the list, at
    /// most [`MAX_FILTER_IDS`]. A watch on it hears of new children and dependents.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub linked_to: Option<Vec<JobId>>,
    /// Jobs created by runs of this spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<JobSpecId>,
    /// With `spec`: jobs created by this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_run: Option<u64>,
    /// `?meta.KEY=VALUE`: jobs whose metadata holds each entry (D156). Sent and read as query
    /// pairs, not by serde; see [`MetaFilter`](crate::metadata::MetaFilter).
    #[serde(skip)]
    pub meta: crate::metadata::MetaFilter,
}

/// The most ids one `ids` or `linked_to` filter takes.
pub const MAX_FILTER_IDS: usize = 1000;

impl JobFilter {
    /// Rejects id lists longer than [`MAX_FILTER_IDS`], on lists and watches alike.
    pub fn check(&self) -> Result<(), ApiError> {
        for (field, ids) in [("ids", &self.ids), ("linked_to", &self.linked_to)] {
            if ids.as_ref().is_some_and(|ids| ids.len() > MAX_FILTER_IDS) {
                return Err(ApiError::new(
                    Code::BadRequest,
                    format!("{field} takes at most {MAX_FILTER_IDS} ids"),
                )
                .with_details(serde_json::json!({ "field": field })));
            }
        }
        Ok(())
    }
}

/// The most jobs one family holds.
pub const MAX_FAMILY: usize = 1000;

/// `GET /jobs/{id}/family`: a job's whole family. Its root's descendants and
/// dependents, all the way down, then everything they depend on or descend from, all the way
/// up.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobFamily {
    /// The topmost ancestor of the job asked about, by `parent`.
    pub root: JobId,
    /// The members reached walking down from `root`. The rest of `jobs` is upstream of them.
    pub down: Vec<JobId>,
    /// Every member, by id ascending.
    pub jobs: Vec<Object<Job>>,
    /// Whether the family has more than [`MAX_FAMILY`] jobs, and `jobs` stops there.
    pub truncated: bool,
    /// The event high-water mark at read time, the `since` for a gap-free watch.
    pub as_of: i64,
}

/// `GET /job_specs` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobSpecFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Only objects in this project. Nested routes set it from the path (D165).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ids::ProjectId>,
}

/// `GET /queues` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QueueFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Only objects in this project. Nested routes set it from the path (D165).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ids::ProjectId>,
}

/// `GET /runners` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RunnerFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// List-only: heartbeats emit no events, so it can't be watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
}

/// Serde adapters for `a,b,c` lists in query strings.
pub mod comma_list {
    use core::fmt::Display;
    use core::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    pub mod option {
        use super::*;

        pub fn serialize<T: Display, S: Serializer>(
            v: &Option<Vec<T>>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            match v {
                Some(items) => s.serialize_str(
                    &items
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, T, D>(d: D) -> Result<Option<Vec<T>>, D::Error>
        where
            T: FromStr,
            T::Err: Display,
            D: Deserializer<'de>,
        {
            let Some(s) = Option::<String>::deserialize(d)? else {
                return Ok(None);
            };
            s.split(',')
                .filter(|p| !p.is_empty())
                .map(|p| p.parse().map_err(serde::de::Error::custom))
                .collect::<Result<Vec<T>, _>>()
                .map(Some)
        }
    }
}
