//! Identity provider and role binding validation.

use super::names::validate_addressable_name;
use super::{UpdateOutcome, ValidationError, Violation, validate_grant};
use crate::actor::Actor;
use crate::codes::Code;
use crate::identity::{IdentityProvider, ProviderKind, RoleBinding, Subject};
use crate::object::Object;

const MAX_TEXT: usize = 256;
const MAX_DISPLAY: usize = 64;
const MAX_SCOPES: usize = 32;

/// Checks a new provider: its name, kind, URLs, client id, scopes and default grant, and that no
/// secret is claimed.
pub fn validate_identity_provider_create(
    name: &str,
    p: &IdentityProvider,
) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    if p.secret_set_at.is_some() {
        v.push(Violation::new(
            "/secret_set_at",
            Code::ServerOwnedField,
            "set the secret with PUT /identity_providers/{ref}/secret",
        ));
    }
    v.extend(provider_violations(p));
    ValidationError::check(v)
}

/// Checks a provider PUT: admins (or the server) only, a fixed name, `secret_set_at` unchanged,
/// and the same checks as create.
pub fn validate_identity_provider_update(
    old: &Object<IdentityProvider>,
    new_name: &str,
    new: &IdentityProvider,
    actor: &Actor,
) -> Result<UpdateOutcome, ValidationError> {
    check_admin_and_name(actor, &old.name, new_name, "identity providers")?;
    if old.spec == *new {
        return Ok(UpdateOutcome::NoOp);
    }
    let mut v = Vec::new();
    if *actor != Actor::Server && old.spec.secret_set_at != new.secret_set_at {
        v.push(Violation::new(
            "/secret_set_at",
            Code::ServerOwnedField,
            "set the secret with PUT /identity_providers/{ref}/secret",
        ));
    }
    v.extend(provider_violations(new));
    ValidationError::check(v).map(|()| UpdateOutcome::Change)
}

/// Checks a new binding: its name, subject, `when` and grant. The caller resolves `provider` to
/// an existing id first.
pub fn validate_role_binding_create(name: &str, b: &RoleBinding) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    v.extend(binding_violations(b));
    ValidationError::check(v)
}

/// Checks a binding PUT: admins (or the server) only, a fixed name and provider, and the same
/// checks as create.
pub fn validate_role_binding_update(
    old: &Object<RoleBinding>,
    new_name: &str,
    new: &RoleBinding,
    actor: &Actor,
) -> Result<UpdateOutcome, ValidationError> {
    check_admin_and_name(actor, &old.name, new_name, "role bindings")?;
    if old.spec == *new {
        return Ok(UpdateOutcome::NoOp);
    }
    let mut v = Vec::new();
    if old.spec.provider != new.provider {
        v.push(Violation::new(
            "/provider",
            Code::ImmutableField,
            "a binding's provider can't change; create a new binding",
        ));
    }
    v.extend(binding_violations(new));
    ValidationError::check(v).map(|()| UpdateOutcome::Change)
}

fn check_admin_and_name(
    actor: &Actor,
    old: &str,
    new: &str,
    what: &str,
) -> Result<(), ValidationError> {
    if !matches!(actor, Actor::Admin | Actor::Server) {
        return Err(Violation::new(
            "",
            Code::RoleNotAllowed,
            format!("only admins change {what}"),
        )
        .into());
    }
    if old != new {
        return Err(Violation::new(
            "/name",
            Code::ImmutableField,
            format!("{what} can't be renamed"),
        )
        .into());
    }
    Ok(())
}

