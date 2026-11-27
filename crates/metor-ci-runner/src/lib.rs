//! The metor-ci runner (plan 05): a shared control loop over an [`executor::Executor`].

mod acquire;
pub mod api;
pub mod config;
#[cfg(test)]
mod config_tests;
pub mod env;
pub mod error;
pub mod executor;
#[cfg(test)]
mod fake;
mod heartbeat;
mod job;
pub mod logs;
pub mod metadata;
mod own_jobs;
mod recovery;
pub mod registration;
mod runner;
mod supervisor;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod token;

pub use api::ControlPlane;
pub use config::{ExecutorKind, RunnerConfig, StartArgs};
pub use error::{ExecError, RunnerError};
pub use executor::local::LocalExecutor;
pub use runner::{Runner, Shutdown, Stopped, start};
