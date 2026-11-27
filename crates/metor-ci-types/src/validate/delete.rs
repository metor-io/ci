use super::{ValidationError, Violation};
use crate::codes::Code;
use crate::ids::JobId;
use crate::job::Job;
use crate::object::Object;

/// Jobs may be deleted only when terminal and no unfinished job depends on them (D44.2).
pub fn validate_job_delete(
    old: &Object<Job>,
    non_terminal_dependents: &[JobId],
) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    if !old.spec.state.is_terminal() {
        v.push(Violation::new(
            "/state",
            Code::JobNotTerminal,
            format!("job {} is {}", old.id, old.spec.state.kind()),
        ));
    }
    if !non_terminal_dependents.is_empty() {
        let ids: Vec<String> = non_terminal_dependents
            .iter()
            .map(ToString::to_string)
            .collect();
        v.push(Violation::new(
            "",
            Code::JobHasDependents,
            format!("jobs {} depend on job {}", ids.join(", "), old.id),
        ));
    }
    ValidationError::check(v)
}
