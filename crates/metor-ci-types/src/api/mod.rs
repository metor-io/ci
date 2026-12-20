//! The HTTP and WebSocket contract shared by the server and the client: request and response
//! bodies, query parameters, routes and headers. Wasm-safe: no HTTP crates.

pub mod access;
pub mod artifact;
pub mod error;
#[cfg(feature = "fixtures")]
pub mod fixtures;
pub mod gate;
pub mod headers;
pub mod id_token;
pub mod info;
pub mod list;
pub mod logs;
pub mod project;
pub mod resource;
pub mod routes;
pub mod spec;
pub mod watch;
pub mod webhook;
pub mod write;

pub use access::{
    AuthProviders, CreateIdentityProvider, CreateRoleBinding, IdentityProviderFilter, LoginAttempt,
    LoginAttemptList, LoginOutcome, ProviderButton, RoleBindingFilter, Session, SessionFilter,
    SessionList,
};
pub use artifact::{
    ActionRun, ArtifactFilter, CreateArtifact, DownloadLink, NewArtifact, RunAction, UploadUrl,
};
pub use error::ApiError;
pub use gate::{AnswerGate, GateAnswered, Place, Preview, PreviewJob};
pub use id_token::{CreateIdToken, IdTokenList, IdTokenRecord, IssuedIdToken};
pub use info::{CallerInfo, ServerInfo};
pub use list::{
    CursorPage, JobFamily, JobFilter, JobSpecFilter, ListResponse, MAX_FAMILY, MAX_FILTER_IDS,
    Order, PageParams, QueueFilter, RunnerFilter,
};
pub use logs::{AppendLogs, AppendLogsResponse, LogChunk, LogChunkIn, LogFrame, LogPage, LogQuery};
pub use project::{CreateProject, ProjectFilter};
pub use resource::{NameAddressable, Ref, Resource};
pub use spec::{
    CheckSpec, CreateJobSpec, RerunParams, RunCancelled, RunCreated, RunPage, RunSpec, SpecChecked,
    SpecRevisionList, SpecRunList,
};
pub use watch::{WatchFrame, WatchParams};
pub use webhook::{
    BodyEncoding, CreateWebhook, Delivery, DeliveryList, DeliveryOutcome, HookResponse, SetSecret,
    WebhookFilter,
};
pub use write::{CreateGate, CreateJob, CreateQueue, CreateRunner, CreateTask, Enqueued, Put};

/// The API version in the path prefix and in [`ServerInfo`].
pub const API_VERSION: u32 = 1;
/// The request body cap. Log appends have their own, [`logs::MAX_APPEND_BYTES`].
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
