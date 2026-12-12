//! The `[server]` block of the config file.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use crate::error::ServerError;
pub use crate::http::WebAssets;

/// The `[server]` config block. Every field but the first three has a default.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    /// Overridden by `METOR_CI_DATABASE_URL`.
    pub database_url: String,
    /// The server only verifies tokens, so it needs only the public key.
    pub root_public_key_path: PathBuf,
    /// A runner unseen for this long is offline, and the reaper fails its jobs.
    #[serde(default = "defaults::runner_stale_after_secs")]
    pub runner_stale_after_secs: u64,
    #[serde(default = "defaults::reaper_interval_secs")]
    pub reaper_interval_secs: u64,
    /// Events older than this are pruned; watches resuming from before it get `resync_required`.
    #[serde(default = "defaults::event_retention_hours")]
    pub event_retention_hours: u64,
    #[serde(default = "defaults::prune_interval_secs")]
    pub prune_interval_secs: u64,
    /// Webhook deliveries older than this are pruned.
    #[serde(default = "defaults::delivery_retention_hours")]
    pub delivery_retention_hours: u64,
    #[serde(default = "defaults::db_max_connections")]
    pub db_max_connections: u32,
    /// Events a slow watcher may fall behind before it is backfilled from the table.
    #[serde(default = "defaults::watch_buffer")]
    pub watch_buffer: usize,
    /// How long a transaction may hold back watch delivery before `/healthz` reports it.
    #[serde(default = "defaults::watch_stall_warn_secs")]
    pub watch_stall_warn_secs: u64,
    #[serde(default = "defaults::max_log_chunk_bytes")]
    pub max_log_chunk_bytes: usize,
    #[serde(default = "defaults::max_body_bytes")]
    pub max_body_bytes: usize,
    /// Whether `serve` migrates the database before listening.
    #[serde(default = "defaults::run_migrations")]
    pub run_migrations: bool,
    /// The server's session key. Set both this and `session_cert_path` to let people
    /// sign in through identity providers.
    #[serde(default)]
    pub session_key_path: Option<PathBuf>,
    /// The root-signed certificate for the session key, from `metor-ci auth delegate`.
    #[serde(default)]
    pub session_cert_path: Option<PathBuf>,
    /// The URL people and providers reach the server at, such as `https://ci.example.com`.
    /// Redirect URIs are `{public_url}/auth/{provider}/callback`. Required for sign-in.
    #[serde(default)]
    pub public_url: Option<String>,
    /// How long a session lasts before signing in again.
    #[serde(default = "defaults::session_ttl_hours")]
    pub session_ttl_hours: u64,
    /// The S3 store for files and test reports (D183). Without it they are disabled (D203).
    #[serde(default)]
    pub artifacts: Option<crate::store::ArtifactsConfig>,
    /// Job identity tokens (plan 23). Without it, jobs can't request ID tokens and the
    /// discovery routes are 404.
    #[serde(default)]
    pub oidc: Option<IdTokenConfig>,
    /// Where the GUI's files come from. Not a config key: always the embedded bundle, except in
    /// tests.
    #[serde(skip)]
    pub web: WebAssets,
}

/// The `[server.oidc]` block: the key that signs jobs' ID tokens (D237). The issuer is
/// `issuer` when set, else `public_url`, so one of them is required (D248).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdTokenConfig {
    /// The RSA private key, from `metor-ci auth keygen --oidc`.
    pub key_path: PathBuf,
    /// Keys signed with before a rotation. They stay in the JWKS, so tokens they signed keep
    /// verifying, but never sign again.
    #[serde(default)]
    pub previous_key_paths: Vec<PathBuf>,
    /// The longest lifetime a request may ask for (D239).
    #[serde(default = "defaults::max_lifetime_secs")]
    pub max_lifetime_secs: u32,
    /// The tokens' issuer, when it isn't `public_url` (D248): a public HTTPS location, such as an
    /// S3 bucket, serving the files `metor-ci oidc export` writes. That lets cloud providers
    /// verify tokens from a server they can't reach.
    #[serde(default)]
    pub issuer: Option<String>,
}

