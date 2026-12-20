//! Submitting, previewing and re-running gates (plan 26).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{Form, GateSubmitted, Preview, SubmitGate};
use metor_ci_types::{Job, JobId};

use super::extract::{Item, Scope};
use super::objects::object_response;
use super::{ApiJson, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, with_retry};
use crate::error::Result;
use crate::model;

/// The gate in the path, if the caller may submit it: `submit` on `job`, by the gate's name
/// (D287). Users and admins have it by default, and job tokens don't.
async fn submittable(s: &AppState, authed: &Authed, scope: &Scope, id: &str) -> Result<JobId> {
    let id = job_id(id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    let job = s.pool.get::<Job>(id).await?;
    authed.authorize(
        Operation::Submit,
        ResourceKind::Job,
        Target {
            object_id: Some(id.0),
            object_name: Some(job.name),
            ..Target::default()
        },
    )?;
    Ok(id)
}

/// `POST /jobs/{id}/submit`.
pub async fn submit(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(body): ApiJson<SubmitGate>,
) -> Result<(StatusCode, Json<GateSubmitted>)> {
    let id = submittable(&s, &authed, &scope, &id).await?;
    let by = authed.principal();
    let submitted = with_retry(&s.pool, |tx| {
        let (args, by) = (body.args.clone(), by.clone());
        async move { model::gate::submit(tx, id, args, by).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(submitted)))
}

/// `POST /jobs/{id}/preview`: needs the same right as submitting.
pub async fn preview(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(body): ApiJson<SubmitGate>,
) -> Result<Json<Preview>> {
    let id = submittable(&s, &authed, &scope, &id).await?;
    let stale = s.cfg.stale_after();
    Ok(Json(
        model::gate::preview(&s.pool, id, body.args, stale).await?,
    ))
}

/// `POST /jobs/{id}/form`: what the gate asks for with the arguments so far (D300). Needs the
/// same right as submitting.
pub async fn form(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(body): ApiJson<SubmitGate>,
) -> Result<Json<Form>> {
    let id = submittable(&s, &authed, &scope, &id).await?;
    Ok(Json(model::gate::form(&s.pool, id, body.args).await?))
}

/// `POST /jobs/{id}/rerun`: needs the same right as submitting.
pub async fn rerun(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let id = submittable(&s, &authed, &scope, &id).await?;
    let by = authed.principal();
    let job = with_retry(&s.pool, |tx| {
        let by = by.clone();
        async move { model::gate::rerun(tx, id, by).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::CREATED, job))
}
