//! JobSpecs (plan 14 §2–§3): CRUD, runs, re-runs, revisions and the check endpoint.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{
    CheckSpec, CreateJobSpec, JobSpecFilter, PageParams, Put, Ref, RerunParams, RunCreated,
    RunPage, RunSpec, SpecChecked, SpecRevisionList, SpecRunList,
};
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRun};
use metor_ci_types::validate::MAX_PROGRAM;
use metor_ci_types::{Actor, Object};

use super::objects::{DeleteParams, check_put, expected_version, list_response, object_response};
use super::{ApiJson, ApiQuery};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, Tx, with_retry};
use crate::error::{Result, ServerError};
use crate::model;
use crate::model::spec::RunOrigin;

/// Refuses a program too large to evaluate, before evaluating it.
fn too_big(program: &str) -> Result<()> {
    if program.len() <= MAX_PROGRAM {
        return Ok(());
    }
    Err(ServerError::api(
        metor_ci_types::codes::Code::SpecInvalid,
        format!("programs are at most {} KiB", MAX_PROGRAM >> 10),
    ))
}

fn target(o: &Object<JobSpec>) -> Target {
    Target {
        object_id: Some(o.id.0),
        object_name: Some(o.name.clone()),
        ..Target::default()
    }
}

async fn spec(s: &AppState, r: &str) -> Result<Object<JobSpec>> {
    s.db.get_ref(&Ref::<JobSpec>::parse(r)).await
}

pub async fn list_specs(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<JobSpecFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::default())?;
    let list = model::list::job_specs(&s.db, &filter, &page, s.hub.head()).await?;
    Ok(list_response(&s, list))
}

pub async fn create_spec(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateJobSpec>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::JobSpec,
        Target {
            object_name: Some(req.name.clone()),
            ..Target::default()
        },
    )?;
    too_big(&req.program)?;
    let described = model::spec::describe(&req.program).await?;
    let spec =
        model::spec::create(Tx::begin(&s.db).await?, req, described, authed.principal()).await?;
    Ok(object_response(&s, StatusCode::CREATED, spec))
}

pub async fn get_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, target(&spec))?;
    Ok(object_response(&s, StatusCode::OK, spec))
}

pub async fn put_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<JobSpec>>,
) -> Result<Response> {
    let current = spec(&s, &r).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(Operation::Update, ResourceKind::JobSpec, target(&current))?;
    let actor = authed.actor()?;
    too_big(&put.spec.program)?;
    let described = if put.spec.program != current.spec.program {
        Some(model::spec::describe(&put.spec.program).await?)
    } else {
        None
    };
    let by = authed.principal();
    let updated = with_retry(&s.db, |tx| {
        let (put, described, by) = (put.clone(), described.clone(), by.clone());
        async move { model::spec::update(tx, &actor, current.id, put, described, by).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<JobSpec>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, updated))
}

pub async fn delete_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = spec(&s, &r).await?;
    authed.authorize(Operation::Delete, ResourceKind::JobSpec, target(&current))?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.db, |tx| model::spec::delete(tx, current.id, expected))
        .await
        .map_err(|e| e.with_derived_current::<JobSpec>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Who is running a spec: a job token's runs create their jobs under its job (D137).
fn origin(authed: &Authed) -> Result<RunOrigin> {
    let trigger = match authed.actor()? {
        Actor::Job(job_id) => RunTrigger::Job { job_id },
        _ => RunTrigger::Manual,
    };
    Ok(RunOrigin {
        trigger,
        created_by: Some(authed.principal()),
    })
}

/// `POST /job_specs/{ref}/runs`: needs the `run` right on the spec, not `create job` (D137).
pub async fn run_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiJson(body): ApiJson<RunSpec>,
) -> Result<(StatusCode, Json<RunCreated>)> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, target(&spec))?;
    let origin = origin(&authed)?;
    let created = with_retry(&s.db, |tx| {
        let (args, origin) = (body.args.clone(), origin.clone());
        async move { model::spec::run(tx, spec.id, args, origin).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `POST /job_specs/{ref}/runs/{n}/rerun[?latest=true]` (D135).
pub async fn rerun_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path((r, n)): Path<(String, u64)>,
    ApiQuery(q): ApiQuery<RerunParams>,
) -> Result<(StatusCode, Json<RunCreated>)> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, target(&spec))?;
    let origin = origin(&authed)?;
    let created = with_retry(&s.db, |tx| {
        let origin = origin.clone();
        async move { model::spec::rerun(tx, spec.id, n, q.latest, origin).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn list_runs(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(page): ApiQuery<RunPage>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Result<Json<SpecRunList>> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, target(&spec))?;
    let limit = page.limit.unwrap_or(50).clamp(1, 500);
    let meta = metor_ci_types::metadata::MetaFilter::from_query(raw.as_deref().unwrap_or(""));
    Ok(Json(
        model::spec::runs(&s.db, spec.id, page.before, &meta, limit).await?,
    ))
}

pub async fn get_run(
    State(s): State<AppState>,
    authed: Authed,
    Path((r, n)): Path<(String, u64)>,
) -> Result<Json<SpecRun>> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, target(&spec))?;
    Ok(Json(model::spec::get_run(&s.db, spec.id, n).await?))
}

pub async fn list_revisions(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Json<SpecRevisionList>> {
    let spec = spec(&s, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, target(&spec))?;
    Ok(Json(SpecRevisionList {
        items: model::spec::revisions(&s.db, spec.id).await?,
    }))
}

/// `POST /job_specs/check`: evaluates a program without saving it. Anyone who may read specs
/// may check one; nothing is created.
pub async fn check_spec(
    State(_s): State<AppState>,
    authed: Authed,
    ApiJson(body): ApiJson<CheckSpec>,
) -> Result<Json<SpecChecked>> {
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::default())?;
    too_big(&body.program)?;
    Ok(Json(model::spec::check(body.program, body.args).await?))
}
