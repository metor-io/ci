//! The metor-ci API server: HTTP handlers, the watch hub and the background tasks over one
//! Postgres database.

pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod hub;
pub mod model;
pub mod oidc;
pub mod store;
pub mod tasks;
pub mod testing;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use metor_ci_auth::{PublicKey, TrustedKeys};
use metor_ci_types::DeriveCtx;
use model::session::SessionSigner;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use config::ServerConfig;
pub use error::ServerError;
pub use http::router;

/// Shared state for handlers and background tasks.
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    /// The keys tokens are verified against.
    pub keys: Arc<TrustedKeys>,
    /// Signs session tokens; `None` when sign-in is not configured.
    pub signer: Option<Arc<SessionSigner>>,
    /// Provider adapters and their discovery cache.
    pub oidc: Arc<oidc::Flows>,
    pub cfg: Arc<ServerConfig>,
    /// The artifact store, when `[server.artifacts]` configures one (D203).
    pub artifacts: Option<Arc<store::ArtifactStore>>,
    /// Signs jobs' ID tokens, when `[server.oidc]` is configured (plan 23).
    pub id_tokens: Option<Arc<model::id_token::Issuer>>,
    pub hub: hub::Hub,
    pub shutdown: CancellationToken,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("sign_in_enabled", &self.signer.is_some())
            .field("listen", &self.cfg.listen)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Inputs for [`Object::with_derived`](metor_ci_types::Object::with_derived).
    pub fn derive_ctx(&self) -> DeriveCtx {
        DeriveCtx {
            now: Utc::now(),
            runner_stale_after: self.cfg.stale_after(),
        }
    }
}

/// `metor-ci serve` flags; they override the `[server]` block.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct ServeArgs {
    /// Address to listen on.
    #[arg(long)]
    pub listen: Option<SocketAddr>,
}

/// Runs the server until SIGINT or SIGTERM.
pub async fn serve(args: ServeArgs, mut cfg: ServerConfig) -> miette::Result<()> {
    if let Some(listen) = args.listen {
        cfg.listen = listen;
    }
    let shutdown = CancellationToken::new();
    let signal = shutdown.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("shutting down");
        signal.cancel();
    });
    run(cfg, shutdown).await.map_err(miette::Report::new)
}

async fn wait_for_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term) => tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} },
            Err(_) => {
                let _ = ctrl_c.await;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
}

/// Connects, migrates, and serves until `shutdown` is cancelled.
pub async fn run(cfg: ServerConfig, shutdown: CancellationToken) -> Result<(), ServerError> {
    let cfg = cfg.finalize()?;
    let root = metor_ci_auth::load_public_key(&cfg.root_public_key_path)?;
    let signer = cfg.load_signer(&root)?;
    if let Some(s) = &signer {
        tracing::info!(
            max_role = s.delegation.max_role.as_str(),
            expires_at = %chrono::DateTime::<Utc>::from(s.delegation.expires_at),
            "sign-in enabled"
        );
    }
    let pool = PgPoolOptions::new()
        .max_connections(cfg.db_max_connections)
        .connect(&cfg.database_url)
        .await?;
    if cfg.run_migrations {
        db::migrate(&pool).await?;
    }
    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|source| ServerError::Bind {
            addr: cfg.listen,
            source,
        })?;
    serve_on(
        listener,
        cfg,
        Trust {
            root,
            signer: signer.map(Arc::new),
        },
        pool,
        shutdown,
    )
    .await
}

/// What the server trusts and signs with.
#[derive(Debug)]
pub struct Trust {
    pub root: PublicKey,
    /// The delegated session key, when sign-in is configured.
    pub signer: Option<Arc<SessionSigner>>,
}

/// Serves on an already-bound listener with an already-migrated database.
pub async fn serve_on(
    listener: TcpListener,
    cfg: ServerConfig,
    trust: Trust,
    pool: PgPool,
    shutdown: CancellationToken,
) -> Result<(), ServerError> {
    let artifacts = match &cfg.artifacts {
        Some(a) => {
            let store = store::ArtifactStore::new(a)?;
            tracing::info!(store = ?store, "artifact store");
            Some(Arc::new(store))
        }
        None => None,
    };
    let id_tokens = cfg.load_id_token_issuer()?.map(|i| {
        tracing::info!(issuer = %i.issuer, kid = i.keys.current.kid(), "ID tokens enabled");
        Arc::new(i)
    });
    let state = AppState {
        id_tokens,
        hub: hub::Hub::new(pool.clone(), &cfg),
        artifacts,
        pool,
        keys: Arc::new(TrustedKeys {
            root: trust.root,
            session: trust.signer.as_ref().map(|s| s.delegation.clone()),
        }),
        signer: trust.signer,
        oidc: Arc::new(oidc::Flows::default()),
        cfg: Arc::new(cfg),
        shutdown: shutdown.clone(),
    };
    let tracker = TaskTracker::new();
    state.hub.start(shutdown.clone(), &tracker);
    tasks::spawn(&state, &tracker);
    tracker.close();
    tracing::info!(addr = ?listener.local_addr().ok(), "listening");
    let app = router(state.clone());
    let stop = shutdown.clone();
    let served = axum::serve(listener, app)
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await
        .map_err(|source| ServerError::Bind {
            addr: state.cfg.listen,
            source,
        });
    shutdown.cancel();
    if tokio::time::timeout(Duration::from_secs(10), tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("background tasks did not stop within 10s");
    }
    state.pool.close().await;
    served
}
