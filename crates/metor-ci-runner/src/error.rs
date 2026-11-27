use metor_ci_types::coded_diagnostic;
use metor_ci_types::codes::Code;

/// Errors from an [`Executor`](crate::executor::Executor) (plan 05 §7.7).
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("preparing the job environment failed: {0}")]
    Prepare(String),
    #[error("starting the task failed: {0}")]
    Spawn(String),
    #[error("waiting on the task failed: {0}")]
    Wait(String),
    #[error("work dir unusable: {0}")]
    WorkDir(String),
    #[error("recovering leftovers failed: {0}")]
    Recover(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

coded_diagnostic!(ExecError, |e| match e {
    ExecError::Prepare(_) => Code::ExecutorPrepareFailed,
    ExecError::Spawn(_) | ExecError::Io(_) => Code::TaskSpawnFailed,
    ExecError::Wait(_) => Code::TaskWaitFailed,
    ExecError::WorkDir(_) => Code::WorkDirUnusable,
    ExecError::Recover(_) => Code::RecoveryFailed,
});

/// Errors that stop the runner or a job actor.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("runner {0:?} is live elsewhere (pass --takeover to override)")]
    NameLiveElsewhere(String),
    #[error("this runner's object was deleted")]
    ObjectDeleted,
    #[error("the server rejected a transition the runner expected to be valid: {0}")]
    UnexpectedTransition(String),
    #[error("recovery at startup failed: {0}")]
    Recovery(String),
    #[error("could not derive the job token: {0}")]
    JobToken(String),
    #[error("invalid runner config: {0}")]
    Config(String),
    #[error(transparent)]
    Exec(#[from] ExecError),
    #[error(transparent)]
    Client(#[from] metor_ci_client::Error),
}

coded_diagnostic!(RunnerError, |e| match e {
    RunnerError::NameLiveElsewhere(_) => Code::RunnerNameLiveElsewhere,
    RunnerError::ObjectDeleted => Code::RunnerObjectDeleted,
    RunnerError::UnexpectedTransition(_) => Code::UnexpectedTransitionRejected,
    RunnerError::Recovery(_) => Code::RecoveryFailed,
    RunnerError::JobToken(_) => Code::JobTokenMintFailed,
    RunnerError::Config(_) => Code::ConfigInvalid,
    RunnerError::Exec(e) => metor_ci_types::Coded::code(e),
    RunnerError::Client(e) => metor_ci_types::Coded::code(e),
});
