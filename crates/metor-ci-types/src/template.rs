//! What webhook and sign-in expressions see (D92, D101, D107): a delivery's context and parsed
//! body, and the resolution of a sign-in's grant from its role bindings.
//!
//! The expressions themselves are Starlark (D127), evaluated by `metor-ci-starlark`, which
//! depends on this crate.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::api::Ref;
use crate::coded_diagnostic;
use crate::codes::Code;
use crate::identity::{
    BindingMatch, GrantResolution, Identity, IdentityProvider, MatchOutcome, RoleBinding,
};
use crate::ids::{DeliveryId, WebhookId};
use crate::object::Object;
use crate::webhook::BodyFormat;

/// What a template sees about one delivery (D92).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct HookContext {
    /// The body as [`BodyFormat::parse`] produced it.
    pub body: Value,
    /// URL query parameters; the last value wins for a repeated key.
    pub query: BTreeMap<String, String>,
    /// Lowercase header names.
    pub headers: BTreeMap<String, String>,
    pub webhook: HookInfo,
    pub delivery: DeliveryInfo,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct HookInfo {
    pub id: WebhookId,
    pub name: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DeliveryInfo {
    pub id: DeliveryId,
    pub received_at: DateTime<Utc>,
}

/// A body that doesn't parse as its format.
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("the body is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the body is not valid UTF-8")]
    NotUtf8,
}
coded_diagnostic!(BodyError, |_e| Code::BadRequest);

