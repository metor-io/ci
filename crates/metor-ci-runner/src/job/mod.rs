//! The JobActor (plan 05 §5.1): the sole writer of one claimed job.

pub(crate) mod schedule;
pub(crate) mod sync;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use metor_ci_client::Error as ClientError;
use metor_ci_types::{Code, Coded, Job, JobId, JobState, Object, RunnerId, TaskKey, TaskState};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use self::schedule::{KillReason, map_result, pending_roots, ready, runner_error};
use self::sync::{Applied, JobSync, Op};
use crate::api::ControlPlane;
use crate::config::RunnerConfig;
use crate::env::{Injected, task_env};
use crate::error::ExecError;
use crate::executor::{
    Executor, ExitOutcome, JobContext, JobEnv, StopSignal, TaskHandle, TaskSpec,
};
use crate::logs::{LogConfig, TaskLog};

/// Bound on log flushing and the abandon PUT once aborting (§7.5).
const ABORT_FLUSH: Duration = Duration::from_secs(5);

/// Everything a job actor needs from its runner.
pub(crate) struct JobCtx<E, C> {
    pub cp: C,
    pub executor: Arc<E>,
    pub me: RunnerId,
    pub runner_name: Arc<str>,
    pub runner_token: Arc<str>,
    /// The API URL tasks get before the executor rewrites it.
    pub task_api_url: Url,
    pub cfg: Arc<RunnerConfig>,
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

struct Local {
    signals: mpsc::UnboundedSender<StopSignal>,
    log: TaskLog,
    killed_for: Option<KillReason>,
    started: Instant,
    timeout: Option<Instant>,
    grace: Option<Instant>,
    hard_killed: bool,
}

impl Local {
    fn send(&self, sig: StopSignal) {
        let _ = self.signals.send(sig);
    }

    /// Sends SIGTERM for `reason` unless already stopping, then arms the grace deadline.
    fn stop(&mut self, reason: KillReason, grace: Duration, note: &str) {
        if self.killed_for.is_some() {
            return;
        }
        self.killed_for = Some(reason);
        self.log.system(note);
        self.send(StopSignal::Terminate);
        self.grace = Some(Instant::now() + grace);
    }