fn provider_violations(p: &IdentityProvider) -> Vec<Violation> {
    let mut v = Vec::new();
    let mut bad = |path: &str, msg: String| v.push(Violation::new(path, Code::BadProvider, msg));
    if p.display_name.trim().is_empty() || p.display_name.len() > MAX_DISPLAY {
        bad(
            "/display_name",
            format!("display names are 1-{MAX_DISPLAY} characters"),
        );
    }
    if p.client_id.trim().is_empty() || p.client_id.len() > MAX_TEXT {
        bad(
            "/client_id",
            format!("client ids are 1-{MAX_TEXT} characters"),
        );
    }
    match &p.kind {
        ProviderKind::Oidc {
            issuer,
            groups_claim,
        } => {
            if let Some(msg) = url_problem(issuer) {
                bad("/issuer", msg);
            }
            if groups_claim
                .as_ref()
                .is_some_and(|c| c.is_empty() || c.len() > MAX_TEXT)
            {
                bad(
                    "/groups_claim",
                    format!("claim names are 1-{MAX_TEXT} characters"),
                );
            }
        }
        ProviderKind::Entra {
            tenant,
            authority,
            graph_url,
        } => {
            if !is_guid(tenant) {
                bad(
                    "/tenant",
                    "use the tenant id, a GUID; domains and `common` aren't one tenant".into(),
                );
            }
            if let Some(msg) = authority.as_deref().and_then(url_problem) {
                bad("/authority", msg);
            }
            if let Some(msg) = graph_url.as_deref().and_then(url_problem) {
                bad("/graph_url", msg);
            }
        }
        ProviderKind::Github { api_url } => {
            if let Some(msg) = api_url.as_deref().and_then(url_problem) {
                bad("/api_url", msg);
            }
        }
    }
    if p.extra_scopes.len() > MAX_SCOPES {
        bad("/extra_scopes", format!("at most {MAX_SCOPES} scopes"));
    }
    for (i, scope) in p.extra_scopes.iter().enumerate() {
        let ok = (1..=MAX_TEXT).contains(&scope.len())
            && scope
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\');
        if !ok {
            bad(
                &format!("/extra_scopes/{i}"),
                "scopes are printable ASCII without spaces or quotes".into(),
            );
        }
    }
    if let Some(g) = &p.default_grant {
        v.extend(validate_grant("/default_grant", g));
    }
    v
}

/// Checks a binding's subject alone, such as before looking a GitHub login up.
pub fn validate_subject(subject: &Subject) -> Result<(), ValidationError> {
    ValidationError::check(subject_violations(subject))
}

fn subject_violations(subject: &Subject) -> Vec<Violation> {
    let (path, value) = match subject {
        Subject::User { id, login } => {
            if let Some(login) = login
                && !is_github_login(login)
            {
                return vec![Violation::new(
                    "/subject/login",
                    Code::BadSubject,
                    format!("{login:?} is not a GitHub login"),
                )];
            }
            // The server fills the id in from the login before it stores the binding.
            if id.is_empty() && login.is_some() {
                return vec![];
            }
            ("/subject/id", id)
        }
        Subject::Group { id } => ("/subject/id", id),
        Subject::Email { email } => ("/subject/email", email),
    };
    let ok = (1..=MAX_TEXT).contains(&value.len())
        && value.trim() == value
        && (!matches!(subject, Subject::Email { .. }) || value.contains('@'));
    if ok {
        return vec![];
    }
    vec![Violation::new(
        path,
        Code::BadSubject,
        format!("{value:?} is not a valid subject"),
    )]
}

/// GitHub's login rules: 1-39 ASCII letters, digits and single inner hyphens.
fn is_github_login(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
}

