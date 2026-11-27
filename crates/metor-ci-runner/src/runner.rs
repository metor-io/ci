//! The runner: startup (§3.1), the four long-lived tasks (§2) and two-stage shutdown (§7.5).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use metor_ci_client::Client;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::acquire::Acquirer;
use crate::api::ControlPlane;
use crate::config::{ExecutorKind, RunnerConfig, StartArgs};
use crate::error::RunnerError;
use crate::executor::Executor;
use crate::executor::local::LocalExecutor;
use crate::job::JobCtx;
use crate::metadata::{detect_common, merge};
use crate::own_jobs::Router;
use crate::registration::{RunnerHandle, duplicate_guard, register, wait_for_api};
use crate::{heartbeat, own_jobs, recovery, supervisor};

/// Two-stage shutdown (D40): [`Self::drain`] stops claiming and lets jobs finish;
/// [`Self::abort`] kills tasks and abandons their jobs.
#[derive(Clone, Debug, Default)]
pub struct Shutdown {
    drain: CancellationToken,
    abort: CancellationToken,
}

impl Shutdown {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops claiming; running jobs continue.
    pub fn drain(&self) {
        self.drain.cancel();
    }

    /// Drains and aborts running jobs (`failed{runner_lost}`).
    pub fn abort(&self) {
        self.drain.cancel();
        self.abort.cancel();
    }

    pub fn is_draining(&self) -> bool {
        self.drain.is_cancelled()
    }
}

/// How [`Runner::run`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Every job finished.
    Drained,
    /// Jobs were abandoned (exit 130).
    Aborted,
}

/// The control loop over executor `E`, talking to the API through `C`.
pub struct Runner<E: Executor, C: ControlPlane = Client> {
    cp: C,
    executor: Arc<E>,
    cfg: Arc<RunnerConfig>,
    token: Arc<str>,
    takeover: bool,
}

impl<E: Executor, C: ControlPlane> Runner<E, C> {
    /// `cfg` must be [finalized](RunnerConfig::finalize); `token` is the runner token, from which
    /// job tokens are derived.
    pub fn new(
        cp: C,
        executor: E,
        cfg: RunnerConfig,
        token: impl Into<Arc<str>>,
        takeover: bool,
    ) -> Self {
        Self {
            cp,
            executor: Arc::new(executor),
            cfg: Arc::new(cfg),
            token: token.into(),
            takeover,
        }
    }

