//! An in-process server for integration tests (plans 04/05).

use std::net::SocketAddr;
use std::time::{Duration, SystemTime};

use metor_ci_auth::{Delegation, KeyPair, MintSpec, Role};
use metor_ci_types::{Grant, GrantRole, Identity, IdentityProvider, Object};
use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::Trust;
use crate::config::ServerConfig;
use crate::db::Migrator;
use crate::model::session::SessionSigner;

mod mock_idp;
pub use mock_idp::MockIdp;

/// A running server on 127.0.0.1; stops when dropped.
pub struct TestServer {
    /// Base URL, e.g. `http://127.0.0.1:41234`.
    pub url: String,
    /// An admin token minted from `root`.
    pub admin_token: String,
    /// The root key pair the server trusts.
    pub root: KeyPair,
    /// Signs session tokens. Its certificate allows admin sessions and lasts 30 days.
    pub signer: std::sync::Arc<SessionSigner>,
    pool: PgPool,
    _guard: DropGuard,
}

impl TestServer {
    /// Mints a token for `role` (`runner_name` is required for runners).
    pub fn mint(&self, role: Role, runner_name: Option<&str>) -> String {
        let spec = MintSpec {
            role,
            runner_name: runner_name.map(Into::into),
            ttl: None,
        };
        spec.mint(&self.root, SystemTime::now())
            .expect("mint test token")
    }

    /// Starts a session for `identity` through `provider` with `grant`, as a sign-in would, and
    /// returns its token.
    pub async fn sign_in(
        &self,
        provider: &Object<IdentityProvider>,
        identity: &Identity,
        grant: &Grant,
    ) -> String {
        let (_, token) = self
            .signer
            .start(
                &self.pool,
                provider,
                identity,
                grant,
                Duration::from_secs(3600),
            )
            .await
            .expect("start a test session");
        token
    }
}

/// Migrates `pool`'s database and serves on an ephemeral port until the result is dropped.
pub async fn spawn_test_server(pool: PgPool) -> TestServer {
    spawn_test_server_with(pool, |_| {}).await
}

/// Like [`spawn_test_server`], adjusting the config first.
pub async fn spawn_test_server_with(
    pool: PgPool,
    adjust: impl FnOnce(&mut ServerConfig),
) -> TestServer {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool);
    Migrator::up(&db, None).await.expect("migrate");
    let root = KeyPair::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local addr");
    let url = format!("http://{addr}");
    let mut cfg = ServerConfig::new(addr, "unused", "unused");
    cfg.public_url = Some(url.clone());
    adjust(&mut cfg);
    let session = KeyPair::new();
    let delegation = Delegation::new(
        session.public(),
        GrantRole::Admin,
        SystemTime::now(),
        Duration::from_secs(30 * 24 * 3600),
    )
    .expect("delegate");
    let signer = std::sync::Arc::new(SessionSigner::new(session, delegation).expect("signer"));
    let shutdown = CancellationToken::new();
    let trust = Trust {
        root: root.public(),
        signer: Some(signer.clone()),
    };
    let token = shutdown.clone();
    let pool = db.get_postgres_connection_pool().clone();
    tokio::spawn(async move {
        if let Err(e) = crate::serve_on(listener, cfg, trust, db, token).await {
            tracing::error!(error = %e, "test server failed");
        }
    });
    let mut server = TestServer {
        url,
        admin_token: String::new(),
        root,
        signer,
        pool,
        _guard: shutdown.drop_guard(),
    };
    server.admin_token = server.mint(Role::Admin, None);
    server
}
