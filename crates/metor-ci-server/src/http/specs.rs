//! JobSpecs: CRUD, runs, re-runs, revisions and the check endpoint.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{
    CheckSpec, CreateJobSpec, Form, JobSpecFilter, PageParams, Preview, Put, RerunParams,
    RunCancelled, RunCreated, RunPage, RunSpec, SpecChecked, SpecRevisionList, SpecRunList,
};
use metor_ci_types::codes::Code;
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRun};
use metor_ci_types::validate::MAX_PROGRAM;
use metor_ci_types::{Actor, Job, Object};

use super::extract::{Item, RunItem, Scope};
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

async fn spec(s: &AppState, scope: &Scope, r: &str) -> Result<Object<JobSpec>> {
    scope.get::<JobSpec>(&s.pool, r).await
}

pub async fn list_specs(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(mut filter): ApiQuery<JobSpecFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::default())?;
    scope.narrow::<JobSpec>(&mut filter);
    let list = model::list::job_specs(&s.pool, &filter, &page, s.hub.head()).await?;
    Ok(list_response(&s, list))
}

pub async fn create_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiJson(req): ApiJson<CreateJobSpec>,
) -> Result<Response> {
    let project = scope.require()?;
    authed.authorize(
        Operation::Create,
        ResourceKind::JobSpec,
        Target {
            object_name: Some(req.name.clone()),
            ..Target::default()
        },
    )?;
    too_big(&req.program)?;
    let described =
        model::gate::describe_spec(&mut *s.pool.acquire().await?, project, &req.program).await?;
    let spec = model::spec::create(
        Tx::begin(&s.pool).await?,
        project,
        req,
        described,
        authed.principal(),
    )
    .await?;
    Ok(object_response(&s, StatusCode::CREATED, spec))
}

pub async fn get_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
) -> Result<Response> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::named(&spec))?;
    Ok(object_response(&s, StatusCode::OK, spec))
}

pub async fn put_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<JobSpec>>,
) -> Result<Response> {
    let current = spec(&s, &scope, &r).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::JobSpec,
        Target::named(&current),
    )?;
    let actor = authed.actor_for(
        Operation::Update,
        ResourceKind::JobSpec,
        Some(&current.name),
    )?;
    too_big(&put.spec.program)?;
    let described = if put.spec.program != current.spec.program {
        let project = current
            .project
            .ok_or_else(|| ServerError::api(Code::Internal, "spec has no project"))?;
        let mut conn = s.pool.acquire().await?;
        Some(model::gate::describe_spec(&mut conn, project, &put.spec.program).await?)
    } else {
        None
    };
    let by = authed.principal();
    let updated = with_retry(&s.pool, |tx| {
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
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = spec(&s, &scope, &r).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::JobSpec,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| model::spec::delete(tx, current.id, expected))
        .await
        .map_err(|e| e.with_derived_current::<JobSpec>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Who is running a spec: a job token's runs create their jobs under its job.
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

/// `POST /job_specs/{ref}/runs`: needs the `run` right on the spec, not `create job`.
pub async fn run_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiJson(body): ApiJson<RunSpec>,
) -> Result<(StatusCode, Json<RunCreated>)> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, Target::named(&spec))?;
    let origin = origin(&authed)?;
    let created = with_retry(&s.pool, |tx| {
        let (args, origin) = (body.args.clone(), origin.clone());
        async move { model::spec::run(tx, spec.id, args, origin).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `POST /job_specs/{ref}/preview`: the jobs a run would create and where each would stand in
/// line (D295). Needs the `run` right, as running does.
pub async fn preview_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiJson(body): ApiJson<RunSpec>,
) -> Result<Json<Preview>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, Target::named(&spec))?;
    let origin = origin(&authed)?;
    let stale = s.cfg.stale_after();
    Ok(Json(
        model::spec::preview(&s.pool, spec.id, body.args, &origin, stale).await?,
    ))
}

/// `POST /job_specs/{ref}/form`: what the spec asks for with the arguments so far (D300). Needs
/// the `run` right, as running does.
pub async fn form_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiJson(body): ApiJson<RunSpec>,
) -> Result<Json<Form>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, Target::named(&spec))?;
    Ok(Json(model::spec::form(&s.pool, spec.id, body.args).await?))
}

/// `POST /job_specs/{ref}/runs/{n}/rerun[?latest=true]`.
pub async fn rerun_spec(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(RunItem { id: r, n }): Path<RunItem>,
    ApiQuery(q): ApiQuery<RerunParams>,
) -> Result<(StatusCode, Json<RunCreated>)> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Run, ResourceKind::JobSpec, Target::named(&spec))?;
    let origin = origin(&authed)?;
    let created = with_retry(&s.pool, |tx| {
        let origin = origin.clone();
        async move { model::spec::rerun(tx, spec.id, n, q.latest, origin).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `POST /job_specs/{ref}/runs/{n}/cancel` (D179). Cancelling is an update of jobs, as for a
/// single job; a job token may cancel the run its own job belongs to.
pub async fn cancel_run(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(RunItem { id: r, n }): Path<RunItem>,
) -> Result<Json<RunCancelled>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::named(&spec))?;
    let object_id = match authed.actor()? {
        Actor::Job(j) => {
            let job = s.pool.get::<Job>(j).await?;
            job.spec
                .spec_run
                .is_some_and(|run| run.spec == spec.id && run.number == n)
                .then_some(j.0)
        }
        // A runner's own token may update jobs it owns, not cancel whole runs.
        Actor::Runner(_) => {
            return Err(ServerError::api(
                Code::Forbidden,
                "runners cancel runs only through a job token",
            ));
        }
        _ => None,
    };
    authed.authorize(
        Operation::Update,
        ResourceKind::Job,
        Target {
            object_id,
            ..Target::default()
        },
    )?;
    let cancelled = with_retry(&s.pool, |tx| model::spec::cancel_run(tx, spec.id, n)).await?;
    Ok(Json(cancelled))
}

pub async fn list_runs(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiQuery(page): ApiQuery<RunPage>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Result<Json<SpecRunList>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::named(&spec))?;
    let limit = page.limit.unwrap_or(50).clamp(1, 500);
    let meta = metor_ci_types::metadata::MetaFilter::from_query(raw.as_deref().unwrap_or(""));
    Ok(Json(
        model::spec::runs(&s.pool, spec.id, page.before, &meta, limit).await?,
    ))
}

pub async fn get_run(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(RunItem { id: r, n }): Path<RunItem>,
) -> Result<Json<SpecRun>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::named(&spec))?;
    Ok(Json(model::spec::get_run(&s.pool, spec.id, n).await?))
}

pub async fn list_revisions(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
) -> Result<Json<SpecRevisionList>> {
    let spec = spec(&s, &scope, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::JobSpec, Target::named(&spec))?;
    Ok(Json(SpecRevisionList {
        items: model::spec::revisions(&s.pool, spec.id).await?,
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
