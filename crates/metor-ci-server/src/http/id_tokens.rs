//! Job identity tokens (plan 23): minting and listing a job's ID tokens, and the issuer's
//! unauthenticated discovery documents.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{CreateIdToken, IdTokenList};
use metor_ci_types::codes::Code;
use metor_ci_types::id_token::OidcDiscovery;
use metor_ci_types::{Job, JobId};

use super::extract::{Item, Scope};
use super::{ApiJson, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::error::{Result, ServerError};
use crate::model;
use crate::model::id_token::Issuer;

/// How long relying parties may cache the discovery documents.
const DISCOVERY_CACHE: &str = "public, max-age=300";

fn issuer(s: &AppState) -> Result<&Issuer> {
    s.id_tokens.as_deref().ok_or_else(|| {
        ServerError::api(
            Code::IdTokensDisabled,
            "this server doesn't issue ID tokens",
        )
    })
}

/// `POST /jobs/{id}/id_tokens`: only job `id`'s own token, while the job is active (D235).
pub async fn create(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(req): ApiJson<CreateIdToken>,
) -> Result<Response> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    let issuer = issuer(&s)?;
    if authed.job_scope != Some(id) {
        return Err(ServerError::api(
            Code::IdTokenForbidden,
            format!("only job {id}'s own token can request its ID tokens"),
        ));
    }
    let issued = model::id_token::issue(&s.pool, issuer, id, &req).await?;
    Ok((StatusCode::CREATED, Json(issued)).into_response())
}

/// `GET /jobs/{id}/id_tokens`: anyone who can read the job.
pub async fn list(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Json<IdTokenList>> {
    let id: JobId = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    authed.authorize(Operation::Read, ResourceKind::Job, Target::object(id.0))?;
    Ok(Json(model::id_token::list(&s.pool, id).await?))
}

/// `GET /.well-known/openid-configuration`; 404 when ID tokens are off.
pub async fn discovery(State(s): State<AppState>) -> Result<Response> {
    let issuer = s
        .id_tokens
        .as_deref()
        .ok_or_else(|| ServerError::not_found("the OpenID configuration"))?;
    let doc = OidcDiscovery::new(&issuer.issuer);
    Ok(([(CACHE_CONTROL, DISCOVERY_CACHE)], Json(doc)).into_response())
}

/// `GET /.well-known/jwks`; 404 when ID tokens are off.
pub async fn jwks(State(s): State<AppState>) -> Result<Response> {
    let issuer = s
        .id_tokens
        .as_deref()
        .ok_or_else(|| ServerError::not_found("the JWKS"))?;
    Ok(([(CACHE_CONTROL, DISCOVERY_CACHE)], Json(issuer.keys.jwks())).into_response())
}
