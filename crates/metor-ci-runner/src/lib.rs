//! The metor-ci runner: one control loop, shared by every executor, that registers,
//! heartbeats, claims jobs, schedules their task DAGs and ships logs; and the [`Executor`] seam
//! through which an executor prepares a job environment and runs tasks in it.
//!
//! [`start`] is `metor-ci runner start`. [`Runner`] is the embeddable control loop, generic over
//! the executor and over [`ControlPlane`], the slice of the API it uses.

mod acquire;
mod api;
mod config;
mod env;
mod error;
pub mod executor;
#[cfg(test)]
mod fake;
mod heartbeat;
mod job;
mod logs;
mod metadata;
mod outputs;
mod own_jobs;
mod recovery;
mod registration;
mod runner;

pub use api::{ControlPlane, JobEvents};
pub use config::{ExecutorKind, RunnerConfig, StartArgs};
pub use error::{ExecError, RunnerError};
pub use executor::Executor;
pub use executor::local::LocalExecutor;
pub use logs::LogSink;
pub use runner::{Runner, Shutdown, Stopped, start};

/// Sleeps until `at`, or forever if there is no deadline; for `select!` branches whose deadline
/// is optional.
pub(crate) async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
