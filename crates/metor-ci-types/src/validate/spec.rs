//! JobSpec validation (plan 14 §2). Whether the program is a valid spec is checked by the server
//! with the Starlark evaluator; these are the checks that need no evaluator.

use super::names::validate_addressable_name;
use super::{ValidationError, Violation};
use crate::actor::Actor;
use crate::codes::Code;
use crate::object::Object;
use crate::spec::JobSpec;

/// The largest program a spec may hold.
pub const MAX_PROGRAM: usize = 256 << 10;
const MAX_DESCRIPTION: usize = 1024;

/// What a valid spec PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecUpdate {
    Change,
    /// Nothing changed: write nothing (D58).
    NoOp,
}

/// Checks a new spec's name, program size and description.
pub fn validate_job_spec_create(name: &str, spec: &JobSpec) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    v.extend(spec_violations(spec));
    ValidationError::check(v)
}

/// Checks a spec PUT: admins (or the server) only, and a fixed name. The server keeps `inputs`
/// and `revision` itself, so the body's values for them are ignored, not checked.
pub fn validate_job_spec_update(
    old: &Object<JobSpec>,
    new_name: &str,
    new: &JobSpec,
    actor: &Actor,
) -> Result<SpecUpdate, ValidationError> {
    if !matches!(actor, Actor::Admin | Actor::Server) {
        return Err(Violation::new("", Code::RoleNotAllowed, "only admins change specs").into());
    }
    if old.name != new_name {
        return Err(
            Violation::new("/name", Code::ImmutableField, "spec names cannot change").into(),
        );
    }
    if old.spec.program == new.program && old.spec.description == new.description {
        return Ok(SpecUpdate::NoOp);
    }
    ValidationError::check(spec_violations(new)).map(|()| SpecUpdate::Change)
}

fn spec_violations(spec: &JobSpec) -> Vec<Violation> {
    let mut v = Vec::new();
    if spec.program.trim().is_empty() || spec.program.len() > MAX_PROGRAM {
        v.push(Violation::new(
            "/program",
            Code::SpecInvalid,
            format!("programs are 1 byte to {} KiB", MAX_PROGRAM >> 10),
        ));
    }
    if spec
        .description
        .as_ref()
        .is_some_and(|d| d.len() > MAX_DESCRIPTION)
    {
        v.push(Violation::new(
            "/description",
            Code::SpecInvalid,
            format!("descriptions are at most {MAX_DESCRIPTION} bytes"),
        ));
    }
    v
}
