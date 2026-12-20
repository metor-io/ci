//! Grant validation.

use super::Violation;
use crate::codes::Code;
use crate::grant::{Grant, Operation, ResourceKind, Right};

const MAX_RIGHTS: usize = 256;
const MAX_GLOB: usize = 128;

/// Checks a grant found at JSON pointer `at`: at most 256 rights, none on access objects or
/// `logs_append`, and names only as short globs on named resources.
pub fn validate_grant(at: &str, grant: &Grant) -> Vec<Violation> {
    let mut v = Vec::new();
    if grant.rights.len() > MAX_RIGHTS {
        v.push(Violation::new(
            format!("{at}/rights"),
            Code::BadRight,
            format!("at most {MAX_RIGHTS} rights"),
        ));
    }
    for (i, r) in grant.rights.iter().enumerate() {
        if let Some(msg) = right_problem(r) {
            v.push(Violation::new(
                format!("{at}/rights/{i}"),
                Code::BadRight,
                msg,
            ));
        }
    }
    v
}

fn right_problem(r: &Right) -> Option<String> {
    if r.resource.is_access() {
        return Some(format!(
            "{} is managed by the admin role only; grant role admin instead",
            r.resource
        ));
    }
    if r.op == Operation::LogsAppend {
        return Some("logs_append belongs to runners and can't be granted".into());
    }
    // Artifacts held actions, run by label, before gates replaced them (D291). The right now allows
    // nothing, but a stored grant that has it must still sign people in.
    let runs_actions = r.op == Operation::Run && r.resource == ResourceKind::Artifact;
    if r.op == Operation::Run && r.resource != ResourceKind::JobSpec && !runs_actions {
        return Some("run applies to job_spec only".into());
    }
    // Gates are jobs, submitted by name (D287).
    let submits = r.op == Operation::Submit;
    if submits && r.resource != ResourceKind::Job {
        return Some("submit applies to job (gates) only".into());
    }
    let name = r.name.as_deref()?;
    if !r.resource.is_named() && !runs_actions && !submits {
        return Some(format!("{} names are labels; drop `name`", r.resource));
    }
    if name.is_empty() || name.len() > MAX_GLOB || !name.chars().all(Right::glob_char_ok) {
        return Some(format!(
            "name globs are 1-{MAX_GLOB} characters of [A-Za-z0-9._*?-]"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grant::ResourceKind;

    fn r(op: Operation, resource: ResourceKind, name: Option<&str>) -> Right {
        Right {
            op,
            resource,
            name: name.map(str::to_owned),
        }
    }

    #[test]
    fn rejects_access_logs_append_job_names_and_bad_globs() {
        let grant = Grant {
            role: None,
            rights: vec![
                r(Operation::Update, ResourceKind::Queue, Some("bench-*")),
                r(Operation::Update, ResourceKind::RoleBinding, None),
                r(Operation::LogsAppend, ResourceKind::Job, None),
                r(Operation::Create, ResourceKind::Job, Some("x")),
                r(Operation::Read, ResourceKind::Webhook, Some("a/b")),
                r(Operation::Delete, ResourceKind::Runner, Some("")),
            ],
        };
        let paths: Vec<_> = validate_grant("/grant", &grant)
            .into_iter()
            .map(|v| (v.path, v.code))
            .collect();
        assert_eq!(
            paths,
            (1..=5)
                .map(|i| (format!("/grant/rights/{i}"), Code::BadRight))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn actions_run_by_label() {
        let grant = Grant {
            role: None,
            rights: vec![
                r(Operation::Run, ResourceKind::Artifact, Some("Deploy*")),
                r(Operation::Run, ResourceKind::Job, None),
                r(Operation::Read, ResourceKind::Artifact, Some("x")),
                r(Operation::Submit, ResourceKind::Job, Some("Deploy*")),
                r(Operation::Submit, ResourceKind::Queue, None),
            ],
        };
        let paths: Vec<_> = validate_grant("/grant", &grant)
            .into_iter()
            .map(|v| v.path)
            .collect();
        assert_eq!(
            paths,
            ["/grant/rights/1", "/grant/rights/2", "/grant/rights/4"]
        );
    }
}