impl BodyFormat {
    /// Parses a delivery's body. `content_type` decides [`BodyFormat::Auto`].
    pub fn parse(self, content_type: Option<&str>, body: &[u8]) -> Result<Value, BodyError> {
        let format = match self {
            Self::Auto => {
                let mime = content_type
                    .and_then(|c| c.split(';').next())
                    .map(|m| m.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if mime == "application/json" || mime.ends_with("+json") {
                    Self::Json
                } else if mime == "application/x-www-form-urlencoded" {
                    Self::Form
                } else {
                    Self::Text
                }
            }
            f => f,
        };
        Ok(match format {
            Self::Json if body.is_empty() => Value::Null,
            Self::Json => serde_json::from_slice(body)?,
            Self::Form => {
                let mut map = serde_json::Map::new();
                for (k, v) in form_urlencoded::parse(body) {
                    let v = Value::String(v.into_owned());
                    match map.get_mut(k.as_ref()) {
                        Some(Value::Array(list)) => list.push(v),
                        Some(first) => *first = Value::Array(vec![first.take(), v]),
                        None => {
                            map.insert(k.into_owned(), v);
                        }
                    }
                }
                Value::Object(map)
            }
            Self::Text | Self::Auto => Value::String(
                std::str::from_utf8(body)
                    .map_err(|_| BodyError::NotUtf8)?
                    .to_string(),
            ),
        })
    }
}

impl GrantResolution {
    /// Resolves a sign-in's grant (§4.3): the provider's default grant, joined with every
    /// binding of the provider whose subject names `identity` and whose `when`, if any, is true.
    /// A `when` that fails to evaluate counts as no match.
    ///
    /// `when` evaluates one expression for the identity. It is Starlark (D127), which this crate
    /// doesn't build, so the server and CLI pass `metor_ci_starlark`'s.
    pub fn resolve(
        provider: &Object<IdentityProvider>,
        bindings: &[Object<RoleBinding>],
        identity: &Identity,
        when: impl Fn(&str, &Identity) -> Result<bool, String>,
    ) -> Self {
        let default_applied = provider.spec.default_grant.is_some();
        let mut grant = provider.spec.default_grant.clone().unwrap_or_default();
        let mut sorted: Vec<&Object<RoleBinding>> = bindings
            .iter()
            .filter(|b| b.spec.provider == Ref::Id(provider.id))
            .collect();
        sorted.sort_by_key(|b| b.id);
        let matches = sorted
            .into_iter()
            .map(|b| {
                let outcome = if !b.spec.subject.matches(identity) {
                    MatchOutcome::SubjectMismatch
                } else {
                    match b
                        .spec
                        .when
                        .as_deref()
                        .map(|w| when(w, identity))
                    {
                        None | Some(Ok(true)) => MatchOutcome::Matched,
                        Some(Ok(false)) => MatchOutcome::WhenFalse,
                        Some(Err(message)) => MatchOutcome::WhenError { message },
                    }
                };
                if outcome == MatchOutcome::Matched {
                    grant = std::mem::take(&mut grant).join(&b.spec.grant);
                }
                BindingMatch {
                    binding: b.id,
                    name: b.name.clone(),
                    outcome,
                }
            })
            .collect();
        Self {
            default_applied,
            matches,
            grant,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn bodies_parse_by_format() {
        let json = BodyFormat::Auto
            .parse(Some("application/json; charset=utf-8"), br#"{"a":1}"#)
            .unwrap();
        assert_eq!(json, json!({"a": 1}));
        let form = BodyFormat::Auto
            .parse(Some("application/x-www-form-urlencoded"), b"a=1&b=x+y&a=2")
            .unwrap();
        assert_eq!(form, json!({"a": ["1", "2"], "b": "x y"}));
        let text = BodyFormat::Auto.parse(None, b"hello").unwrap();
        assert_eq!(text, json!("hello"));
        let gh = BodyFormat::Auto
            .parse(Some("application/vnd.github+json"), b"{}")
            .unwrap();
        assert_eq!(gh, json!({}));
        assert!(BodyFormat::Json.parse(None, b"{").is_err());
        assert!(BodyFormat::Text.parse(None, &[0xff]).is_err());
    }
}

#[cfg(test)]
mod grant_tests {

    use super::*;
    use crate::grant::{Grant, GrantRole, Operation, ResourceKind, Right};
    use crate::identity::{ProviderKind, Subject};
    use crate::ids::{IdentityProviderId, RoleBindingId};

    fn obj<T: crate::Spec>(id: T::Id, name: &str, spec: T) -> Object<T>
    where
        T::Derived: Default,
    {
        Object {
            id,
            name: name.into(),
            version: 1,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            derived: Default::default(),
            spec,
        }
    }

    fn binding(id: i64, subject: Subject, when: Option<&str>, grant: Grant) -> Object<RoleBinding> {
        obj(
            RoleBindingId(id),
            &format!("b{id}"),
            RoleBinding {
                provider: Ref::Id(IdentityProviderId(1)),
                subject,
                when: when.map(str::to_owned),
                grant,
                description: None,
            },
        )
    }

    /// Stands in for the Starlark evaluator, which this crate doesn't build.
    fn when(expr: &str, who: &Identity) -> Result<bool, String> {
        match expr {
            "name != 'bot'" => Ok(who.name != "bot"),
            other => Err(format!("unknown expression {other}")),
        }
    }

    #[test]
    fn resolves_default_plus_matching_bindings() {
        let read = Grant {
            role: None,
            rights: vec![Right {
                op: Operation::Read,
                resource: ResourceKind::Job,
                name: None,
            }],
        };
        let user = Grant {
            role: Some(GrantRole::User),
            rights: vec![],
        };
        let admin = Grant {
            role: Some(GrantRole::Admin),
            rights: vec![],
        };
        let provider = obj(
            IdentityProviderId(1),
            "gh",
            IdentityProvider {
                kind: ProviderKind::Github { api_url: None },
                display_name: "GitHub".into(),
                client_id: "c".into(),
                enabled: true,
                default_grant: Some(read.clone()),
                extra_scopes: vec![],
                secret_set_at: None,
            },
        );
        let group = |g: &str| Subject::Group { id: g.into() };
        let bindings = [
            binding(3, group("metor-io/core"), Some("name != 'bot'"), admin),
            binding(1, group("metor-io"), None, user),
            binding(2, group("other"), None, Grant::default()),
            binding(
                4,
                group("metor-io"),
                Some("claims.nope.deeper"),
                Grant::default(),
            ),
        ];
        let who = Identity {
            subject: "1".into(),
            email: None,
            name: "ada".into(),
            groups: vec!["metor-io".into(), "metor-io/core".into()],
            claims: serde_json::json!({}),
        };
        let r = GrantResolution::resolve(&provider, &bindings, &who, when);
        assert!(r.default_applied);
        let outcomes: Vec<_> = r
            .matches
            .iter()
            .map(|m| (m.binding.0, &m.outcome))
            .collect();
        assert_eq!(outcomes[0], (1, &MatchOutcome::Matched));
        assert_eq!(outcomes[1], (2, &MatchOutcome::SubjectMismatch));
        assert_eq!(outcomes[2], (3, &MatchOutcome::Matched));
        assert!(matches!(outcomes[3], (4, MatchOutcome::WhenError { .. })));
        assert_eq!(r.grant.role, Some(GrantRole::Admin));
        assert_eq!(r.grant.rights, read.rights);

        let bot = Identity {
            name: "bot".into(),
            ..who
        };
        let r = GrantResolution::resolve(&provider, &bindings, &bot, when);
        assert_eq!(r.matches[2].outcome, MatchOutcome::WhenFalse);
        assert_eq!(r.grant.role, Some(GrantRole::User));
    }
}
