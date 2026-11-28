//! The HTTP surface (plan 03 §11): the router and the handler modules.

mod extract;
mod hooks;
mod info;
mod logs;
mod objects;
mod watch;
mod web;

use axum::Router;
use axum::http::Uri;
use axum::http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL};
use axum::routing::{get, post, put};
use metor_ci_types::api::Ref;
use metor_ci_types::api::routes::{LOGS, LOGS_WATCH, PREFIX};
use metor_ci_types::{Job, JobId};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::trace::TraceLayer;

pub use extract::{ApiJson, ApiQuery};
pub use web::WebAssets;

use crate::AppState;
use crate::error::{Result, ServerError};

/// The full router.
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/info", get(info::info))
        .route("/jobs", get(objects::list_jobs).post(objects::create_job))
        .route("/jobs/watch", get(watch::watch_jobs))
        .route("/jobs/{id}/watch", get(watch::watch_job))
        .route("/runners/watch", get(watch::watch_runners))
        .route("/runners/{id}/watch", get(watch::watch_runner))
        .route(
            "/queues",
            get(objects::list_queues).post(objects::create_queue),
        )
        .route("/queues/watch", get(watch::watch_queues))
        .route("/queues/{id}/watch", get(watch::watch_queue))
        .route(
            "/queues/{id}",
            get(objects::get_queue)
                .put(objects::put_queue)
                .delete(objects::delete_queue),
        )
        .route(
            "/webhooks",
            get(objects::list_webhooks).post(objects::create_webhook),
        )
        .route("/webhooks/watch", get(watch::watch_webhooks))
        .route("/webhooks/{id}/watch", get(watch::watch_webhook))
        .route(
            "/webhooks/{id}",
            get(objects::get_webhook)
                .put(objects::put_webhook)
                .delete(objects::delete_webhook),
        )
        .route(
            "/webhooks/{id}/secret",
            put(objects::put_webhook_secret).delete(objects::delete_webhook_secret),
        )
        .route("/webhooks/{id}/deliveries", get(objects::list_deliveries))
        .route(
            "/webhooks/{id}/deliveries/{delivery}",
            get(objects::get_delivery),
        )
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
        )
        .fallback(api_not_found);
    let body_limit = state.cfg.max_body_bytes;
    Router::new()
        .route("/healthz", get(info::healthz))
        .route("/hooks/{name}", post(hooks::deliver))
        .nest(PREFIX, api)
        .fallback(web::serve)
        .layer(RequestBodyLimitLayer::new(body_limit))
        .layer(TraceLayer::new_for_http())
        // Both carry tokens (D67); sensitive values print as `Sensitive` in any trace.
        .layer(SetSensitiveRequestHeadersLayer::new([
            AUTHORIZATION,
            SEC_WEBSOCKET_PROTOCOL,
        ]))
        .with_state(state)
}

/// Unknown routes under the API prefix: a coded `not_found`, never the GUI.
async fn api_not_found(uri: Uri) -> ServerError {
    ServerError::not_found(format!("route {}", uri.path()))
}

/// The job id in a path segment. Jobs have no names, so anything but digits is a 404.
fn job_id(segment: &str) -> Result<JobId> {
    match Ref::<Job>::parse(segment) {
        Ref::Id(id) => Ok(id),
        Ref::Name(_) => Err(ServerError::not_found(format!("job {segment:?}"))),
    }
}