impl IdTokenConfig {
    /// A config signing with the key at `key_path`, with the default cap and no rotation or
    /// issuer override.
    pub fn new(key_path: impl Into<PathBuf>) -> Self {
        Self {
            key_path: key_path.into(),
            previous_key_paths: Vec::new(),
            max_lifetime_secs: defaults::max_lifetime_secs(),
            issuer: None,
        }
    }
}

mod defaults {
    pub fn runner_stale_after_secs() -> u64 {
        60
    }
    pub fn reaper_interval_secs() -> u64 {
        15
    }
    pub fn event_retention_hours() -> u64 {
        72
    }
    pub fn prune_interval_secs() -> u64 {
        3600
    }
    pub fn delivery_retention_hours() -> u64 {
        168
    }
    pub fn db_max_connections() -> u32 {
        20
    }
    pub fn watch_buffer() -> usize {
        4096
    }
    pub fn watch_stall_warn_secs() -> u64 {
        30
    }
    pub fn max_log_chunk_bytes() -> usize {
        metor_ci_types::api::logs::MAX_CHUNK_BYTES
    }
    pub fn max_body_bytes() -> usize {
        metor_ci_types::api::MAX_BODY_BYTES
    }
    pub fn run_migrations() -> bool {
        true
    }
    pub fn session_ttl_hours() -> u64 {
        12
    }
    pub fn max_lifetime_secs() -> u32 {
        metor_ci_types::id_token::DEFAULT_MAX_LIFETIME_SECS
    }
}

