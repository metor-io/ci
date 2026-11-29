//! Sign-in and access bodies (plan 10): provider and binding creates, the sign-in page's provider
//! list, sessions and sign-in attempts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Ref;
use crate::grant::Grant;
use crate::identity::{IdentityProvider, ProviderKind, RoleBinding, Subject};
use crate::ids::{IdentityProviderId, LoginAttemptId, SessionId};

/// `POST /identity_providers`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CreateIdentityProvider {
    pub name: String,
    #[serde(flatten)]
    pub kind: ProviderKind,
    pub display_name: String,
    pub client_id: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_grant: Option<Grant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_scopes: Vec<String>,
}

fn yes() -> bool {
    true
}

impl CreateIdentityProvider {
    /// Splits the body into the provider name and spec, with no secret yet.
    pub fn into_parts(self) -> (String, IdentityProvider) {
        let provider = IdentityProvider {
            kind: self.kind,
            display_name: self.display_name,
            client_id: self.client_id,
            enabled: self.enabled,
            default_grant: self.default_grant,
            extra_scopes: self.extra_scopes,
            secret_set_at: None,
        };
        (self.name, provider)
    }
}

/// `GET /identity_providers` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IdentityProviderFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `POST /role_bindings`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateRoleBinding {
    pub name: String,
    /// An id or a name; stored as the id.
    pub provider: Ref<IdentityProvider>,
    pub subject: Subject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    pub grant: Grant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl CreateRoleBinding {
    /// Splits the body into the binding name and spec.
    pub fn into_parts(self) -> (String, RoleBinding) {
        let binding = RoleBinding {
            provider: self.provider,
            subject: self.subject,
            when: self.when,
            grant: self.grant,
            description: self.description,
        };
        (self.name, binding)
    }
}

/// `GET /role_bindings` filters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RoleBindingFilter {
    /// Exact match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Bindings for this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<IdentityProviderId>,
}

/// `GET /api/v1/auth/providers`, unauthenticated: what the sign-in page offers.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AuthProviders {
    /// False when the server has no session key and certificate, so no one can sign in.
    pub sign_in: bool,
    /// Enabled providers, by name.
    pub providers: Vec<ProviderButton>,
}

/// One sign-in button.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProviderButton {
    pub name: String,
    pub display_name: String,
    /// `oidc`, `entra` or `github`, for the button's icon.
    pub kind: String,
}

/// A sign-in session, from the `sessions` table (D109).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Session {
    pub id: SessionId,
    pub provider_id: IdentityProviderId,
    /// The provider's name.
    pub provider: String,
    pub subject: String,
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    /// Fixed at sign-in.
    pub grant: Grant,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub last_seen_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub revoked_at: Option<DateTime<Utc>>,
}

/// `GET /sessions` filters. Callers other than admins see only their own sessions.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<IdentityProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Also list revoked and expired sessions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

/// A page of sessions, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionList {
    pub items: Vec<Session>,
    /// Pass as `after` for the next page; `None` on the last.
    #[serde(default)]
    pub next_after: Option<i64>,
}

/// One sign-in attempt that got as far as an identity, or failed trying (§4.1).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LoginAttempt {
    pub id: LoginAttemptId,
    pub provider_id: IdentityProviderId,
    pub at: DateTime<Utc>,
    pub outcome: LoginOutcome,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

/// What became of a sign-in attempt.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoginOutcome {
    /// Redirected to the provider; the callback hasn't come back yet, or never will.
    Pending,
    /// A session was created (`session_id`).
    SignedIn,
    /// No binding matched and the provider has no default grant.
    NoAccess,
    /// The grant was above the delegation's cap.
    ExceedsDelegation,
    /// The provider or the callback failed; `code` is the registry id.
    Failed { code: String, message: String },
}

/// A page of sign-in attempts, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LoginAttemptList {
    pub items: Vec<LoginAttempt>,
    #[serde(default)]
    pub next_after: Option<i64>,
}
