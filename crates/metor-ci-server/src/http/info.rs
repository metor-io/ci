//! `/info` and `/healthz`.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::Utc;
use metor_ci_types::api::{API_VERSION, ServerInfo};
use sea_orm::ConnectionTrait;
use serde_json::json;

use crate::AppState;
use crate::auth::Authed;

/// `GET /api/v1/info`: any valid token (D36).
pub async fn info(State(s): State<AppState>, authed: Authed) -> Json<ServerInfo> {
    Json(ServerInfo {
        api_version: API_VERSION,
        server_version: env!("CARGO_PKG_VERSION").into(),
        runner_stale_after_secs: s.cfg.runner_stale_after_secs,
        event_retention_hours: s.cfg.event_retention_hours,
        now: Utc::now(),
        caller: authed.caller(),
        token_expires_at: authed.token_expires_at(),
        public_url: s.cfg.public_url.clone(),
    })
}

/// How long before the session certificate expires `/healthz` starts warning.
const DELEGATION_WARN: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 3600);

/// `GET /healthz`: unauthenticated. 503 if the DB or the event listener is down; 200 with
/// `degraded` while watch delivery is stalled (D50) or the session certificate expires within
/// 14 days (D104).
pub async fn healthz(State(s): State<AppState>) -> impl IntoResponse {
    let db = s.db.execute_unprepared("SELECT 1").await.is_ok();
    let listener = s.hub.listener_ok();
    let stalled = s.hub.stalled();
    let expiring = s
        .signer
        .as_ref()
        .is_some_and(|signer| signer.expiring(std::time::SystemTime::now(), DELEGATION_WARN));
    let status = match (db && listener, stalled || expiring) {
        (false, _) => "down",
        (true, true) => "degraded",
        (true, false) => "ok",
    };
    let code = if db && listener {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = json!({
        "status": status,
        "db": if db { "ok" } else { "down" },
        "listener": if listener { "ok" } else { "down" },
        "watch": if stalled { "stalled" } else { "ok" },
        "delegation": match (&s.signer, expiring) {
            (None, _) => "none",
            (Some(_), true) => "expiring",
            (Some(_), false) => "ok",
        },
    });
    (code, Json(body))
}