impl ServerConfig {
    /// A config with defaults for everything optional, for tests and embedding.
    pub fn new(
        listen: SocketAddr,
        database_url: impl Into<String>,
        root_public_key_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            listen,
            database_url: database_url.into(),
            root_public_key_path: root_public_key_path.into(),
            runner_stale_after_secs: defaults::runner_stale_after_secs(),
            reaper_interval_secs: defaults::reaper_interval_secs(),
            event_retention_hours: defaults::event_retention_hours(),
            prune_interval_secs: defaults::prune_interval_secs(),
            delivery_retention_hours: defaults::delivery_retention_hours(),
            db_max_connections: defaults::db_max_connections(),
            watch_buffer: defaults::watch_buffer(),
            watch_stall_warn_secs: defaults::watch_stall_warn_secs(),
            max_log_chunk_bytes: defaults::max_log_chunk_bytes(),
            max_body_bytes: defaults::max_body_bytes(),
            run_migrations: defaults::run_migrations(),
            session_key_path: None,
            session_cert_path: None,
            public_url: None,
            session_ttl_hours: defaults::session_ttl_hours(),
            artifacts: None,
            oidc: None,
            web: WebAssets::default(),
        }
    }

    /// Applies environment overrides and checks invariants.
    pub fn finalize(mut self) -> Result<Self, ServerError> {
        if let Ok(url) = std::env::var("METOR_CI_DATABASE_URL") {
            self.database_url = url;
        }
        if self.reaper_interval_secs == 0 {
            return Err(ServerError::Config(
                "reaper_interval_secs must be > 0".into(),
            ));
        }
        if self.runner_stale_after_secs <= self.reaper_interval_secs {
            return Err(ServerError::Config(
                "runner_stale_after_secs must exceed reaper_interval_secs".into(),
            ));
        }
        if i64::try_from(self.runner_stale_after_secs).is_err() {
            return Err(ServerError::Config(
                "runner_stale_after_secs is too large".into(),
            ));
        }
        if self.watch_buffer == 0 || self.db_max_connections < 4 {
            return Err(ServerError::Config(
                "watch_buffer must be > 0 and db_max_connections >= 4".into(),
            ));
        }
        if self.session_key_path.is_some() != self.session_cert_path.is_some() {
            return Err(ServerError::Config(
                "set both session_key_path and session_cert_path, or neither".into(),
            ));
        }
        if let Some(url) = &mut self.public_url {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(ServerError::Config(
                    "public_url must start with https:// or http://".into(),
                ));
            }
            while url.ends_with('/') {
                url.pop();
            }
        }
        if self.session_key_path.is_some() && self.public_url.is_none() {
            return Err(ServerError::Config(
                "sign-in needs public_url, which providers redirect back to".into(),
            ));
        }
        if let Some(oidc) = &mut self.oidc {
            if let Some(url) = &mut oidc.issuer {
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err(ServerError::Config(
                        "[server.oidc] issuer must start with https:// or http://".into(),
                    ));
                }
                while url.ends_with('/') {
                    url.pop();
                }
            }
            if oidc.issuer.is_none() && self.public_url.is_none() {
                return Err(ServerError::Config(
                    "[server.oidc] needs an issuer: set its issuer, or [server] public_url".into(),
                ));
            }
            let min = metor_ci_types::id_token::MIN_LIFETIME_SECS;
            if oidc.max_lifetime_secs < min {
                return Err(ServerError::Config(format!(
                    "[server.oidc] max_lifetime_secs must be at least {min}"
                )));
            }
        }
        if self.session_ttl_hours == 0 || self.session_ttl_hours.checked_mul(3600).is_none() {
            return Err(ServerError::Config(
                "session_ttl_hours must be > 0 and not overflow".into(),
            ));
        }
        Ok(self)
    }

    /// The session lifetime.
    pub fn session_ttl(&self) -> Duration {
        Duration::from_secs(self.session_ttl_hours * 3600)
    }

    /// Loads the session key and checks its certificate against `root`, or `None` when sign-in
    /// isn't configured. A bad or expired certificate is a startup error.
    pub fn load_signer(
        &self,
        root: &metor_ci_auth::PublicKey,
    ) -> Result<Option<crate::model::session::SessionSigner>, ServerError> {
        let (Some(key_path), Some(cert_path)) = (&self.session_key_path, &self.session_cert_path)
        else {
            return Ok(None);
        };
        let key = metor_ci_auth::KeyPair::from(&metor_ci_auth::load_private_key(key_path)?);
        let cert = std::fs::read_to_string(cert_path).map_err(|e| {
            ServerError::Config(format!("cannot read {}: {e}", cert_path.display()))
        })?;
        let delegation =
            metor_ci_auth::Delegation::verify(&cert, root, std::time::SystemTime::now())?;
        crate::model::session::SessionSigner::new(key, delegation).map(Some)
    }

    /// Loads the ID token signing keys, or `None` when `[server.oidc]` isn't configured. A bad key
    /// is a startup error.
    pub fn load_id_token_issuer(
        &self,
    ) -> Result<Option<crate::model::id_token::Issuer>, ServerError> {
        let Some(oidc) = &self.oidc else {
            return Ok(None);
        };
        let Some(issuer) = oidc.issuer.as_ref().or(self.public_url.as_ref()) else {
            return Ok(None);
        };
        let keys = metor_ci_auth::OidcKeys {
            current: metor_ci_auth::OidcKey::load(&oidc.key_path)?,
            previous: oidc
                .previous_key_paths
                .iter()
                .map(metor_ci_auth::OidcKey::load)
                .collect::<Result<_, _>>()?,
        };
        Ok(Some(crate::model::id_token::Issuer {
            keys,
            issuer: issuer.clone(),
            max_lifetime_secs: oidc.max_lifetime_secs,
        }))
    }

    /// `runner_stale_after_secs` as a duration for `last_seen` arithmetic.
    pub fn stale_after(&self) -> chrono::TimeDelta {
        chrono::TimeDelta::seconds(self.runner_stale_after_secs as i64)
    }

    pub fn reaper_interval(&self) -> Duration {
        Duration::from_secs(self.reaper_interval_secs)
    }
}
