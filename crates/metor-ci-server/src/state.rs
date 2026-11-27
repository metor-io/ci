use std::sync::Arc;

use chrono::Utc;
use metor_ci_auth::PublicKey;
use metor_ci_types::DeriveCtx;
use sea_orm::DatabaseConnection;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::config::ServerConfig;
use crate::hub::Hub;

/// Shared state for handlers and background tasks.
#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub pool: PgPool,
    pub root: Arc<PublicKey>,
    pub cfg: Arc<ServerConfig>,
    pub hub: Hub,
    pub shutdown: CancellationToken,
}

impl AppState {
    /// Inputs for `Object::with_derived` (D36).
    pub fn derive_ctx(&self) -> DeriveCtx {
        DeriveCtx {
            now: Utc::now(),
            runner_stale_after: self.cfg.stale_after(),
        }
    }
}
