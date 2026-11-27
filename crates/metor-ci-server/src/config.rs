use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use crate::error::ServerError;

/// The `[server]` config block.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    /// Overridden by `METOR_CI_DATABASE_URL`.
    pub database_url: String,
    /// The server only verifies tokens, so it needs only the public key (D56).
    pub root_public_key_path: PathBuf,
    #[serde(default = "d::stale")]
    pub runner_stale_after_secs: u64,
    #[serde(default = "d::reaper")]
    pub reaper_interval_secs: u64,
    #[serde(default = "d::retention")]
    pub event_retention_hours: u64,
    #[serde(default = "d::prune")]
    pub prune_interval_secs: u64,
    #[serde(default = "d::conns")]
    pub db_max_connections: u32,
    #[serde(default = "d::watch_buffer")]
    pub watch_buffer: usize,
    #[serde(default = "d::stall")]
    pub watch_stall_warn_secs: u64,
    #[serde(default = "d::chunk")]
    pub max_log_chunk_bytes: usize,
    #[serde(default = "d::body")]
    pub max_body_bytes: usize,
    #[serde(default = "d::yes")]
    pub run_migrations: bool,
}

mod d {
    pub fn stale() -> u64 {
        60
    }
    pub fn reaper() -> u64 {
        15
    }
    pub fn retention() -> u64 {
        72
    }
    pub fn prune() -> u64 {
        3600
    }
    pub fn conns() -> u32 {
        20
    }
    pub fn watch_buffer() -> usize {
        4096
    }
    pub fn stall() -> u64 {
        30
    }
    pub fn chunk() -> usize {
        metor_ci_types::api::logs::MAX_CHUNK_BYTES
    }
    pub fn body() -> usize {
        metor_ci_types::api::MAX_BODY_BYTES
    }
    pub fn yes() -> bool {
        true
    }
}

impl ServerConfig {
    /// A config for tests and embedding, with defaults for everything optional.
    pub fn new(
        listen: SocketAddr,
        database_url: impl Into<String>,
        root_public_key_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            listen,
            database_url: database_url.into(),
            root_public_key_path: root_public_key_path.into(),
            runner_stale_after_secs: d::stale(),
            reaper_interval_secs: d::reaper(),
            event_retention_hours: d::retention(),
            prune_interval_secs: d::prune(),
            db_max_connections: d::conns(),
            watch_buffer: d::watch_buffer(),
            watch_stall_warn_secs: d::stall(),
            max_log_chunk_bytes: d::chunk(),
            max_body_bytes: d::body(),
            run_migrations: true,
        }
    }

    /// Applies env overrides and checks invariants.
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

    pub fn stale_after(&self) -> chrono::TimeDelta {
        chrono::TimeDelta::seconds(self.runner_stale_after_secs as i64)
    }

    pub fn reaper_interval(&self) -> Duration {
        Duration::from_secs(self.reaper_interval_secs)
    }
}
