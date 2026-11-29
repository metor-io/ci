//! Sign-in through identity providers (plan 10): the provider and role-binding objects, and the
//! normalized identity a sign-in produces (D103, D106–D108).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::Ref;
use crate::grant::Grant;
use crate::ids::{IdentityProviderId, RoleBindingId};
use crate::object::{DeriveCtx, ObjectType, Spec};

/// A provider people sign in through. Its name is the path segment of `/auth/{name}/…`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IdentityProvider {
    /// Flattened: `{"kind": "entra", "tenant": "…", …}`.
    #[serde(flatten)]
    pub kind: ProviderKind,
    /// The sign-in button's label, such as "Corp Entra".
    pub display_name: String,
    /// The OAuth client id registered with the provider.
    pub client_id: String,
    /// Disabled providers are hidden from the sign-in page and refuse sign-ins. Their live
    /// sessions are unaffected.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Granted to everyone the provider authenticates, joined with matching bindings (D108).
    #[serde(default)]
    pub default_grant: Option<Grant>,
    /// Scopes requested on top of the kind's own, such as Entra's `GroupMember.Read.All`.
    #[serde(default)]
    pub extra_scopes: Vec<String>,
    /// When the client secret was last set; `None` if there is none. Server-owned, as with
    /// webhooks (D94).
    #[serde(default)]
    pub secret_set_at: Option<DateTime<Utc>>,
}

fn yes() -> bool {
    true
}

/// The protocol and presets a provider uses (D103).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any OpenID Connect provider with discovery: Google, Okta, Keycloak, Cognito, …
    Oidc {
        /// The issuer URL; discovery is at `{issuer}/.well-known/openid-configuration`.
        issuer: String,
        /// The ID-token claim that lists groups, such as `groups` or `cognito:groups`.
        #[serde(default)]
        groups_claim: Option<String>,
    },
    /// Microsoft Entra ID, one tenant. Users are keyed by `oid`, groups by object id (D111).
    Entra {
        /// The tenant id, a GUID.
        tenant: String,
        /// The sign-in authority for sovereign clouds, such as `https://login.microsoftonline.us`.
        /// `None` means the global `https://login.microsoftonline.com`.
        #[serde(default)]
        authority: Option<String>,
        /// The Microsoft Graph root for group overage, such as `https://graph.microsoft.us`.
        /// `None` means `https://graph.microsoft.com`.
        #[serde(default)]
        graph_url: Option<String>,
    },
    /// GitHub over OAuth2 and its REST API; groups are `org` and `org/team` slugs.
    Github {
        /// The REST API root for GitHub Enterprise Server, such as
        /// `https://github.example.com/api/v3`. `None` means github.com.
        #[serde(default)]
        api_url: Option<String>,
    },
}

impl ProviderKind {
    /// The kind's name, such as `"entra"`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            ProviderKind::Oidc { .. } => "oidc",
            ProviderKind::Entra { .. } => "entra",
            ProviderKind::Github { .. } => "github",
        }
    }
}

impl Spec for IdentityProvider {
    const TYPE: ObjectType = ObjectType::IdentityProvider;
    type Id = IdentityProviderId;
    type Derived = IdentityProviderDerived;

    fn derive(&self, _ctx: &DeriveCtx) -> IdentityProviderDerived {
        IdentityProviderDerived {
            secret_set: self.secret_set_at.is_some(),
        }
    }
}

/// Server-computed provider fields (D36).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IdentityProviderDerived {
    pub secret_set: bool,
}

impl IdentityProvider {
    /// The path the provider named `name` redirects back to, below the server's public URL.
    /// Register `{public_url}{path}` with the provider.
    pub fn callback_path(name: &str) -> String {
        format!("/auth/{name}/callback")
    }
}