    /// Registers, recovers, then claims and runs jobs until `shutdown` (or a fatal error).
    pub async fn run(self, shutdown: Shutdown) -> Result<Stopped, RunnerError> {
        let cfg = &self.cfg;
        let name = cfg.name().to_string();
        let info = tokio::select! {
            info = wait_for_api(&self.cp) => info?,
            _ = shutdown.drain.cancelled() => return Ok(Stopped::Drained),
        };
        if cfg.heartbeat_secs > info.runner_stale_after_secs / 3 {
            tracing::warn!(
                heartbeat_secs = cfg.heartbeat_secs,
                stale_after = info.runner_stale_after_secs,
                "heartbeat_secs is more than a third of the server's runner_stale_after_secs"
            );
        }
        let report = self
            .executor
            .recover()
            .await
            .map_err(|e| RunnerError::Recovery(e.to_string()))?;
        tracing::debug!(?report, "executor recovered");
        let meta = merge(
            [
                &detect_common(self.executor.kind()),
                &self.executor.detect_metadata(),
                &cfg.metadata,
            ],
            &cfg.metadata_omit,
        );
        duplicate_guard(&self.cp, &name, cfg.heartbeat(), info.now, self.takeover).await?;
        let me = register(&self.cp, &name, meta).await?;
        let handle = Arc::new(RunnerHandle {
            id: me.id,
            name: name.clone(),
            metadata: me.spec.metadata.clone(),
        });
        let as_of = recovery::abandon_orphans(&self.cp, me.id).await?;

        let stop = CancellationToken::new();
        let fatal = CancellationToken::new();
        let beat = tokio::spawn({
            let (cp, stop, fatal, abort) = (
                self.cp.clone(),
                stop.clone(),
                fatal.clone(),
                shutdown.clone(),
            );
            let period = cfg.heartbeat();
            async move {
                let res = heartbeat::run(cp, me, period, stop).await;
                if let Err(e) = &res {
                    tracing::error!(error = %e, "fatal heartbeat error; aborting");
                    fatal.cancel();
                    abort.abort();
                }
                res
            }
        });
        let router = Router::default();
        let watcher = tokio::spawn(own_jobs::run(
            self.cp.clone(),
            handle.id,
            as_of,
            router.clone(),
            stop.clone(),
        ));
        let (tx, rx) = mpsc::channel(16);
        let acquirer = Acquirer {
            cp: self.cp.clone(),
            handle: handle.clone(),
            slots: Arc::new(Semaphore::new(cfg.max_concurrent_jobs)),
            jitter: Duration::from_millis(cfg.claim_jitter_ms),
            router: router.clone(),
            out: tx,
            stop: shutdown.drain.clone(),
        };
        let acquirer = tokio::spawn(acquirer.run());
        if cfg.shutdown_timeout_secs > 0 {
            let (s, timeout) = (
                shutdown.clone(),
                Duration::from_secs(cfg.shutdown_timeout_secs),
            );
            tokio::spawn(async move {
                s.drain.cancelled().await;
                tokio::time::sleep(timeout).await;
                if !s.abort.is_cancelled() {
                    tracing::warn!("shutdown timeout reached; aborting");
                    s.abort();
                }
            });
        }
        let task_api_url = cfg
            .task_api_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .unwrap_or(&cfg.api_url);
        let ctx = JobCtx {
            cp: self.cp.clone(),
            executor: self.executor.clone(),
            me: handle.id,
            runner_name: name.into(),
            runner_token: self.token.clone(),
            task_api_url: Url::parse(task_api_url)
                .map_err(|e| RunnerError::Config(format!("api url: {e}")))?,
            cfg: self.cfg.clone(),
            abort: shutdown.abort.clone(),
        };
        tracing::info!(id = %handle.id, "runner started");
        supervisor::run(ctx, rx, router, shutdown.drain.clone()).await;
        let _ = acquirer.await;
        stop.cancel();
        let _ = watcher.await;
        if let Ok(Err(e)) = beat.await {
            return Err(e);
        }
        if fatal.is_cancelled() {
            return Err(RunnerError::ObjectDeleted);
        }
        Ok(if shutdown.abort.is_cancelled() {
            Stopped::Aborted
        } else {
            Stopped::Drained
        })
    }
}

/// `metor-ci runner start`: runs until SIGINT/SIGTERM (drain), a second signal (abort, exit 130)
/// or a fatal error.
pub async fn start(args: StartArgs, cfg: RunnerConfig) -> miette::Result<()> {
    let cfg = cfg.finalize(&args)?;
    let token = runner_token(cfg.token_path.as_deref())?;
    let client = Client::new(&cfg.api_url, token.clone()).map_err(RunnerError::from)?;
    let work_dir = cfg.work_dir();
    std::fs::create_dir_all(&work_dir).map_err(|e| {
        RunnerError::Exec(crate::error::ExecError::WorkDir(format!(
            "{}: {e}",
            work_dir.display()
        )))
    })?;
    let shutdown = Shutdown::new();
    tokio::spawn(signals(shutdown.clone()));
    let stopped = match cfg.executor {
        ExecutorKind::Local => {
            let executor = LocalExecutor::from_config(&cfg);
            Runner::new(client, executor, cfg, token, args.takeover)
                .run(shutdown)
                .await?
        }
    };
    if stopped == Stopped::Aborted {
        std::process::exit(130);
    }
    Ok(())
}

/// `METOR_CI_TOKEN`, else the contents of `token_path`.
fn runner_token(path: Option<&Path>) -> Result<String, RunnerError> {
    if let Ok(t) = std::env::var(metor_ci_client::ENV_TOKEN)
        && !t.trim().is_empty()
    {
        return Ok(t.trim().to_string());
    }
    let path =
        path.ok_or_else(|| RunnerError::Config("set token_path or METOR_CI_TOKEN".into()))?;
    let t = std::fs::read_to_string(path)
        .map_err(|e| RunnerError::Config(format!("{}: {e}", path.display())))?;
    Ok(t.trim().to_string())
}

async fn signals(shutdown: Shutdown) {
    for n in 0.. {
        if !next_signal().await {
            return;
        }
        if n == 0 {
            tracing::warn!("shutting down: draining (send again to abort)");
            shutdown.drain();
        } else {
            tracing::warn!("aborting running jobs");
            shutdown.abort();
            return;
        }
    }
}

async fn next_signal() -> bool {
    let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    else {
        return false;
    };
    tokio::select! {
        r = tokio::signal::ctrl_c() => r.is_ok(),
        r = term.recv() => r.is_some(),
    }
}
