//! Who created something.

use serde::{Deserialize, Serialize};

use crate::ids::{JobId, RunnerId, WebhookId};

/// The caller that created a job or queue entry. Server-set at creation and immutable after.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Principal {
    /// A minted token, which names only a role.
    Token { role: String },
    /// A runner acting as itself.
    Runner { id: RunnerId },
    /// A job token: a task of job `id`.
    Job { id: JobId },
    /// A webhook delivery.
    Webhook { id: WebhookId },
    /// Someone who signed in through an identity provider.
    Session {
        /// The provider's name.
        provider: String,
        /// The provider's stable id for them.
        subject: String,
        /// For display, as of sign-in.
        name: String,
    },
}

impl Principal {
    /// The principal as an ID token's `created_by` claim (D240): `token:<role>`,
    /// `runner:<id>`, `job:<id>`, `webhook:<id>` or `session:<provider>:<subject>`. Ids rather
    /// than names, since names can be reused.
    pub fn claim(&self) -> String {
        match self {
            Principal::Token { role } => format!("token:{role}"),
            Principal::Runner { id } => format!("runner:{id}"),
            Principal::Job { id } => format!("job:{id}"),
            Principal::Webhook { id } => format!("webhook:{id}"),
            Principal::Session {
                provider, subject, ..
            } => format!("session:{provider}:{subject}"),
        }
    }

    /// A short label for lists: the session's name, else the kind and id.
    pub fn label(&self) -> String {
        match self {
            Principal::Token { role } => format!("{role} token"),
            Principal::Runner { id } => format!("runner #{id}"),
            Principal::Job { id } => format!("job #{id}"),
            Principal::Webhook { id } => format!("webhook #{id}"),
            Principal::Session { name, .. } => name.clone(),
        }
    }
}