/// A rule granting a provider's user or group a role and rights (D105, D107).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RoleBinding {
    /// Stored as the id.
    pub provider: Ref<IdentityProvider>,
    pub subject: Subject,
    /// A Starlark expression over the [`Identity`] (D127); it can only narrow the subject match.
    #[serde(default)]
    pub when: Option<String>,
    pub grant: Grant,
    #[serde(default)]
    pub description: Option<String>,
}

impl Spec for RoleBinding {
    const TYPE: ObjectType = ObjectType::RoleBinding;
    type Id = RoleBindingId;
    type Derived = ();

    fn derive(&self, _ctx: &DeriveCtx) {}
}

/// Who a role binding applies to (D107).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    /// The provider's stable user id: OIDC `sub`, Entra `oid`, GitHub's numeric user id.
    ///
    /// For a GitHub provider, a binding may give `login` instead of `id`. The server looks the
    /// login up when the binding is saved and stores both, but matches only the id, because a
    /// login can be renamed and then claimed by someone else.
    User {
        #[serde(default)]
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    /// A verified email address, compared case-insensitively.
    Email { email: String },
    /// An Entra group object id, a value of an OIDC provider's groups claim, or a GitHub `org`
    /// or `org/team` slug.
    Group { id: String },
}

impl Subject {
    /// Whether this subject names `identity`, without any `when`.
    pub fn matches(&self, identity: &Identity) -> bool {
        match self {
            Subject::User { id, .. } => !id.is_empty() && *id == identity.subject,
            Subject::Email { email } => identity
                .email
                .as_ref()
                .is_some_and(|e| e.eq_ignore_ascii_case(email)),
            Subject::Group { id } => identity.groups.iter().any(|g| g == id),
        }
    }
}

/// Who signed in, normalized across provider kinds. Also the context of a binding's `when`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Identity {
    /// The provider's stable user id.
    pub subject: String,
    /// Only when the provider marks it verified.
    #[serde(default)]
    pub email: Option<String>,
    /// For display: the name, else the login or preferred username, else the subject.
    pub name: String,
    #[serde(default)]
    pub groups: Vec<String>,
    /// The raw ID-token claims (OIDC, Entra) or GitHub's `/user` object.
    #[serde(default)]
    pub claims: serde_json::Value,
}

/// How a sign-in's grant came about (§4.3): the provider's default, joined with every matching
/// binding. Also what `role-binding test` prints.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GrantResolution {
    /// Whether the provider's `default_grant` contributed.
    pub default_applied: bool,
    /// Every binding of the provider, in id order, and whether it applied.
    pub matches: Vec<BindingMatch>,
    /// The joined grant; empty means the sign-in is refused (D108).
    pub grant: Grant,
}

/// A role binding's contribution to a sign-in, as `role-binding test` reports it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BindingMatch {
    pub binding: RoleBindingId,
    pub name: String,
    pub outcome: MatchOutcome,
}

/// Whether one binding applied.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MatchOutcome {
    Matched,
    /// The subject doesn't name the identity.
    SubjectMismatch,
    /// `when` was false.
    WhenFalse,
    /// `when` failed to evaluate, so the binding doesn't apply.
    WhenError {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_match_ids_verified_emails_and_groups() {
        let who = Identity {
            subject: "583231".into(),
            email: Some("Ada@Example.com".into()),
            name: "ada".into(),
            groups: vec!["metor-io".into(), "metor-io/core".into()],
            claims: serde_json::Value::Null,
        };
        let user = |id: &str| Subject::User {
            id: id.into(),
            login: None,
        };
        let group = |id: &str| Subject::Group { id: id.into() };
        assert!(user("583231").matches(&who));
        assert!(!user("58323").matches(&who));
        assert!(
            Subject::Email {
                email: "ada@example.com".into()
            }
            .matches(&who)
        );
        assert!(group("metor-io/core").matches(&who));
        assert!(!group("metor-io/ops").matches(&who));
        let unverified = Identity { email: None, ..who };
        assert!(
            !Subject::Email {
                email: "ada@example.com".into()
            }
            .matches(&unverified)
        );
    }
}
