//! The HTTP surface: the router and the handler modules.

mod access;
mod artifacts;
mod extract;
mod gates;
mod hooks;
mod id_tokens;
mod info;
mod logs;
mod metadata;
mod objects;
mod projects;
mod signin;
mod specs;
mod watch;
mod web;

use axum::Router;
use axum::http::Uri;
use axum::http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL};
use axum::routing::{delete, get, patch, post, put};
use metor_ci_types::api::Ref;
use metor_ci_types::api::routes::{
    ID_TOKENS, JWKS, LOGS, LOGS_WATCH, OPENID_CONFIGURATION, PREFIX,
};
use metor_ci_types::spec::JobSpec;
use metor_ci_types::{
    Artifact, IdentityProvider, Job, JobId, Project, Queue, RoleBinding, Runner, Webhook,
};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::trace::TraceLayer;

pub use extract::{ApiJson, ApiQuery};
pub use web::WebAssets;

use crate::AppState;
use crate::error::{Result, ServerError};

/// The full router.
pub fn router(state: AppState) -> Router {
    // Jobs, specs, webhooks, queues and artifacts: mounted flat, where ids work and lists span every
    // project, and under `/projects/{project}`, where creates and names work (D165).
    let projected = Router::new()
        .route("/jobs", get(objects::list_jobs).post(objects::create_job))
        .route("/jobs/watch", get(watch::watch_jobs))
        .route(
            "/jobs/{id}",
            get(objects::get_job)
                .put(objects::put_job)
                .delete(objects::delete_job),
        )
        .route("/jobs/{id}/watch", get(watch::watch_job))
        .route("/jobs/{id}/family", get(objects::job_family))
        .route("/jobs/{id}/submit", post(gates::submit))
        .route("/jobs/{id}/preview", post(gates::preview))
        .route("/jobs/{id}/form", post(gates::form))
        .route("/jobs/{id}/rerun", post(gates::rerun))
        .route(ID_TOKENS, get(id_tokens::list).post(id_tokens::create))
        .route("/jobs/{id}/metadata", patch(metadata::merge_job))
        .route(
            "/jobs/{id}/tasks/{key}/metadata",
            patch(metadata::merge_task),
        )
        .route(
            "/queues",
            get(objects::list_queues).post(objects::create_queue),
        )
        .route("/queues/watch", get(watch::watch_collection::<Queue>))
        .route("/queues/{id}/watch", get(watch::watch_named::<Queue>))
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
        .route("/webhooks/watch", get(watch::watch_collection::<Webhook>))
        .route("/webhooks/{id}/watch", get(watch::watch_named::<Webhook>))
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
        .route(
            "/job_specs",
            get(specs::list_specs).post(specs::create_spec),
        )
        .route("/job_specs/check", post(specs::check_spec))
        .route("/job_specs/watch", get(watch::watch_collection::<JobSpec>))
        .route("/job_specs/{id}/watch", get(watch::watch_named::<JobSpec>))
        .route(
            "/job_specs/{id}",
            get(specs::get_spec)
                .put(specs::put_spec)
                .delete(specs::delete_spec),
        )
        .route(
            "/job_specs/{id}/runs",
            get(specs::list_runs).post(specs::run_spec),
        )
        .route("/job_specs/{id}/preview", post(specs::preview_spec))
        .route("/job_specs/{id}/form", post(specs::form_spec))
        .route("/job_specs/{id}/runs/{n}", get(specs::get_run))
        .route("/job_specs/{id}/runs/{n}/rerun", post(specs::rerun_spec))
        .route("/job_specs/{id}/runs/{n}/cancel", post(specs::cancel_run))
        .route(
            "/job_specs/{id}/runs/{n}/metadata",
            patch(metadata::merge_run),
        )
        .route("/job_specs/{id}/revisions", get(specs::list_revisions))
        .route(
            "/artifacts",
            get(artifacts::list_artifacts).post(artifacts::create_artifact),
        )
        .route("/artifacts/watch", get(watch::watch_collection::<Artifact>))
        .route(
            "/artifacts/{id}",
            get(artifacts::get_artifact)
                .put(artifacts::put_artifact)
                .delete(artifacts::delete_artifact),
        )
        .route("/artifacts/{id}/upload", post(artifacts::upload_url))
        .route("/artifacts/{id}/watch", get(artifacts::watch_artifact))
        .route("/artifacts/{id}/complete", post(artifacts::complete))
        .route("/artifacts/{id}/link", post(artifacts::link));
    let api = Router::new()
        .route("/info", get(info::info))
        .merge(projected.clone())
        .nest("/projects/{project}", projected)
        .route(
            "/projects",
            get(projects::list_projects).post(projects::create_project),
        )
        .route("/projects/watch", get(watch::watch_collection::<Project>))
        .route(
            "/projects/{project}",
            get(projects::get_project)
                .put(projects::put_project)
                .delete(projects::delete_project),
        )
        .route("/projects/{project}/watch", get(watch::watch_project))
        .route("/runners/watch", get(watch::watch_collection::<Runner>))
        .route("/runners/{id}/watch", get(watch::watch_named::<Runner>))
        .route("/auth/providers", get(access::auth_providers))
        .route(
            "/identity_providers",
            get(access::list_providers).post(access::create_provider),
        )
        .route(
            "/identity_providers/watch",
            get(watch::watch_collection::<IdentityProvider>),
        )
        .route(
            "/identity_providers/{id}/watch",
            get(watch::watch_named::<IdentityProvider>),
        )
        .route(
            "/identity_providers/{id}",
            get(access::get_provider)
                .put(access::put_provider)
                .delete(access::delete_provider),
        )
        .route(
            "/identity_providers/{id}/secret",
            put(access::put_provider_secret).delete(access::delete_provider_secret),
        )
        .route(
            "/identity_providers/{id}/attempts",
            get(access::list_attempts),
        )
        .route(
            "/role_bindings",
            get(access::list_bindings).post(access::create_binding),
        )
        .route(
            "/role_bindings/watch",
            get(watch::watch_collection::<RoleBinding>),
        )
        .route(
            "/role_bindings/{id}/watch",
            get(watch::watch_named::<RoleBinding>),
        )
        .route(
            "/role_bindings/{id}",
            get(access::get_binding)
                .put(access::put_binding)
                .delete(access::delete_binding),
        )
        .route("/sessions", get(access::list_sessions))
        .route("/sessions/self", delete(access::sign_out))
        .route("/sessions/{id}", delete(access::revoke_session))
        .route(LOGS, get(logs::read).post(logs::append))
        .route(LOGS_WATCH, get(logs::tail))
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
        .route("/hooks/{project}/{name}", post(hooks::deliver))
        .route(OPENID_CONFIGURATION, get(id_tokens::discovery))
        .route(JWKS, get(id_tokens::jwks))
        .route("/auth/{provider}/login", get(signin::login))
        .route("/auth/{provider}/callback", get(signin::callback))
        .nest(PREFIX, api)
        .fallback(web::serve)
        .layer(RequestBodyLimitLayer::new(body_limit))
        .layer(TraceLayer::new_for_http())
        // Both carry tokens; sensitive values print as `Sensitive` in any trace.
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
