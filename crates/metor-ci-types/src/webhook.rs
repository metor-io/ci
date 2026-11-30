//! The webhook object: turns requests from services that can't send tokens into jobs (D91–D99).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::Ref;
use crate::ids::WebhookId;
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::spec::JobSpec;

/// A trigger for a spec, and how to accept deliveries for it (D132).
///
/// Senders POST to `/hooks/{name}`. The server verifies the request, evaluates `when`, then
/// `args`, and runs the spec with them (D96).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Webhook {
    /// The spec a delivery runs; stored by id.
    pub spec: Ref<JobSpec>,
    /// A Starlark expression over the delivery giving the spec's arguments as a dict, such as
    /// `{"ref": body.ref, "sha": body.after}`. Without one, the spec runs with its defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// A Starlark expression; a delivery for which it is false runs nothing (D92).
    #[serde(default)]
    pub when: Option<String>,
    /// How the sender proves itself (D93).
    #[serde(default)]
    pub verify: Verify,
    #[serde(default)]
    pub body_format: BodyFormat,
    /// When the secret was last set; `None` if there is none. Server-owned (D94).
    #[serde(default)]
    pub secret_set_at: Option<DateTime<Utc>>,
}

/// How a delivery is authenticated (D93).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verify {
    /// Anyone who can reach the URL may trigger the webhook.
    #[default]
    None,
    /// The header carries the secret itself (GitLab style), compared in constant time.
    Token { header: String },
    /// The header carries a hex HMAC-SHA256 of the raw body, keyed by the secret, after an
    /// optional prefix such as `sha256=` (GitHub style).
    HmacSha256 {
        header: String,
        #[serde(default)]
        prefix: Option<String>,
    },
    /// GitHub: `X-Hub-Signature-256: sha256=<hex>`.
    Github,
    /// GitLab: `X-GitLab-Token: <secret>`.
    Gitlab,
}

/// A [`Verify`] mode with presets expanded and header names lowercased.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scheme {
    Token { header: String },
    HmacSha256 { header: String, prefix: String },
}

impl Verify {
    /// The check to run, or `None` for [`Verify::None`].
    pub fn scheme(&self) -> Option<Scheme> {
        Some(match self {
            Self::None => return None,
            Self::Token { header } => Scheme::Token {
                header: header.to_ascii_lowercase(),
            },
            Self::HmacSha256 { header, prefix } => Scheme::HmacSha256 {
                header: header.to_ascii_lowercase(),
                prefix: prefix.clone().unwrap_or_default(),
            },
            Self::Github => Scheme::HmacSha256 {
                header: "x-hub-signature-256".into(),
                prefix: "sha256=".into(),
            },
            Self::Gitlab => Scheme::Token {
                header: "x-gitlab-token".into(),
            },
        })
    }

    /// The header the check reads, which is never stored with a delivery.
    pub fn header(&self) -> Option<String> {
        self.scheme().map(|s| match s {
            Scheme::Token { header } | Scheme::HmacSha256 { header, .. } => header,
        })
    }
}

/// How a delivery's body becomes the template's `body` (D98).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BodyFormat {
    /// JSON for `application/json` and `*+json`, form for
    /// `application/x-www-form-urlencoded`, text otherwise.
    #[default]
    Auto,
    Json,
    /// `a=1&b=2` becomes a map; a repeated key becomes a list.
    Form,
    /// The body as one string.
    Text,
}

impl Spec for Webhook {
    const TYPE: ObjectType = ObjectType::Webhook;
    type Id = WebhookId;
    type Derived = WebhookDerived;

    fn derive(&self, _ctx: &DeriveCtx) -> WebhookDerived {
        WebhookDerived {
            secret_set: self.secret_set_at.is_some(),
        }
    }
}

/// Server-computed webhook fields (D36).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WebhookDerived {
    /// A secret is stored. A webhook whose `verify` needs one rejects deliveries until it is.
    pub secret_set: bool,
}
