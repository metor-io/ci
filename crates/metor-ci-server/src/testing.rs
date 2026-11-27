//! An in-process server for integration tests (plans 04/05).

use std::net::SocketAddr;
use std::time::SystemTime;

use metor_ci_auth::{KeyPair, MintSpec, Role};
use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::config::ServerConfig;
use crate::db::Migrator;

/// A running server on 127.0.0.1; stops when dropped.
pub struct TestServer {
    /// Base URL, e.g. `http://127.0.0.1:41234`.
    pub url: String,
    pub admin_token: String,
    pub root: KeyPair,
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
        metor_ci_auth::mint(&self.root, &spec, SystemTime::now()).expect("mint test token")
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
    let root = metor_ci_auth::generate_root();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local addr");
    let mut cfg = ServerConfig::new(addr, "unused", "unused");
    adjust(&mut cfg);
    let shutdown = CancellationToken::new();
    let public = root.public();
    let token = shutdown.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::serve_on(listener, cfg, public, db, token).await {
            tracing::error!(error = %e, "test server failed");
        }
    });
    let admin_token = metor_ci_auth::mint(
        &root,
        &MintSpec {
            role: Role::Admin,
            runner_name: None,
            ttl: None,
        },
        SystemTime::now(),
    )
    .expect("mint admin token");
    TestServer {
        url: format!("http://{addr}"),
        admin_token,
        root,
        _guard: shutdown.drop_guard(),
    }
}
