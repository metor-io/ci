//! What created a job other than an API call.

use serde::{Deserialize, Serialize};

use crate::ids::{ArtifactId, DeliveryId, WebhookId};

/// The controller that created a job. Set by the server at creation and immutable after.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// A webhook delivery. The runner exposes both ids to tasks, which can fetch the full payload
    /// from the delivery API.
    Webhook {
        webhook_id: WebhookId,
        delivery_id: DeliveryId,
    },
    /// Someone ran an action from its job's page (D188).
    Action { artifact_id: ArtifactId },
}
