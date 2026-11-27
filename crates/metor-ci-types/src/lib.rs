//! Shared domain types and pure logic for metor-ci.
//!
//! This crate holds the serde models of every stored object, the HTTP contract ([`api`]), the
//! validators and server-side derivations, and the global error-code registry ([`codes`]). It is
//! wasm-safe: no I/O, no clock and no async. Functions that need the time take `now`.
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
pub use job::{Job, JobDerived, JobFailure, JobState, JobStateKind, TaskCounts, UnknownJobState};
pub use log::{LogStream, UnknownLogStream};
pub use object::{DeriveCtx, Object, ObjectType, Spec};
pub use runner::{Runner, RunnerDerived};
pub use selector::RunnerSelector;
pub use task::{Task, TaskFailure, TaskState, TaskStateKind, UnknownTaskState};
pub use validate::{ValidationError, Violation};
