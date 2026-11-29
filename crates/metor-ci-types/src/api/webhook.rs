//! Webhook bodies: create, secret, the delivery history and the `/hooks/{name}` response
//! (plan 09 §2.4, D94–D96).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Ref;
use crate::ids::{DeliveryId, JobId, QueueEntryId, WebhookId};
use crate::spec::JobSpec;
use crate::validate::Violation;
use crate::webhook::{BodyFormat, Verify, Webhook};

/// `POST /webhooks`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateWebhook {
    pub name: String,
    /// The spec to run, by id or name (D132).
    pub spec: Ref<JobSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default)]
    pub verify: Verify,
    #[serde(default)]
    pub body_format: BodyFormat,
}

impl CreateWebhook {
    /// Splits the body into the webhook name and spec, with no secret yet.
    pub fn into_parts(self) -> (String, Webhook) {
        let hook = Webhook {
            spec: self.spec,
            args: self.args,
            when: self.when,
            verify: self.verify,
            body_format: self.body_format,
            secret_set_at: None,
        };
        (self.name, hook)
    }
}

/// `GET /webhooks` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WebhookFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `PUT /webhooks/{ref}/secret`: sets or rotates the secret. It is never readable (D94).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SetSecret {
    pub secret: String,
}

/// Never prints the secret.
impl std::fmt::Debug for SetSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetSecret").finish_non_exhaustive()
    }
}

/// One received request, as `GET /webhooks/{ref}/deliveries[/{id}]` reports it (D95).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Delivery {
    pub id: DeliveryId,
    pub webhook_id: WebhookId,
    pub received_at: DateTime<Utc>,
    /// Lowercase names. The verify header, `authorization` and `cookie` are never stored.
    pub headers: BTreeMap<String, String>,
    /// Only on the single-delivery read, and never for a rejected delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default)]
    pub body_encoding: BodyEncoding,
    pub outcome: DeliveryOutcome,
    /// The spec run it started, if one was (D132).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
    /// The run's first job, if it created one.
    #[serde(default)]
    pub job_id: Option<JobId>,
    /// The queue entry created, if the job was enqueued.
    #[serde(default)]
    pub entry_id: Option<QueueEntryId>,
}

/// How [`Delivery::body`] is encoded.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BodyEncoding {
    #[default]
    Utf8,
    /// The body wasn't valid UTF-8.
    Base64,
}

/// What became of a delivery.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryOutcome {
    /// The spec ran (`run`) and created its jobs (`job_id` is the first).
    Created,
    /// The job was enqueued (`entry_id`).
    Enqueued,
    /// `when` was false.
    Skipped,
    /// Verification or body parsing failed; `code` is the registry id answered.
    Rejected { code: String },
    /// `when` or `args` failed to evaluate, or the spec's program failed.
    RenderFailed { message: String },
    /// The arguments or the jobs the spec returned failed validation.
    Invalid { violations: Vec<Violation> },
}

/// A page of deliveries, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeliveryList {
    pub items: Vec<Delivery>,
    /// Pass as `after` for the next page; `None` on the last.
    #[serde(default)]
    pub next_after: Option<i64>,
}

/// The body of a successful `POST /hooks/{name}`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookResponse {
    pub delivery_id: DeliveryId,
    /// The spec run the delivery started (D132).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<JobId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<QueueEntryId>,
    /// `when` was false, so no job was created.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
}
