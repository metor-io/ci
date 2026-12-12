//! The runner: startup, the long-lived control-loop tasks and two-stage
//! shutdown.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use metor_ci_client::Client;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::acquire::{Acquirer, Claimed};
use crate::api::ControlPlane;
use crate::config::{ExecutorKind, RunnerConfig, StartArgs};
use crate::error::{ExecError, RunnerError};
use crate::executor::Executor;
use crate::executor::local::LocalExecutor;
use crate::job::{JobCtx, run_job};
use crate::metadata;
use crate::own_jobs::Router;
use crate::registration::{duplicate_guard, wait_for_api};
use crate::{heartbeat, own_jobs, recovery};

/// Two-stage shutdown: [`drain`](Self::drain) stops claiming and lets running jobs finish;
/// [`abort`](Self::abort) kills their tasks and abandons them.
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

    /// Drains and aborts running jobs, which end as `failed{runner_lost}`.
    pub fn abort(&self) {
        self.drain.cancel();
        self.abort.cancel();
    }
}

/// How [`Runner::run`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Every job finished.
    Drained,
    /// Jobs were abandoned; the process exits 130.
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
    /// `cfg` must be [finalized](RunnerConfig::finalize). `token` is the runner token, from which
    /// job tokens are derived. `takeover` skips the duplicate-instance guard.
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

    /// Registers, recovers, then claims and runs jobs until `shutdown` or a fatal error.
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
        let meta = metadata::merge(
            [
                &metadata::detect(self.executor.kind()),
                &self.executor.detect_metadata(),
                &cfg.metadata,
            ],
            &cfg.metadata_omit,
        );
        duplicate_guard(&self.cp, &name, cfg.heartbeat(), info.now, self.takeover).await?;
        let me = self.cp.register(&name, meta).await?;
        let (id, metadata) = (me.id, me.spec.metadata.clone());
        tracing::info!(%id, name, "registered");
        let as_of = recovery::abandon_orphans(&self.cp, id).await?;

        let task_api_url = Url::parse(
            cfg.task_api_url
                .as_deref()
                .filter(|u| !u.is_empty())
                .unwrap_or(&cfg.api_url),
        )
        .map_err(|e| RunnerError::Config(format!("api url: {e}")))?;

        // The heartbeat and the own-jobs watch outlive the drain and stop once every job is done.
        let stop = CancellationToken::new();
        let beat = tokio::spawn({
            let (cp, stop, shutdown) = (self.cp.clone(), stop.clone(), shutdown.clone());
            let period = cfg.heartbeat();
            async move {
                let res = heartbeat::run(cp, me, period, stop).await;
                if let Err(e) = &res {
                    tracing::error!(error = %e, "fatal heartbeat error; aborting");
                    shutdown.abort();
                }
                res
            }
        });
        let router = Router::default();
        let watcher = tokio::spawn(own_jobs::run(
            self.cp.clone(),
            id,
            as_of,
            router.clone(),
            stop.clone(),
        ));
        let (claimed_tx, claimed_rx) = mpsc::channel(16);
        let acquirer = tokio::spawn(
            Acquirer {
                cp: self.cp.clone(),
                me: id,
                metadata,
                slots: Arc::new(Semaphore::new(cfg.max_concurrent_jobs)),
                jitter: Duration::from_millis(cfg.claim_jitter_ms),
                router: router.clone(),
                out: claimed_tx,
                stop: shutdown.drain.clone(),
            }
            .run(),
        );
        if cfg.shutdown_timeout_secs > 0 {
            let (shutdown, timeout) = (
                shutdown.clone(),
                Duration::from_secs(cfg.shutdown_timeout_secs),
            );
            tokio::spawn(async move {
                shutdown.drain.cancelled().await;
                tokio::time::sleep(timeout).await;
                if !shutdown.abort.is_cancelled() {
                    tracing::warn!("shutdown timeout reached; aborting");
                    shutdown.abort();
                }
            });
        }
        let ctx = JobCtx {
            cp: self.cp.clone(),
            executor: self.executor.clone(),
            me: id,
            runner_name: name.into(),
            runner_token: self.token.clone(),
            task_api_url,
            cfg: self.cfg.clone(),
            abort: shutdown.abort.clone(),
        };
        tracing::info!(%id, "runner started");
        supervise(ctx, claimed_rx, router, shutdown.drain.clone()).await;
        let _ = acquirer.await;
        stop.cancel();
        let _ = watcher.await;
        if let Ok(Err(e)) = beat.await {
            return Err(e);
        }
        Ok(if shutdown.abort.is_cancelled() {
            Stopped::Aborted
        } else {
            Stopped::Drained
        })
    }
}

/// Runs one actor per claimed job. Returns once `claimed` is closed (the acquirer stopped) and
/// every actor has finished.
async fn supervise<E: Executor, C: ControlPlane>(
    ctx: JobCtx<E, C>,
    mut claimed: mpsc::Receiver<Claimed>,
    router: Router,
    drain: CancellationToken,
) {
    let mut actors = JoinSet::new();
    let mut open = true;
    let mut draining = false;
    while open || !actors.is_empty() {
        tokio::select! {
            c = claimed.recv(), if open => match c {
                Some(Claimed { job, events, permit }) => {
                    let (ctx, router) = (ctx.clone(), router.clone());
                    actors.spawn(async move {
                        let id = job.id;
                        run_job(ctx, job, events).await;
                        router.remove(id);
                        drop(permit);
                    });
                }
                None => open = false,
            },
            Some(res) = actors.join_next(), if !actors.is_empty() => {
                if let Err(e) = res {
                    tracing::error!(error = %e, "job actor panicked");
                }
            }
            _ = drain.cancelled(), if !draining => {
                draining = true;
                tracing::info!("draining {} jobs (send again to abort)", actors.len());
            }
        }
    }
}

/// `metor-ci runner start`: runs until SIGINT/SIGTERM (drain), a second signal (abort, exit 130)
/// or a fatal error.
pub async fn start(args: StartArgs, cfg: RunnerConfig) -> miette::Result<()> {
    let mut cfg = cfg.finalize(&args)?;
    let token = runner_token(cfg.token_path.as_deref())?;
    let work_dir = cfg.work_dir();
    std::fs::create_dir_all(&work_dir).map_err(|e| {
        RunnerError::Exec(ExecError::WorkDir(format!("{}: {e}", work_dir.display())))
    })?;
    let ca = cfg.load_ca()?;
    let client = Client::builder(&cfg.api_url)
        .token(token.clone())
        .ca_certs(ca)
        .build()
        .map_err(RunnerError::from)?;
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

/// The first SIGINT/SIGTERM drains, the second aborts.
async fn signals(shutdown: Shutdown) {
    let Ok(mut int) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
    else {
        return;
    };
    let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    else {
        return;
    };
    let next = async |int: &mut tokio::signal::unix::Signal,
                      term: &mut tokio::signal::unix::Signal|
           -> bool {
        tokio::select! {
            r = int.recv() => r.is_some(),
            r = term.recv() => r.is_some(),
        }
    };
    if !next(&mut int, &mut term).await {
        return;
    }
    tracing::warn!("shutting down: draining (send again to abort)");
    shutdown.drain();
    if !next(&mut int, &mut term).await {
        return;
    }
    tracing::warn!("aborting running jobs");
    shutdown.abort();
}
