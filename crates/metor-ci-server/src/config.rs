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
    /// The server only verifies tokens, so it needs only the public key (D56).
    pub root_public_key_path: PathBuf,
    /// A runner unseen for this long is offline, and the reaper fails its jobs (D7).
    #[serde(default = "defaults::runner_stale_after_secs")]
    pub runner_stale_after_secs: u64,
    #[serde(default = "defaults::reaper_interval_secs")]
    pub reaper_interval_secs: u64,
    /// Events older than this are pruned; watches resuming from before it get `resync_required`.
    #[serde(default = "defaults::event_retention_hours")]
    pub event_retention_hours: u64,
    #[serde(default = "defaults::prune_interval_secs")]
    pub prune_interval_secs: u64,
    /// Webhook deliveries older than this are pruned (D95).
    #[serde(default = "defaults::delivery_retention_hours")]
    pub delivery_retention_hours: u64,
    #[serde(default = "defaults::db_max_connections")]
    pub db_max_connections: u32,
    /// Events a slow watcher may fall behind before it is backfilled from the table.
    #[serde(default = "defaults::watch_buffer")]
    pub watch_buffer: usize,
    /// How long a transaction may hold back watch delivery before `/healthz` reports it (D50).
    #[serde(default = "defaults::watch_stall_warn_secs")]
    pub watch_stall_warn_secs: u64,
    #[serde(default = "defaults::max_log_chunk_bytes")]
    pub max_log_chunk_bytes: usize,
    #[serde(default = "defaults::max_body_bytes")]
    pub max_body_bytes: usize,
    /// Whether `serve` migrates the database before listening.
    #[serde(default = "defaults::run_migrations")]
    pub run_migrations: bool,
    /// Where the GUI's files come from. Not a config key: always the embedded bundle, except in
    /// tests.
    #[serde(skip)]
    pub web: WebAssets,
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
            web: WebAssets::default(),
        }
    }

    /// Applies environment overrides and checks invariants.
    pub fn finalize(mut self) -> Result<Self, ServerError> {
        if let Ok(url) = std::env::var("METOR_CI_DATABASE_URL") {
            self.database_url = url;
        }
        if self.runner_stale_after_secs <= self.reaper_interval_secs {
            return Err(ServerError::Config(
                "runner_stale_after_secs must exceed reaper_interval_secs".into(),
            ));
        }
        if self.watch_buffer == 0 || self.db_max_connections < 4 {
            return Err(ServerError::Config(
                "watch_buffer must be > 0 and db_max_connections >= 4".into(),
            ));
        }
        Ok(self)
    }

    /// `runner_stale_after_secs` as a duration for `last_seen` arithmetic.
    pub fn stale_after(&self) -> chrono::TimeDelta {
        chrono::TimeDelta::seconds(self.runner_stale_after_secs as i64)
    }

    pub fn reaper_interval(&self) -> Duration {
        Duration::from_secs(self.reaper_interval_secs)
    }
}
