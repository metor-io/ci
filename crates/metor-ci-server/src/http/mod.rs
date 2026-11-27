//! The HTTP surface (plan 03 §11).

mod extract;
mod info;
mod logs;
mod objects;
mod watch;

use std::time::Duration;

use axum::Router;
use axum::routing::get;
use metor_ci_types::api::routes::{LOGS, LOGS_WATCH, PREFIX};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;

pub use extract::{ApiJson, ApiQuery};

use crate::state::AppState;

/// Timeout for non-WebSocket requests.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The full router. Watch and log routes are merged in from their modules.
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/info", get(info::info))
        .route("/jobs", get(objects::list_jobs).post(objects::create_job))
        .route("/jobs/watch", get(watch::watch_jobs))
        .route("/jobs/{id}/watch", get(watch::watch_job))
        .route("/runners/watch", get(watch::watch_runners))
        .route("/runners/{id}/watch", get(watch::watch_runner))
        .route(LOGS, get(logs::read).post(logs::append))
        .route(LOGS_WATCH, get(logs::tail))
        .route(
            "/jobs/{id}",
            get(objects::get_job)
                .put(objects::put_job)
                .delete(objects::delete_job),
        )
        .route(
            "/runners",
            get(objects::list_runners).post(objects::create_runner),
        )
        .route(
            "/runners/{id}",
            get(objects::get_runner)
                .put(objects::put_runner)
                .delete(objects::delete_runner),
        );
    let body_limit = state.cfg.max_body_bytes;
    Router::new()
        .route("/healthz", get(info::healthz))
        .nest(PREFIX, api)
        .layer(RequestBodyLimitLayer::new(body_limit))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
