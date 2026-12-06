//! The job actor: the sole writer of one claimed job.
//!
//! One actor runs per claimed job. It moves the job to `running`, prepares the executor's
//! environment, starts tasks as their dependencies finish ([`schedule`]), reports every state
//! change through one serialized write path ([`sync`]), and reacts to cancellation, timeouts,
//! a reaped job and the runner's own abort.

pub(crate) mod schedule;
pub(crate) mod sync;

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use metor_ci_client::Error as ClientError;
use metor_ci_types::{
    Code, Coded, Job, JobId, JobState, JobStateKind, Metadata, Object, RunnerId, TaskKey, TaskState,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use self::schedule::{KillReason, map_result, ready, runner_error};
use self::sync::{Applied, JobSync, Op};
use crate::api::ControlPlane;
use crate::config::RunnerConfig;
use crate::env::{Injected, job_token, task_env};
use crate::error::ExecError;
use crate::executor::{
    Executor, ExitOutcome, JobContext, JobEnv, StopSignal, TaskHandle, TaskSpec,
};
use crate::logs::{LogConfig, TaskLog};

/// Bound on log flushing and on the abandon PUT once aborting.
const ABORT_FLUSH: Duration = Duration::from_secs(5);

/// Rejected PUTs in a row after which the actor stops retrying and fails the tasks they were
/// about. One rejection is a race with another writer; this many means the server will not take
/// what the runner keeps sending.
const MAX_REJECTIONS: u32 = 3;

/// Everything a job actor needs from its runner.
pub(crate) struct JobCtx<E, C> {
    pub cp: C,
    pub executor: Arc<E>,
    pub me: RunnerId,
    pub runner_name: Arc<str>,
    /// Job tokens are derived from it.
    pub runner_token: Arc<str>,
    /// The API URL tasks get, before the executor rewrites it.
    pub task_api_url: Url,
    pub cfg: Arc<RunnerConfig>,
    /// The runner's abort signal.
    pub abort: CancellationToken,
}

impl<E, C: Clone> Clone for JobCtx<E, C> {
    fn clone(&self) -> Self {
        Self {
            cp: self.cp.clone(),
            executor: self.executor.clone(),
            me: self.me,
            runner_name: self.runner_name.clone(),
            runner_token: self.runner_token.clone(),
            task_api_url: self.task_api_url.clone(),
            cfg: self.cfg.clone(),
            abort: self.abort.clone(),
        }
    }
}

impl<E, C> JobCtx<E, C> {
    fn log_config(&self) -> LogConfig {
        LogConfig {
            chunk_max_bytes: self.cfg.log_chunk_max_bytes,
            flush_after: Duration::from_millis(self.cfg.log_flush_ms),
            buffer_max_bytes: self.cfg.log_buffer_max_bytes,
        }
    }
}

/// Runs one claimed job to its end. `events` carries the newest object from the own-jobs watch.
pub(crate) async fn run_job<E: Executor, C: ControlPlane>(
    ctx: JobCtx<E, C>,
    job: Object<Job>,
    events: watch::Receiver<Object<Job>>,
) {
    let id = job.id;
    let state = JobActor::new(ctx, job, events).run().await;
    tracing::info!(job = %id, state = %state.kind(), "job finished");
}

/// What the actor tracks for a task it started.
struct RunningTask {
    signals: mpsc::UnboundedSender<StopSignal>,
    log: TaskLog,
    /// Set by the first stop request; decides the terminal state.
    killed_for: Option<KillReason>,
    started: Instant,
    /// When `timeout_secs` runs out.
    timeout: Option<Instant>,
    /// When the grace period after SIGTERM ends and SIGKILL follows.
    grace: Option<Instant>,
    hard_killed: bool,
}

impl RunningTask {
    fn send(&self, sig: StopSignal) {
        // Fails only once the driver is gone, when the task has exited anyway.
        let _ = self.signals.send(sig);
    }

    /// Sends SIGTERM for `reason` and arms the grace deadline, unless already stopping.
    fn terminate(&mut self, reason: KillReason, grace: Duration, note: &str) {
        if self.killed_for.is_some() {
            return;
        }
        self.killed_for = Some(reason);
        self.log.system(note);
        self.send(StopSignal::Terminate);
        self.grace = Some(Instant::now() + grace);
    }

    fn kill(&mut self) {
        if !self.hard_killed {
            self.hard_killed = true;
            self.send(StopSignal::Kill);
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [self.timeout, self.grace].into_iter().flatten().min()
    }
}

type Exit = (TaskKey, Result<ExitOutcome, ExecError>);

/// What woke the actor.
enum Wake {
    /// The runner is aborting.
    Abort,
    /// Aborting took too long.
    AbortTimeout,
    /// A PUT batch finished.
    Put(Result<Applied, ClientError>),
    /// A newer object arrived from the own-jobs watch.
    Event(Object<Job>),
    EventsClosed,
    /// A task's process exited.
    Exit(TaskKey, Result<ExitOutcome, ExecError>),
    /// A finished task's log is flushed; its terminal state can go out.
    Flushed(TaskKey, TaskState),
    /// A timeout or grace deadline passed.
    Deadline,
}

struct JobActor<E: Executor, C> {
    ctx: JobCtx<E, C>,
    sync: JobSync<C>,
    events: watch::Receiver<Object<Job>>,
    events_open: bool,
    env: Option<E::Env>,
    token: Option<String>,
    /// `prepare` ran, or failed; it is never retried.
    setup_done: bool,
    /// Tasks this actor started or queued to start; never scheduled again.
    busy: HashSet<TaskKey>,
    /// Tasks in queued or in-flight `Start` ops.
    starting: usize,
    /// PUTs the server rejected since the last one it accepted.
    rejections: u32,
    running: HashMap<TaskKey, RunningTask>,
    /// One driver per running task; it owns the executor's handle.
    drivers: JoinSet<Exit>,
    /// Maps a driver that panicked back to its task.
    driver_keys: HashMap<tokio::task::Id, TaskKey>,
    /// Finished tasks whose logs are still flushing before the terminal PUT is sent.
    flushing: FuturesUnordered<BoxFuture<'static, (TaskKey, TaskState)>>,
    cancelling: bool,
    /// Set when aborting: give up on the job at this instant.
    aborting: Option<Instant>,
    abandon_queued: bool,
}

impl<E: Executor, C: ControlPlane> JobActor<E, C> {
    fn new(ctx: JobCtx<E, C>, job: Object<Job>, events: watch::Receiver<Object<Job>>) -> Self {
        Self {
            sync: JobSync::new(ctx.cp.clone(), ctx.me, job),
            ctx,
            events,
            events_open: true,
            env: None,
            token: None,
            setup_done: false,
            busy: HashSet::new(),
            starting: 0,
            rejections: 0,
            running: HashMap::new(),
            drivers: JoinSet::new(),
            driver_keys: HashMap::new(),
            flushing: FuturesUnordered::new(),
            cancelling: false,
            aborting: None,
            abandon_queued: false,
        }
    }

    fn job(&self) -> &Object<Job> {
        self.sync.job()
    }

    fn id(&self) -> JobId {
        self.job().id
    }

    /// The server still shows the job as ours and not terminal.
    fn owned(&self) -> bool {
        let s = &self.job().spec.state;
        !s.is_terminal() && s.owner() == Some(self.ctx.me)
    }

    /// No task is running or flushing its log.
    fn quiet(&self) -> bool {
        self.running.is_empty() && self.flushing.is_empty()
    }

    fn kill_all(&mut self) {
        for t in self.running.values_mut() {
            t.kill();
        }
    }

    /// Force-stops every running task, log pipeline, and driver so shutdown cannot deadlock on a
    /// wedged child process or full log buffer.
    fn abort_tasks(&mut self) {
        self.kill_all();
        self.running.clear();
        self.flushing.clear();
        self.drivers.abort_all();
    }

    /// Returns the job's final state as the server shows it.
    async fn run(mut self) -> JobState {
        self.sync.push(Op::Run);
        loop {
            if !self.owned() {
                // Reaped, cancelled by an admin or abandoned: the server has the last word.
                self.kill_all();
                if self.quiet() {
                    break;
                }
            } else if self.aborting.is_some() {
                if self.quiet() && self.sync.idle() && !self.abandon_queued {
                    self.abandon_queued = true;
                    self.sync.push(Op::Abandon);
                }
            } else {
                let kind = self.job().spec.state.kind();
                if kind == JobStateKind::Cancelling && !self.cancelling {
                    self.begin_cancel();
                }
                if kind == JobStateKind::Running && !self.cancelling && !self.setup_done {
                    self.setup().await;
                }
                if self.env.is_some() && !self.cancelling {
                    self.schedule();
                }
            }
            match self.wait().await {
                Wake::Abort => self.begin_abort(),
                Wake::AbortTimeout => {
                    tracing::warn!(job = %self.id(), "abort timed out; leaving the job to the reaper");
                    self.abort_tasks();
                    break;
                }
                Wake::Put(Ok(applied)) => {
                    if self.on_put(applied).await.is_break() {
                        self.abort_tasks();
                        break;
                    }
                }
                Wake::Put(Err(e)) => {
                    tracing::error!(job = %self.id(), error = %e, "job update failed; giving up on the job");
                    self.abort_tasks();
                    break;
                }
                Wake::Event(obj) => {
                    self.sync.observe(obj);
                }
                Wake::EventsClosed => self.events_open = false,
                Wake::Exit(key, res) => self.on_exit(key, res),
                Wake::Flushed(key, state) => {
                    if self.aborting.is_none() {
                        self.sync.push(Op::Finish(key, state));
                    }
                }
                Wake::Deadline => self.on_deadline(),
            }
        }
        while self.drivers.join_next().await.is_some() {}
        let state = self.job().spec.state.clone();
        if let Some(env) = self.env.take() {
            // The workspace is kept unless the job succeeded, or its tasks did and it
            // waits for its children.
            let keep = !matches!(
                state,
                JobState::Succeeded { .. } | JobState::Waiting { failure: None, .. }
            );
            if let Err(e) = env.cleanup(keep).await {
                tracing::warn!(job = %self.id(), error = %e, "job cleanup failed");
            }
        }
        state
    }

    async fn wait(&mut self) -> Wake {
        loop {
            let deadline = self
                .running
                .values()
                .filter_map(RunningTask::next_deadline)
                .min();
            let abort_at = self.aborting;
            let put_pending = !self.sync.idle();
            return tokio::select! {
                _ = self.ctx.abort.cancelled(), if abort_at.is_none() => Wake::Abort,
                _ = crate::sleep_until(abort_at), if abort_at.is_some() => {
                    Wake::AbortTimeout
                }
                res = self.sync.next(), if put_pending => Wake::Put(res),
                changed = self.events.changed(), if self.events_open => match changed {
                    Ok(()) => Wake::Event(self.events.borrow_and_update().clone()),
                    Err(_) => Wake::EventsClosed,
                },
                Some(res) = self.drivers.join_next_with_id(), if !self.drivers.is_empty() => match res {
                    Ok((_, (key, exit))) => Wake::Exit(key, exit),
                    Err(e) => match self.driver_keys.remove(&e.id()) {
                        Some(key) => Wake::Exit(key, Err(ExecError::Wait(e.to_string()))),
                        None => continue,
                    },
                },
                Some((key, state)) = self.flushing.next(), if !self.flushing.is_empty() => {
                    Wake::Flushed(key, state)
                }
                _ = crate::sleep_until(deadline), if deadline.is_some() => {
                    Wake::Deadline
                }
            };
        }
    }

    /// Mints the job token and prepares the environment; fails the root tasks if either fails.
    async fn setup(&mut self) {
        self.setup_done = true;
        let token = match job_token(&self.ctx.runner_token, self.id()) {
            Ok(t) => t,
            Err(e) => {
                return self
                    .fail_setup(Code::JobTokenMintFailed, e.to_string())
                    .await;
            }
        };
        let job = self.job();
        let ctx = JobContext {
            job_id: job.id,
            name: job.name.clone(),
            task_keys: job.spec.tasks.iter().map(|t| t.id.clone()).collect(),
        };
        let prepared = tokio::select! {
            res = self.ctx.executor.prepare(&ctx) => res,
            _ = self.ctx.abort.cancelled() => return,
        };
        match prepared {
            Ok(env) => {
                self.env = Some(env);
                self.token = Some(token);
            }
            Err(e) => {
                self.fail_setup(Code::ExecutorPrepareFailed, e.to_string())
                    .await
            }
        }
    }

    /// Fails every pending root task with `runner_error`, plus any downstream pending task whose
    /// dependencies are all `allow_failure` (and would otherwise still become ready instead of
    /// being skipped by the server).
    async fn fail_setup(&mut self, code: Code, message: String) {
        tracing::error!(job = %self.id(), code = code.as_str(), %message, "job setup failed");
        let spec = &self.job().spec;
        let allow_fail: HashSet<&TaskKey> = spec
            .tasks
            .iter()
            .filter(|t| t.allow_failure)
            .map(|t| &t.id)
            .collect();
        let keys: Vec<TaskKey> = spec
            .tasks
            .iter()
            .filter(|t| {
                t.state == TaskState::Pending && t.depends_on.iter().all(|d| allow_fail.contains(d))
            })
            .map(|t| t.id.clone())
            .collect();
        self.fail_tasks(keys, code, message).await;
    }

    /// Fails `keys` with `runner_error{code, message}`, with the message in each log.
    async fn fail_tasks(&mut self, keys: Vec<TaskKey>, code: Code, message: String) {
        let note = format!("[metor-ci] {}: {message}\n", code.as_str());
        let flushes = keys.iter().map(|k| {
            let (log, _tx) = TaskLog::start(
                self.ctx.cp.clone(),
                self.id(),
                k.clone(),
                self.ctx.log_config(),
            );
            log.system(&note);
            log.flush()
        });
        futures_util::future::join_all(flushes).await;
        self.sync.push(Op::Fail(keys, runner_error(code, message)));
    }

    /// Queues one `Start` for every ready task, within `max_concurrent_tasks`.
    fn schedule(&mut self) {
        let mut keys = ready(&self.job().spec, &self.busy);
        let max = self.ctx.cfg.max_concurrent_tasks;
        if max > 0 {
            keys.truncate(
                max.saturating_sub(self.running.len() + self.flushing.len() + self.starting),
            );
        }
        if keys.is_empty() {
            return;
        }
        self.busy.extend(keys.iter().cloned());
        self.starting += keys.len();
        self.sync.push(Op::Start(keys));
    }

    /// Spawns exactly the tasks the PUT moved to `running`. A key the server did not move,
    /// because it skipped the task meanwhile or rejected the PUT, becomes schedulable again.
    ///
    /// After [`MAX_REJECTIONS`] rejected PUTs in a row the actor stops retrying and fails the
    /// tasks those PUTs were about with `runner_error`. Breaks if the server rejects that
    /// too: nothing the actor writes will be accepted.
    async fn on_put(&mut self, applied: Applied) -> ControlFlow<()> {
        let Applied { ops, rejection, .. } = applied;
        let rejected = rejection.is_some();
        let mut affected = Vec::new();
        let mut requeue = Vec::new();
        let mut fail_rejected = false;
        for (op, changed) in ops {
            match op {
                Op::Start(keys) => {
                    self.starting = self.starting.saturating_sub(keys.len());
                    let moved = changed.unwrap_or_default();
                    for k in keys.iter().filter(|k| !moved.contains(k)) {
                        self.busy.remove(k);
                    }
                    if rejected {
                        affected.extend(keys);
                    }
                    for k in moved {
                        self.spawn(k).await;
                    }
                }
                Op::Finish(key, state) if rejected => {
                    affected.push(key.clone());
                    requeue.push(Op::Finish(key, state));
                }
                Op::Fail(keys, reason) if rejected => {
                    fail_rejected = true;
                    requeue.push(Op::Fail(keys, reason));
                }
                op @ (Op::Run | Op::CancelPending | Op::Abandon) if rejected => {
                    requeue.push(op);
                }
                _ => {}
            }
        }
        let Some(rejection) = rejection else {
            self.rejections = 0;
            return ControlFlow::Continue(());
        };
        self.rejections += 1;
        if self.rejections < MAX_REJECTIONS {
            for op in requeue {
                self.sync.push(op);
            }
            return ControlFlow::Continue(());
        }
        if fail_rejected {
            tracing::error!(job = %self.id(), error = %rejection, "server rejected failing the tasks; giving up on the job");
            return ControlFlow::Break(());
        }
        let job = &self.job().spec;
        let mut seen = HashSet::new();
        affected.retain(|k| {
            seen.insert(k.clone()) && job.task(k.as_str()).is_some_and(|t| !t.state.is_terminal())
        });
        if !affected.is_empty() {
            self.busy.extend(affected.iter().cloned());
            let message = format!(
                "the server rejected {} state changes in a row; last: {rejection}",
                self.rejections
            );
            self.fail_tasks(affected, Code::UnexpectedTransitionRejected, message)
                .await;
        }
        ControlFlow::Continue(())
    }

    /// Starts a task the server just moved to `running`.
    async fn spawn(&mut self, key: TaskKey) {
        if self.cancelling {
            let cancelled = TaskState::Cancelled {
                started_at: None,
                finished_at: Default::default(),
            };
            self.sync.push(Op::Finish(key, cancelled));
            return;
        }
        if self.aborting.is_some() {
            // While aborting (without cancel), the job stays `running` until `Op::Abandon`, so
            // emitting `Running -> Cancelled` would be rejected; leave the task unspawned so the
            // job-level abandon finalizes it.
            return;
        }
        let (Some(env), Some(token), Some(task)) = (
            &self.env,
            &self.token,
            self.sync.job().spec.task(key.as_str()),
        ) else {
            return;
        };
        let (log, output) = TaskLog::start(
            self.ctx.cp.clone(),
            self.sync.job().id,
            key.clone(),
            self.ctx.log_config(),
        );
        let script = task.cmds.join("\n");
        // The run's metadata, then the job's and the task's, later winning (D157). The run's
        // is read now, so a task sees what earlier ones merged; failing that, it goes without.
        let mut metadata = Metadata::default();
        if let Some(run) = self.sync.job().spec.spec_run {
            match self.ctx.cp.spec_run(run).await {
                Ok(r) => metadata.merge(&r.metadata),
                Err(e) => tracing::warn!(error = %e, "reading the run's metadata failed"),
            }
        }
        metadata.merge(&self.sync.job().spec.metadata);
        metadata.merge(&task.metadata);
        let project = match self.sync.job().project {
            Some(id) => match self.ctx.cp.project(id).await {
                Ok(p) => Some(p.name),
                Err(e) => {
                    tracing::warn!(error = %e, "reading the job's project failed");
                    None
                }
            },
            None => None,
        };
        log.system(&format!(
            "[metor-ci] starting task {key}\n{}\n",
            shell_echo(&script)
        ));
        let injected = Injected {
            api_url: env.task_api_url(&self.ctx.task_api_url).to_string(),
            job_id: self.sync.job().id.0,
            task_key: key.to_string(),
            runner_name: self.ctx.runner_name.to_string(),
            workdir: env.workdir().to_string(),
            job_token: token.clone(),
            trigger: self.sync.job().spec.trigger,
            metadata,
            project,
            ca_cert: self
                .ctx
                .cfg
                .ca_cert
                .as_ref()
                .map(|p| p.display().to_string()),
        };
        let vars = task_env(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
            &self.ctx.cfg.env_strip,
            &self.ctx.cfg.env,
            &task.env_vars,
            &injected,
        );
        let timeout = task
            .timeout_secs
            .map(|s| Instant::now() + Duration::from_secs(s));
        let spec = TaskSpec {
            key: key.clone(),
            script,
            env: vars,
            output,
        };
        match env.spawn(spec).await {
            Ok(handle) => {
                let (tx, rx) = mpsc::unbounded_channel();
                let k = key.clone();
                let id = self
                    .drivers
                    .spawn(async move { (k, drive(handle, rx).await) })
                    .id();
                self.driver_keys.insert(id, key.clone());
                let running = RunningTask {
                    signals: tx,
                    log,
                    killed_for: None,
                    started: Instant::now(),
                    timeout,
                    grace: None,
                    hard_killed: false,
                };
                self.running.insert(key, running);
            }
            Err(e) => {
                let code = Code::TaskSpawnFailed;
                log.system(&format!("[metor-ci] {}: {e}\n", code.as_str()));
                let state = TaskState::Failed {
                    reason: runner_error(code, e.to_string()),
                    started_at: None,
                    finished_at: Default::default(),
                };
                self.finish_after_flush(key, log, state);
            }
        }
    }

    /// Flushes the task's log, then wakes with [`Wake::Flushed`] so the terminal PUT follows the
    /// last accepted chunk. While aborting the flush is bounded.
    fn finish_after_flush(&mut self, key: TaskKey, log: TaskLog, state: TaskState) {
        let bounded = self.aborting.is_some();
        self.flushing.push(
            async move {
                if bounded {
                    let _ = tokio::time::timeout(ABORT_FLUSH, log.flush()).await;
                } else {
                    log.flush().await;
                }
                (key, state)
            }
            .boxed(),
        );
    }

    fn on_exit(&mut self, key: TaskKey, res: Result<ExitOutcome, ExecError>) {
        self.driver_keys.retain(|_, k| *k != key);
        let Some(task) = self.running.remove(&key) else {
            return;
        };
        let elapsed = task.started.elapsed().as_secs_f64();
        let line = match &res {
            Ok(ExitOutcome::Exited(c)) => {
                format!("[metor-ci] exited with code {c} after {elapsed:.1}s\n")
            }
            Ok(ExitOutcome::Signaled(s)) => {
                format!("[metor-ci] killed by signal {s} after {elapsed:.1}s\n")
            }
            Err(e) => format!("[metor-ci] {}: {e}\n", e.code().as_str()),
        };
        task.log.system(&line);
        let state = map_result(task.killed_for, &res);
        self.finish_after_outputs(key, task.log, state);
    }

    /// Uploads the task's declared outputs, then flushes its log and wakes with
    /// [`Wake::Flushed`], so a finished task has its outputs (plan 20 §3). While aborting there
    /// is no upload.
    fn finish_after_outputs(&mut self, key: TaskKey, log: TaskLog, state: TaskState) {
        let outputs = match (&self.env, &self.token, self.job().spec.task(key.as_str())) {
            (Some(env), Some(token), Some(task))
                if self.aborting.is_none()
                    && (!task.artifacts.is_empty() || !task.junit.is_empty()) =>
            {
                Some((
                    token.clone(),
                    task.clone(),
                    PathBuf::from(env.workdir()),
                ))
            }
            _ => None,
        };
        let Some((token, task, workdir)) = outputs else {
            return self.finish_after_flush(key, log, state);
        };
        let (cp, job) = (self.ctx.cp.clone(), self.id());
        self.flushing.push(
            async move {
                crate::outputs::upload(&cp, &token, job, &task, &workdir, &log).await;
                log.flush().await;
                (key, state)
            }
            .boxed(),
        );
    }

    /// SIGKILL tasks whose grace period ended, SIGTERM tasks that timed out.
    fn on_deadline(&mut self) {
        let now = Instant::now();
        let grace = self.ctx.cfg.kill_grace();
        for task in self.running.values_mut() {
            if task.grace.is_some_and(|g| g <= now) {
                task.grace = None;
                task.log
                    .system("[metor-ci] grace period over; sending SIGKILL\n");
                task.kill();
            }
            if let Some(t) = task.timeout.filter(|t| *t <= now) {
                task.timeout = None;
                let secs = (t - task.started).as_secs();
                task.terminate(
                    KillReason::Timeout,
                    grace,
                    &format!("[metor-ci] timed out after {secs}s; sending SIGTERM\n"),
                );
            }
        }
    }

    /// No new starts, cancel pending tasks, SIGTERM the running ones.
    fn begin_cancel(&mut self) {
        self.cancelling = true;
        self.sync.push(Op::CancelPending);
        let grace = self.ctx.cfg.kill_grace();
        for task in self.running.values_mut() {
            task.terminate(
                KillReason::Cancel,
                grace,
                "[metor-ci] job cancelled; sending SIGTERM\n",
            );
        }
    }

    /// Stop everything, then abandon the job.
    fn begin_abort(&mut self) {
        let grace = self.ctx.cfg.kill_grace();
        self.aborting = Some(Instant::now() + grace + ABORT_FLUSH * 2);
        self.sync.clear_queue();
        for task in self.running.values_mut() {
            task.terminate(
                KillReason::Cancel,
                grace,
                "[metor-ci] runner shutting down; sending SIGTERM\n",
            );
        }
    }
}

/// Waits for the task, delivering the stop signals sent on `signals` meanwhile.
async fn drive<T: TaskHandle>(
    mut handle: T,
    mut signals: mpsc::UnboundedReceiver<StopSignal>,
) -> Result<ExitOutcome, ExecError> {
    let mut open = true;
    loop {
        tokio::select! {
            res = handle.wait() => return res,
            sig = signals.recv(), if open => match sig {
                Some(sig) => {
                    if let Err(e) = handle.signal(sig).await {
                        tracing::warn!(error = %e, ?sig, "signalling task failed");
                    }
                }
                None => open = false,
            },
        }
    }
}

/// The script as a shell session would echo it: `$ ` before every line.
fn shell_echo(script: &str) -> String {
    script
        .lines()
        .map(|l| format!("$ {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
