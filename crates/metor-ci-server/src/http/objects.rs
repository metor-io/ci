//! CRUD handlers for jobs and runners (plan 02 §5).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::{ETAG, IF_MATCH, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::headers::{X_METOR_SEQ, etag, parse_if_match};
use metor_ci_types::api::routes::{PREFIX, item_path};
use metor_ci_types::api::{
    ApiError, CreateJob, CreateRunner, JobFilter, ListResponse, PageParams, Put, Ref, Resource,
    RunnerFilter,
};
use metor_ci_types::codes::Code;
use metor_ci_types::{Job, JobId, Object, Runner, Spec};
use serde::Deserialize;

use super::{ApiJson, ApiQuery};
use crate::auth::{Authed, Target};
use crate::db::tx::with_retry;
use crate::error::ServerError;
use crate::model;
use crate::state::AppState;

type Result<T, E = ServerError> = std::result::Result<T, E>;

#[derive(Deserialize, Default)]
pub struct DeleteParams {
    #[serde(default)]
    version: Option<i64>,
}

fn object_response<T: Resource>(s: &AppState, status: StatusCode, obj: Object<T>) -> Response
where
    Ref<T>: From<T::Id>,
{
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&etag(obj.version)) {
        headers.insert(ETAG, v);
    }
    if status == StatusCode::CREATED
        && let Ok(v) =
            HeaderValue::from_str(&format!("{PREFIX}{}", item_path::<T>(&Ref::from(obj.id))))
    {
        headers.insert(LOCATION, v);
    }
    (status, headers, Json(obj.with_derived(&s.derive_ctx()))).into_response()
}

fn list_response<T: Spec>(s: &AppState, mut list: ListResponse<Object<T>>) -> Response {
    let ctx = s.derive_ctx();
    list.items = list
        .items
        .into_iter()
        .map(|o| o.with_derived(&ctx))
        .collect();
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&list.as_of.to_string()) {
        headers.insert(X_METOR_SEQ, v);
    }
    (headers, Json(list)).into_response()
}

/// D33: the body version is required; `If-Match`, if sent, must equal it; the body id must match.
fn check_put<T: Spec>(headers: &HeaderMap, put: &Put<T>, path_id: Option<T::Id>) -> Result<()> {
    let Some(version) = put.version else {
        return Err(ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version in the body",
        ));
    };
    if let Some(h) = headers.get(IF_MATCH) {
        let v = parse_if_match(h.to_str().unwrap_or_default())?;
        if v != version {
            return Err(ApiError::new(
                Code::IfMatchMismatch,
                format!("If-Match {v} != body version {version}"),
            )
            .into());
        }
    }
    if let (Some(body), Some(path)) = (put.id, path_id)
        && body != path
    {
        let msg = format!("body id {body} != path id {path}");
        return Err(ApiError::new(Code::BadRequest, msg.clone())
            .with_details(serde_json::json!({ "reason": msg }))
            .into());
    }
    Ok(())
}

fn job_id(raw: &str) -> Result<JobId> {
    match Ref::<Job>::parse(raw) {
        Ref::Id(id) => Ok(id),
        Ref::Name(_) => Err(ServerError::not_found(format!("job {raw:?}"))),
    }
}

// ---------- jobs ----------

pub async fn list_jobs(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<JobFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Job, Target::default())?;
    let as_of = s.hub.head();
    Ok(list_response(
        &s,
        model::list::jobs(&s.db, &filter, &page, as_of).await?,
    ))
}

pub async fn create_job(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateJob>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::Job,
        Target {
            request_parent: req.parent.map(|p| p.0),
            ..Default::default()
        },
    )?;
    let actor = authed.actor()?;
    let job = with_retry(&s.db, |tx| {
        let req = req.clone();
        async move { model::job::create(tx, &actor, req).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::CREATED, job))
}

