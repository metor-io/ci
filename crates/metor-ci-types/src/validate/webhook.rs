//! Webhook create and update validation (D91, D93, D99).

use super::names::validate_addressable_name;
use super::{ValidationError, Violation, validate_job_spec};
use crate::actor::Actor;
use crate::codes::Code;
use crate::object::Object;
use crate::template::WebhookTemplate;
use crate::webhook::{Verify, Webhook};

const MAX_HEADER: usize = 64;

/// What a valid webhook PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebhookUpdate {
    Change,
    /// Nothing changed: write nothing (D58).
    NoOp,
}

/// Checks a new webhook: its name, verify header, template syntax and template shape, and that
/// no secret is claimed.
pub fn validate_webhook_create(name: &str, hook: &Webhook) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    if hook.secret_set_at.is_some() {
        v.push(Violation::new(
            "/secret_set_at",
            Code::ServerOwnedField,
            "set the secret with PUT /webhooks/{ref}/secret",
        ));
    }
    v.extend(spec_violations(hook));
    ValidationError::check(v)
}

/// Checks a webhook PUT: admins (or the server) only, a fixed name, `secret_set_at` unchanged,
/// and the same checks as create.
pub fn validate_webhook_update(
    old: &Object<Webhook>,
    new_name: &str,
    new: &Webhook,
    actor: &Actor,
) -> Result<WebhookUpdate, ValidationError> {
    if !matches!(actor, Actor::Admin | Actor::Server) {
        return Err(Violation::new("", Code::RoleNotAllowed, "only admins change webhooks").into());
    }
    if old.name != new_name {
        return Err(
            Violation::new("/name", Code::ImmutableField, "webhook names cannot change").into(),
        );
    }
    if old.spec == *new {
        return Ok(WebhookUpdate::NoOp);
    }
    let mut v = Vec::new();
    if *actor != Actor::Server && old.spec.secret_set_at != new.secret_set_at {
        v.push(Violation::new(
            "/secret_set_at",
            Code::ServerOwnedField,
            "set the secret with PUT /webhooks/{ref}/secret",
        ));
    }
    v.extend(spec_violations(new));
    ValidationError::check(v).map(|()| WebhookUpdate::Change)
}

fn spec_violations(hook: &Webhook) -> Vec<Violation> {
    let mut v = Vec::new();
    if let Some(header) = custom_header(&hook.verify)
        && !valid_header(header)
    {
        v.push(Violation::new(
            "/verify/header",
            Code::BadHeaderName,
            format!("invalid header name {header:?}"),
        ));
    }
    if hook.job.parent.is_some() {
        v.push(Violation::new(
            "/job/parent",
            Code::WebhookParent,
            "webhook jobs are root jobs",
        ));
    }
    if let Err(e) = WebhookTemplate::new(hook) {
        v.extend(e.violations);
    }
    // The template's strings are checked as they are; rendering may change them, so the
    // rendered job is validated again for every delivery.
    let (name, job) = hook.job.clone().into_parts();
    if let Err(e) = validate_job_spec(&name, &job) {
        v.extend(e.violations.into_iter().map(|mut x| {
            x.path = format!("/job{}", x.path);
            x
        }));
    }
    v
}

/// The header a custom verify mode names; presets name known-good headers.
fn custom_header(verify: &Verify) -> Option<&str> {
    match verify {
        Verify::Token { header } | Verify::HmacSha256 { header, .. } => Some(header),
        _ => None,
    }
}

fn valid_header(h: &str) -> bool {
    (1..=MAX_HEADER).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
