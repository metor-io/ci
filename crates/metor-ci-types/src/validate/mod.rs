//! Pure validation of creates, updates and deletes.
//!
//! Each `validate_*` function collects every [`Violation`] it can find and returns them as one
//! [`ValidationError`], so a client sees all problems at once. The job validators also check the
//! transition table; callers stamp timestamps first (see [`crate::stamp`]).

mod access;
mod artifact;
mod create;
mod dag;
mod delete;
mod error;
mod grant;
mod id_token;
mod names;
mod spec;
mod update;
mod webhook;

pub use access::{
    validate_identity_provider_create, validate_identity_provider_update,
    validate_role_binding_create, validate_role_binding_update, validate_subject,
};
pub use artifact::{
    MAX_ARTIFACT_PATH, MAX_TASK_GLOBS, validate_artifact_create, validate_artifact_update,
};
pub use create::{
    DEFAULT_JOB_NAME, validate_job_create, validate_job_spec, validate_queue_create,
    validate_runner_create,
};
pub use dag::{topo_order, validate_task_graph};
pub use delete::validate_job_delete;
pub use error::{ValidationError, Violation};
pub use grant::validate_grant;
pub use id_token::{validate_id_token_request, validate_sub_template};
pub use names::{RESERVED_NAMES, validate_addressable_name, validate_job_name};
pub use spec::{MAX_PROGRAM, validate_job_spec_create, validate_job_spec_update};
pub use update::{
    RunnerUpdate, UpdateOutcome, validate_job_update, validate_queue_update, validate_runner_update,
};
pub use webhook::{validate_webhook_create, validate_webhook_update};

#[cfg(test)]
mod tests;