pub async fn get_job(
    State(s): State<AppState>,
    authed: Authed,
    Path(id): Path<String>,
) -> Result<Response> {
    let id = job_id(&id)?;
    authed.authorize(
        Operation::Read,
        ResourceKind::Job,
        Target {
            object_id: Some(id.0),
            ..Default::default()
        },
    )?;
    Ok(object_response(
        &s,
        StatusCode::OK,
        model::job::get(&s.db, id).await?,
    ))
}

pub async fn put_job(
    State(s): State<AppState>,
    authed: Authed,
    Path(id): Path<String>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Job>>,
) -> Result<Response> {
    let id = job_id(&id)?;
    check_put(&headers, &put, Some(id))?;
    let current = model::job::get(&s.db, id).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Job,
        Target {
            object_id: Some(id.0),
            object_parent: current.spec.parent.map(|p| p.0),
            ..Default::default()
        },
    )?;
    let actor = authed.actor()?;
    let job = with_retry(&s.db, |tx| {
        let put = put.clone();
        async move { model::job::update(tx, &actor, id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Job>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, job))
}

pub async fn delete_job(
    State(s): State<AppState>,
    authed: Authed,
    Path(id): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let id = job_id(&id)?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Job,
        Target {
            object_id: Some(id.0),
            ..Default::default()
        },
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.db, |tx| model::job::delete(tx, id, expected))
        .await
        .map_err(|e| e.with_derived_current::<Job>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

fn expected_version(headers: &HeaderMap, query: Option<i64>) -> Result<Option<i64>> {
    let header = headers
        .get(IF_MATCH)
        .map(|h| parse_if_match(h.to_str().unwrap_or_default()))
        .transpose()?;
    match (header, query) {
        (Some(h), Some(q)) if h != q => {
            Err(ApiError::new(Code::IfMatchMismatch, "If-Match and ?version= disagree").into())
        }
        (h, q) => Ok(h.or(q)),
    }
}

// ---------- runners ----------

pub async fn list_runners(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<RunnerFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Runner, Target::default())?;
    let as_of = s.hub.head();
    let list =
        model::list::runners(&s.db, &filter, &page, as_of, s.cfg.runner_stale_after_secs).await?;
    Ok(list_response(&s, list))
}

pub async fn create_runner(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateRunner>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::Runner,
        Target {
            object_name: Some(req.name.clone()),
            ..Default::default()
        },
    )?;
    let creator = authed.runner_creator();
    let runner =
        model::runner::create(crate::db::tx::MutationTx::begin(&s.db).await?, creator, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, runner))
}

pub async fn get_runner(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let r = Ref::<Runner>::parse(&r);
    let runner = model::runner::get(&s.db, &r).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::Runner,
        Target {
            object_id: Some(runner.id.0),
            object_name: Some(runner.name.clone()),
            ..Default::default()
        },
    )?;
    Ok(object_response(&s, StatusCode::OK, runner))
}

pub async fn put_runner(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Runner>>,
) -> Result<Response> {
    let r = Ref::<Runner>::parse(&r);
    let current = model::runner::get(&s.db, &r).await?;
    check_put(&headers, &put, Some(current.id))?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Runner,
        Target {
            object_id: Some(current.id.0),
            object_name: Some(current.name.clone()),
            ..Default::default()
        },
    )?;
    let actor = authed.actor()?;
    let id = Ref::Id(current.id);
    let runner = with_retry(&s.db, |tx| {
        let (put, id) = (put.clone(), id.clone());
        async move { model::runner::update(tx, &actor, &id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Runner>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, runner))
}

pub async fn delete_runner(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let r = Ref::<Runner>::parse(&r);
    let current = model::runner::get(&s.db, &r).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Runner,
        Target {
            object_id: Some(current.id.0),
            object_name: Some(current.name.clone()),
            ..Default::default()
        },
    )?;
    let expected = expected_version(&headers, q.version)?;
    let id = Ref::Id(current.id);
    with_retry(&s.db, |tx| {
        let id = id.clone();
        async move { model::runner::delete(tx, &id, expected).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Runner>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}
