//! The runner's error types and their `MCI-4xxx` codes (plan 05 §7.7, D47).

use metor_ci_types::coded_diagnostic;
use metor_ci_types::codes::Code;

/// Errors from an [`Executor`](crate::executor::Executor).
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

/// Errors that end a run: startup, heartbeat and config failures, plus executor and client
/// errors passed through with their own codes.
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use metor_ci_types::Coded;

    use super::*;

    #[test]
    fn codes_registered_and_unique() {
        let codes = [
            ExecError::Prepare(String::new()).code(),
            ExecError::Spawn(String::new()).code(),
            ExecError::Wait(String::new()).code(),
            RunnerError::NameLiveElsewhere(String::new()).code(),
            RunnerError::ObjectDeleted.code(),
            RunnerError::UnexpectedTransition(String::new()).code(),
            ExecError::WorkDir(String::new()).code(),
            RunnerError::Recovery(String::new()).code(),
            RunnerError::JobToken(String::new()).code(),
        ];
        let ids: Vec<&str> = codes.iter().map(|c| c.as_str()).collect();
        let expected: Vec<String> = (4001..=4009).map(|n| format!("MCI-{n}")).collect();
        assert_eq!(ids, expected);
        assert_eq!(codes.iter().collect::<HashSet<_>>().len(), 9);
        assert!(codes.iter().all(|c| *c != Code::Unknown));
    }

    #[test]
    fn runner_error_carries_code() {
        let e = RunnerError::Exec(ExecError::Spawn("x".into()));
        assert_eq!(e.code().as_str(), "MCI-4002");
        let d: &dyn miette::Diagnostic = &e;
        assert_eq!(d.code().map(|c| c.to_string()).as_deref(), Some("MCI-4002"));
    }
}