/// `8-4-4-4-12` hex digits.
fn is_guid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Why `url` cannot be a provider URL: it must use `https://`, or `http://` on a loopback host
/// (for local and test providers), with no userinfo, query, fragment, whitespace, or control
/// characters.
fn url_problem(url: &str) -> Option<String> {
    if url.len() > MAX_TEXT {
        return Some(format!(
            "URLs need a host and are at most {MAX_TEXT} characters"
        ));
    }
    if url.contains(['?', '#']) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Some("provider URLs take no query, fragment or whitespace".into());
    }
    let (is_http, rest) = if let Some(r) = url.strip_prefix("https://") {
        (false, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (true, r)
    } else {
        return Some("provider URLs start with https://".into());
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Some(format!(
            "URLs need a host and are at most {MAX_TEXT} characters"
        ));
    }
    if authority.contains('@') {
        return Some("provider URLs must not contain userinfo".into());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((host, after)) = v6.split_once(']') else {
            return Some("provider URL has an unclosed IPv6 host".into());
        };
        let port = match after {
            "" => None,
            s => match s.strip_prefix(':') {
                Some(p) => Some(p),
                None => return Some("provider URL has an invalid host".into()),
            },
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Some(format!(
            "URLs need a host and are at most {MAX_TEXT} characters"
        ));
    }
    if let Some(p) = port
        && p.parse::<u16>().is_err()
    {
        return Some("provider URL has an invalid port".into());
    }
    if is_http && !matches!(host, "localhost" | "127.0.0.1" | "::1") {
        return Some("use https; plain http is allowed only for localhost".into());
    }
    None
}

fn binding_violations(b: &RoleBinding) -> Vec<Violation> {
    let mut v = subject_violations(&b.subject);
    if b.grant.is_empty() {
        v.push(Violation::new(
            "/grant",
            Code::BadRight,
            "the grant is empty; set a role or at least one right",
        ));
    }
    v.extend(validate_grant("/grant", &b.grant));
    if b.description.as_ref().is_some_and(|d| d.len() > MAX_TEXT) {
        v.push(Violation::new(
            "/description",
            Code::BadSubject,
            format!("descriptions are at most {MAX_TEXT} characters"),
        ));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Ref;
    use crate::grant::{Grant, GrantRole};

    fn provider(kind: ProviderKind) -> IdentityProvider {
        IdentityProvider {
            kind,
            display_name: "Corp".into(),
            client_id: "abc".into(),
            enabled: true,
            default_grant: None,
            extra_scopes: vec![],
            secret_set_at: None,
        }
    }

    fn codes(r: Result<(), ValidationError>) -> Vec<(String, Code)> {
        r.err()
            .map(|e| e.violations.into_iter().map(|v| (v.path, v.code)).collect())
            .unwrap_or_default()
    }

    #[test]
    fn provider_urls_and_tenants() {
        let oidc = |issuer: &str| {
            provider(ProviderKind::Oidc {
                issuer: issuer.into(),
                groups_claim: None,
            })
        };
        assert!(validate_identity_provider_create("corp", &oidc("https://id.example.com")).is_ok());
        assert!(validate_identity_provider_create("corp", &oidc("http://127.0.0.1:9000")).is_ok());
        for bad in [
            "http://id.example.com",
            "ftp://x",
            "https://",
            "https://x/?a=1",
        ] {
            assert_eq!(
                codes(validate_identity_provider_create("corp", &oidc(bad))),
                [("/issuer".to_string(), Code::BadProvider)],
                "{bad}"
            );
        }
        let entra = |t: &str| {
            provider(ProviderKind::Entra {
                tenant: t.into(),
                authority: None,
                graph_url: None,
            })
        };
        assert!(
            validate_identity_provider_create("e", &entra("9188040d-6c67-4c5b-b112-36a304b66dad"))
                .is_ok()
        );
        for bad in ["a/b", "common", "corp.example.com"] {
            assert_eq!(
                codes(validate_identity_provider_create("e", &entra(bad))),
                [("/tenant".to_string(), Code::BadProvider)]
            );
        }
    }

    #[test]
    fn bindings_need_a_subject_and_a_grant() {
        let binding = |subject, grant| RoleBinding {
            provider: Ref::Id(crate::IdentityProviderId(1)),
            subject,
            when: None,
            grant,
            description: None,
        };
        let user = Grant {
            role: Some(GrantRole::User),
            rights: vec![],
        };
        assert!(
            validate_role_binding_create(
                "devs",
                &binding(
                    Subject::Group {
                        id: "metor-io/core".into()
                    },
                    user.clone()
                )
            )
            .is_ok()
        );
        assert_eq!(
            codes(validate_role_binding_create(
                "devs",
                &binding(
                    Subject::Email {
                        email: "nope".into()
                    },
                    Grant::default()
                )
            )),
            [
                ("/subject/email".to_string(), Code::BadSubject),
                ("/grant".to_string(), Code::BadRight)
            ]
        );
        let user_subject = |id: &str, login: Option<&str>| Subject::User {
            id: id.into(),
            login: login.map(Into::into),
        };
        let check = |s| {
            codes(validate_role_binding_create(
                "devs",
                &binding(s, user.clone()),
            ))
        };
        assert!(check(user_subject("", Some("sphw"))).is_empty());
        assert!(check(user_subject("83453", Some("sphw"))).is_empty());
        for bad in ["-x", "a--b", "has space", &"x".repeat(40)] {
            assert_eq!(
                check(user_subject("", Some(bad))),
                [("/subject/login".to_string(), Code::BadSubject)],
                "{bad}"
            );
        }
        assert_eq!(
            check(user_subject("", None)),
            [("/subject/id".to_string(), Code::BadSubject)]
        );
    }
}
