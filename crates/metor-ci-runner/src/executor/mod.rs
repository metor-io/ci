//! The executor boundary. The control loop owns scheduling, state, logs and
//! cancellation decisions; an executor only prepares a job environment and runs/kills tasks in it.

pub mod local;

use std::collections::BTreeMap;
use std::future::Future;

use bytes::Bytes;
use metor_ci_types::{JobId, LogStream, TaskKey};
use tokio::sync::mpsc;
use url::Url;

use crate::error::ExecError;

/// Creates job environments.
pub trait Executor: Send + Sync + 'static {
    type Env: JobEnv;
    /// `metadata["executor"]`.
    fn kind(&self) -> &'static str;
    fn detect_metadata(&self) -> BTreeMap<String, serde_json::Value>;
    /// Once at startup, before claiming: kills and cleans leftovers of a previous process.
    fn recover(&self) -> impl Future<Output = Result<RecoveryReport, ExecError>> + Send;
    /// Creates the per-job environment. Must not touch the API.
    fn prepare(
        &self,
        job: &JobContext,
    ) -> impl Future<Output = Result<Self::Env, ExecError>> + Send;
}

/// One job's environment.
pub trait JobEnv: Send + Sync + 'static {
    type Task: TaskHandle;
    /// `METOR_CI_WORKDIR` as tasks see it.
    fn workdir(&self) -> &str;
    /// The API URL tasks should use.
    fn task_api_url(&self, runner_api_url: &Url) -> Url {
        runner_api_url.clone()
    }
    /// Starts one task. Output goes to `spec.output`, which is bounded: a full channel blocks the
    /// task's output (backpressure).
    fn spawn(&self, spec: TaskSpec) -> impl Future<Output = Result<Self::Task, ExecError>> + Send;
    /// Tears the environment down; `keep` retains the workspace.
    fn cleanup(self, keep: bool) -> impl Future<Output = Result<(), ExecError>> + Send;
}

/// A running task.
pub trait TaskHandle: Send + 'static {
    /// Cancel-safe. Resolves once the root process exited, its process group was killed
    /// and output closed.
    fn wait(&mut self) -> impl Future<Output = Result<ExitOutcome, ExecError>> + Send;
    /// Signals everything the task started.
    fn signal(&self, sig: StopSignal) -> impl Future<Output = Result<(), ExecError>> + Send;
}

/// What an executor knows about a job when preparing its environment.
#[derive(Clone, Debug)]
pub struct JobContext {
    pub job_id: JobId,
    pub name: String,
    pub task_keys: Vec<TaskKey>,
}

/// One task to run.
#[derive(Debug)]
pub struct TaskSpec {
    pub key: TaskKey,
    /// `cmds.join("\n")`, run with `bash -eo pipefail`.
    pub script: String,
    /// The complete environment; the executor adds nothing.
    pub env: BTreeMap<String, String>,
    /// Where stdout and stderr go. Bounded: a full channel blocks the task.
    pub output: mpsc::Sender<OutputChunk>,
}

/// Which pipe a chunk of task output came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

impl From<OutputStream> for LogStream {
    fn from(s: OutputStream) -> Self {
        match s {
            OutputStream::Stdout => LogStream::Stdout,
            OutputStream::Stderr => LogStream::Stderr,
        }
    }
}

/// Raw bytes a task wrote to one of its pipes.
#[derive(Clone, Debug)]
pub struct OutputChunk {
    pub stream: OutputStream,
    pub bytes: Bytes,
}

/// How a task's root process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitOutcome {
    Exited(i32),
    Signaled(i32),
}

/// A stop request for a task: `Terminate` asks (SIGTERM for local tasks), `Kill` does not
/// (SIGKILL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    Terminate,
    Kill,
}

/// Summary of leftover processes and directories cleaned up by [`Executor::recover`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub killed_groups: usize,
    pub removed_dirs: usize,
}
