//! `GET /{collection}`: paging, ordering and filters (D44.5).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ids::{JobId, QueueId, RunnerId, WebhookId};
use crate::job::JobStateKind;

pub const DEFAULT_LIMIT: u32 = 100;
pub const MAX_LIMIT: u32 = 1000;

/// Paging query parameters.
///
/// Query structs are never `#[serde(flatten)]`ed into each other: serde_urlencoded loses number
/// types through `flatten`.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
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
    /// Newest first (D44.5).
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

/// `GET /jobs` filters. Every field is optional and ANDed.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobFilter {
    /// `?state=pending,blocked`. Matches old or new state on watch (D26).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub state: Option<Vec<JobStateKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<JobId>,
    /// `true` for jobs without a parent, `false` for child jobs (D79).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<bool>,
    /// Jobs that list this one in their `depends_on` (D79).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<JobId>,
    /// The runner that owns the job now: it is claimed, running or cancelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<RunnerId>,
    /// The runner that owns or last owned the job, in any state (D78).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_by: Option<RunnerId>,
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Jobs popped from, or sharing a slot in, this queue (D97).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueId>,
    /// Jobs created by this webhook's deliveries (D97).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookId>,
}

/// `GET /queues` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QueueFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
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
