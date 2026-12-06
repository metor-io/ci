//! An in-process server for integration tests.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime};

use metor_ci_auth::{Delegation, KeyPair, MintSpec, Role};
use metor_ci_types::{Grant, GrantRole, Identity, IdentityProvider, Object};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::Trust;
use crate::config::ServerConfig;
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
    crate::db::migrate(&pool).await.expect("migrate");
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
    let serve_pool = pool.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::serve_on(listener, cfg, trust, serve_pool, token).await {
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

/// The bucket the tests' artifact stores share.
pub const TEST_BUCKET: &str = "metor-ci-test";

/// An artifact store config for the dev shell's MinIO (`just s3-up`, D204), from
/// `TEST_S3_ENDPOINT`, `TEST_S3_ACCESS_KEY` and `TEST_S3_SECRET_KEY`. Each call gets a prefix of
/// its own, so tests don't see each other's keys. Creates [`TEST_BUCKET`] if it's missing.
///
/// # Panics
///
/// If the variables are unset or the store can't be reached.
pub async fn test_store() -> crate::store::ArtifactsConfig {
    use rusty_s3::actions::CreateBucket;
    use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

    let var = |k: &str| {
        std::env::var(k).unwrap_or_else(|_| {
            panic!("{k} is unset: run the tests in `nix develop`, after `just s3-up`")
        })
    };
    let (endpoint, key, secret) = (
        var("TEST_S3_ENDPOINT"),
        var("TEST_S3_ACCESS_KEY"),
        var("TEST_S3_SECRET_KEY"),
    );
    let secret_path = std::env::temp_dir().join(format!("metor-ci-test-s3-{key}.secret"));
    std::fs::write(&secret_path, &secret).expect("write the test S3 secret");
    let bucket = Bucket::new(
        endpoint.parse().expect("TEST_S3_ENDPOINT"),
        UrlStyle::Path,
        TEST_BUCKET,
        "us-east-1",
    )
    .expect("bucket");
    let creds = Credentials::new(key.clone(), secret);
    let create = CreateBucket::new(&bucket, &creds).sign(Duration::from_secs(60));
    let resp = reqwest::Client::new()
        .put(create)
        .send()
        .await
        .unwrap_or_else(|e| panic!("can't reach {endpoint}: {e}; run `just s3-up`"));
    // 409 is BucketAlreadyOwnedByYou.
    assert!(
        resp.status().is_success() || resp.status() == reqwest::StatusCode::CONFLICT,
        "creating {TEST_BUCKET}: {}",
        resp.status()
    );
    let mut cfg = crate::store::ArtifactsConfig::new(endpoint, TEST_BUCKET);
    cfg.prefix = format!("test-{:016x}/", rand::random::<u64>());
    cfg.access_key_id = Some(key);
    cfg.secret_access_key_path = Some(secret_path);
    cfg
}