    fn kill_now(&mut self) {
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

enum Wake {
    Abort,
    AbortTimeout,
    Put(Result<Applied, ClientError>),
    Event(Option<Object<Job>>),
    Exit(Option<Exit>),
    Finished(TaskKey, TaskState),
    Deadline,
}

/// Runs one claimed job to the end. `events` carries the newest object from the own-jobs watch.
pub(crate) async fn run_job<E: Executor, C: ControlPlane>(
    ctx: JobCtx<E, C>,
    job: Object<Job>,
    events: watch::Receiver<Object<Job>>,
) {
    let id = job.id;
    let actor = JobActor {
        sync: JobSync::new(ctx.cp.clone(), ctx.me, job),
        ctx,
        events,
        events_open: true,
        env: None,
        token: None,
        setup_done: false,
        busy: HashSet::new(),
        starting: 0,
        local: HashMap::new(),
        drivers: JoinSet::new(),
        driver_keys: HashMap::new(),
        finishing: FuturesUnordered::new(),
        cancelling: false,
        aborting: None,
        abandon_queued: false,
    };
    let state = actor.run().await;
    tracing::info!(job = %id, state = %state.kind(), "job finished");
}

struct JobActor<E: Executor, C> {
    ctx: JobCtx<E, C>,
    sync: JobSync<C>,
    events: watch::Receiver<Object<Job>>,
    events_open: bool,
    env: Option<E::Env>,
    token: Option<String>,
    /// Prepare ran (or failed); never retried.
    setup_done: bool,
    /// Tasks this actor started or queued to start; never scheduled again.
    busy: HashSet<TaskKey>,
    /// Tasks in queued or in-flight `Start` ops.
    starting: usize,
    local: HashMap<TaskKey, Local>,
    drivers: JoinSet<Exit>,
    driver_keys: HashMap<tokio::task::Id, TaskKey>,
    finishing: FuturesUnordered<BoxFuture<'static, (TaskKey, TaskState)>>,
    cancelling: bool,
    /// Set when aborting: give up after this instant.
    aborting: Option<Instant>,
    abandon_queued: bool,
}

impl<E: Executor, C: ControlPlane> JobActor<E, C> {
    fn job(&self) -> &Object<Job> {
        self.sync.job()
    }

    fn id(&self) -> JobId {
        self.job().id
    }

    fn owned(&self) -> bool {
        let s = &self.job().spec.state;
        !s.is_terminal() && s.owner() == Some(self.ctx.me)
    }

    async fn run(mut self) -> JobState {
        self.sync.push(Op::Run);
        loop {
            if !self.owned() {
                for l in self.local.values_mut() {
                    l.kill_now();
                }
                if self.local.is_empty() && self.finishing.is_empty() {
                    break;
                }
            } else if self.aborting.is_some() {
                if self.local.is_empty()
                    && self.finishing.is_empty()
                    && self.sync.idle()
                    && !self.abandon_queued
                {
                    self.abandon_queued = true;
                    self.sync.push(Op::Abandon);
                }
            } else {
                let state = self.job().spec.state.clone();
                if matches!(state, JobState::Cancelling { .. }) && !self.cancelling {
                    self.begin_cancel();
                }
                if matches!(state, JobState::Running { .. }) && !self.cancelling && !self.setup_done
                {
                    self.setup().await;
                    continue;
                }
                if self.env.is_some() && !self.cancelling {
                    self.schedule();
                }
            }
            let wake = self.wait().await;
            match wake {
                Wake::Abort => self.begin_abort(),
                Wake::AbortTimeout => {
                    tracing::warn!(job = %self.id(), "abort timed out; leaving the job to the reaper");
                    break;
                }
                Wake::Put(Ok(applied)) => self.on_put(applied).await,
                Wake::Put(Err(e)) => {
                    tracing::error!(job = %self.id(), error = %e, "job update failed; giving up on the job");
                    for l in self.local.values_mut() {
                        l.kill_now();
                    }
                    break;
                }
                Wake::Event(Some(obj)) => {
                    self.sync.observe(obj);
                }
                Wake::Event(None) => self.events_open = false,
                Wake::Exit(Some((key, res))) => self.on_exit(key, res),
                Wake::Exit(None) => {}
                Wake::Finished(key, state) => {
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
            let keep = !matches!(state, JobState::Succeeded { .. });
            if let Err(e) = env.cleanup(keep).await {
                tracing::warn!(job = %self.id(), error = %e, "job cleanup failed");
            }
        }
        state
    }

    async fn wait(&mut self) -> Wake {
        let deadline = self.local.values().filter_map(Local::next_deadline).min();
        let abort_at = self.aborting;
        let aborting = abort_at.is_some();
        let busy = !self.sync.idle();
        tokio::select! {
            _ = self.ctx.abort.cancelled(), if !aborting => Wake::Abort,
            _ = sleep_until(abort_at), if aborting => Wake::AbortTimeout,
            res = self.sync.next(), if busy => Wake::Put(res),
            changed = self.events.changed(), if self.events_open => {
                Wake::Event(changed.ok().map(|()| self.events.borrow_and_update().clone()))
            }
            res = self.drivers.join_next_with_id(), if !self.drivers.is_empty() => Wake::Exit(match res {
                Some(Ok((_, exit))) => Some(exit),
                Some(Err(e)) => self.driver_keys.remove(&e.id()).map(|k| (k, Err(ExecError::Wait(e.to_string())))),
                None => None,
            }),
            Some((key, state)) = self.finishing.next(), if !self.finishing.is_empty() => Wake::Finished(key, state),
            _ = sleep_until(deadline), if deadline.is_some() => Wake::Deadline,
        }
    }

    /// Mints the job token and prepares the environment; fails the root tasks if either fails.
    async fn setup(&mut self) {
        self.setup_done = true;
        let token = match crate::env::job_token(&self.ctx.runner_token, self.id()) {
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

    /// §7.3: every pending root task fails with `runner_error`, with the message in its log.
    async fn fail_setup(&mut self, code: Code, message: String) {
        tracing::error!(job = %self.id(), code = code.as_str(), %message, "job setup failed");
        let roots = pending_roots(&self.job().spec);
        let note = format!("[metor-ci] {}: {message}\n", code.as_str());
        let flushes = roots.iter().map(|k| {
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
        self.sync
            .push(Op::FailSetup(roots, runner_error(code, message)));
    }

    fn schedule(&mut self) {
        let mut keys = ready(&self.job().spec, &self.busy);
        let max = self.ctx.cfg.max_concurrent_tasks;
        if max > 0 {
            keys.truncate(
                max.saturating_sub(self.local.len() + self.finishing.len() + self.starting),
            );
        }
        if keys.is_empty() {
            return;
        }
        self.busy.extend(keys.iter().cloned());
        self.starting += keys.len();
        self.sync.push(Op::Start(keys));
    }

    async fn on_put(&mut self, applied: Applied) {
        for (op, changed) in applied.ops {
            let Op::Start(keys) = op else { continue };
            self.starting = self.starting.saturating_sub(keys.len());
            let moved = changed.unwrap_or_default();
            if !applied.rejected {
                for k in keys.iter().filter(|k| !moved.contains(k)) {
                    self.busy.remove(k);
                }
            }
            for k in moved {
                self.spawn(k).await;
            }
        }
    }

    /// Starts a task the server just moved to `running`.
    async fn spawn(&mut self, key: TaskKey) {
        let cancelled = TaskState::Cancelled {
            started_at: None,
            finished_at: Default::default(),
        };
        if self.cancelling || self.aborting.is_some() {
            self.sync.push(Op::Finish(key, cancelled));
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
        log.system(&format!(
            "[metor-ci] starting task {key}\n{}\n",
            prefixed(&script)
        ));
        let injected = Injected {
            api_url: env.task_api_url(&self.ctx.task_api_url).to_string(),
            job_id: self.sync.job().id.0,
            task_key: key.to_string(),
            runner_name: self.ctx.runner_name.to_string(),
            workdir: env.workdir().to_string(),
            job_token: token.clone(),
        };
        let vars = task_env(
            std::env::vars(),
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
                let local = Local {
                    signals: tx,
                    log,
                    killed_for: None,
                    started: Instant::now(),
                    timeout,
                    grace: None,
                    hard_killed: false,
                };
                self.local.insert(key, local);
            }
            Err(e) => {
                let code = Code::TaskSpawnFailed;
                log.system(&format!("[metor-ci] {}: {e}\n", code.as_str()));
                let state = TaskState::Failed {
                    reason: runner_error(code, e.to_string()),
                    started_at: None,
                    finished_at: Default::default(),
                    artifacts: vec![],
                };
                self.finish(key, log, state);
            }
        }
    }

    fn finish(&mut self, key: TaskKey, log: TaskLog, state: TaskState) {
        let bounded = self.aborting.is_some();
        self.finishing.push(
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
        let Some(local) = self.local.remove(&key) else {
            return;
        };
        let elapsed = humanize(local.started.elapsed());
        let line = match &res {
            Ok(ExitOutcome::Exited(c)) => {
                format!("[metor-ci] exited with code {c} after {elapsed}\n")
            }
            Ok(ExitOutcome::Signaled(s)) => {
                format!("[metor-ci] killed by signal {s} after {elapsed}\n")
            }
            Err(e) => format!("[metor-ci] {}: {e}\n", e.code().as_str()),
        };
        local.log.system(&line);
        let state = map_result(local.killed_for, &res);
        self.finish(key, local.log, state);
    }

    fn on_deadline(&mut self) {
        let now = Instant::now();
        let grace = self.ctx.cfg.kill_grace();
        for local in self.local.values_mut() {
            if local.grace.is_some_and(|g| g <= now) {
                local.grace = None;
                local
                    .log
                    .system("[metor-ci] grace period over; sending SIGKILL\n");
                local.kill_now();
            }
            if let Some(t) = local.timeout.filter(|t| *t <= now) {
                local.timeout = None;
                let secs = (t - local.started).as_secs();
                local.stop(
                    KillReason::Timeout,
                    grace,
                    &format!("[metor-ci] timed out after {secs}s; sending SIGTERM\n"),
                );
            }
        }
    }

    /// §6.1: no new starts, cancel pending tasks, SIGTERM the running ones.
    fn begin_cancel(&mut self) {
        self.cancelling = true;
        self.sync.push(Op::CancelPending);
        let grace = self.ctx.cfg.kill_grace();
        for local in self.local.values_mut() {
            local.stop(
                KillReason::Cancel,
                grace,
                "[metor-ci] job cancelled; sending SIGTERM\n",
            );
        }
    }

    /// §7.5: stop everything, then abandon the job.
    fn begin_abort(&mut self) {
        let grace = self.ctx.cfg.kill_grace();
        self.aborting = Some(Instant::now() + grace + ABORT_FLUSH * 2);
        self.sync.clear_queue();
        for local in self.local.values_mut() {
            local.stop(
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

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn prefixed(script: &str) -> String {
    script
        .lines()
        .map(|l| format!("$ {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn humanize(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}

#[cfg(test)]
mod tests;
