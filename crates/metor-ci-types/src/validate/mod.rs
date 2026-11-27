//! Pure validation of creates, updates and deletes.

mod create;
mod dag;
mod delete;
mod error;
mod names;
mod update;

pub use create::{
    DEFAULT_JOB_NAME, validate_job_create, validate_job_spec, validate_runner_create,
};
pub use dag::{topo_order, validate_task_graph};
pub use delete::validate_job_delete;
pub use error::{ValidationError, Violation};
pub use names::{RESERVED_NAMES, validate_addressable_name, validate_job_name};
pub use update::{JobUpdate, RunnerUpdate, validate_job_update, validate_runner_update};

#[cfg(test)]
mod tests;
