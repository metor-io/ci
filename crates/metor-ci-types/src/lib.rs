//! Shared domain types and pure logic for metor-ci. Wasm-safe: no I/O, no clock, no async.
#![forbid(unsafe_code)]

#[doc(hidden)]
pub use miette as __miette;

pub mod actor;
pub mod api;
pub mod codes;
pub mod derive;
pub mod event;
pub mod ids;
pub mod job;
pub mod log;
pub mod object;
pub mod runner;
pub mod selector;
pub mod stamp;
pub mod task;
pub mod validate;

pub use actor::{Actor, RunnerCreator};
pub use codes::{Code, Coded};
pub use event::Event;
pub use ids::{JobId, QueueId, RunnerId, TaskKey};
pub use job::{Job, JobDerived, JobFailure, JobState, JobStateKind, TaskCounts};
pub use log::LogStream;
pub use object::{DeriveCtx, Object, ObjectType, Spec};
pub use runner::{Runner, RunnerDerived};
pub use selector::RunnerSelector;
pub use task::{Task, TaskFailure, TaskState, TaskStateKind};
pub use validate::{ValidationError, Violation};
