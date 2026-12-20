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
pub mod artifact;
pub mod codes;
pub mod derive;
pub mod event;
pub mod gate;
pub mod grant;
pub mod id_token;
pub mod identity;
pub mod ids;
pub mod job;
pub mod log;
pub mod metadata;
pub mod object;
pub mod plan;
pub mod principal;
pub mod project;
pub mod queue;
pub mod runner;
pub mod selector;
pub mod spec;
pub mod stamp;
pub mod task;
#[cfg(feature = "template")]
pub mod template;
pub mod test_report;
pub mod trigger;
pub mod validate;
pub mod webhook;

pub use actor::{Actor, RunnerCreator};
pub use artifact::{
    AnnotationStyle, Artifact, ArtifactKind, ArtifactKindName, BlobState, TestCounts, TestFormat,
};
pub use codes::{Code, Coded};
pub use event::Event;
pub use gate::{Gate, Prefill, Submission};
pub use grant::{Grant, GrantRole, Operation, ResourceKind, Right};
pub use identity::{
    BindingMatch, GrantResolution, Identity, IdentityProvider, IdentityProviderDerived,
    MatchOutcome, ProviderKind, RoleBinding, Subject,
};
pub use ids::{
    ArtifactId, DeliveryId, IdentityProviderId, JobId, JobSpecId, LoginAttemptId, ProjectId,
    QueueEntryId, QueueId, RoleBindingId, RunnerId, SessionId, TaskKey, WebhookId,
};
pub use job::{Job, JobDerived, JobFailure, JobState, JobStateKind, TaskCounts, UnknownJobState};
pub use log::{LogStream, UnknownLogStream};
pub use metadata::Metadata;
pub use object::{DeriveCtx, Object, ObjectType, Spec};
pub use plan::{Block, BlockSpec, Plan, PlanProblem, Preset, SpecPin, Stage};
pub use principal::Principal;
pub use project::{DEFAULT_PROJECT, Project};
pub use queue::{Queue, QueueDerived, QueueEntry};
pub use runner::{Runner, RunnerDerived};
pub use selector::RunnerSelector;
pub use task::{Task, TaskFailure, TaskState, TaskStateKind, UnknownTaskState};
pub use trigger::Trigger;
pub use validate::{ValidationError, Violation};
pub use webhook::{BodyFormat, Verify, Webhook, WebhookDerived};
