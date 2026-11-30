//! Metadata merges: a JSON merge patch on a job's, a task's or a spec run's
//! metadata. A running job's token may merge into its own job and tasks, and into the run that
//! created it.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::spec::{JobSpec, SpecRun};
use metor_ci_types::{Actor, Job, JobId, Metadata, TaskKey};

use super::extract::{Item, RunItem, Scope, TaskItem};
use super::objects::object_response;
use super::{ApiJson, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, with_retry};
use crate::error::{Result, ServerError};
use crate::model;

/// Authorizes an update of job `id`: the caller's rights, or its token's own job. A
/// runner's own token reaches only the jobs it owns, as for its other writes.
async fn authorize_job(s: &AppState, authed: &Authed, id: JobId) -> Result<()> {
    let current = s.pool.get::<Job>(id).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Job,
        Target {
            object_parent: current.spec.parent.map(|p| p.0),
            ..Target::object(id.0)
        },
    )?;
    match authed.actor()? {
        Actor::Runner(r) if current.spec.state.owner() != Some(r) => Err(ServerError::api(
            metor_ci_types::codes::Code::Forbidden,
            "runners change only the metadata of jobs they own",
        )),
        _ => Ok(()),
    }
}

/// `PATCH /jobs/{id}/metadata`.
pub async fn merge_job(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(patch): ApiJson<Metadata>,
) -> Result<Response> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    authorize_job(&s, &authed, id).await?;
    let job = with_retry(&s.pool, |tx| {
        let patch = patch.clone();
        async move { model::job::merge_metadata(tx, id, None, &patch).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::OK, job))
}

/// `PATCH /jobs/{id}/tasks/{key}/metadata`.
pub async fn merge_task(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(TaskItem { id, key }): Path<TaskItem>,
    ApiJson(patch): ApiJson<Metadata>,
) -> Result<Response> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    let key = TaskKey::new(&key).map_err(|_| ServerError::not_found(format!("task {key:?}")))?;
    authorize_job(&s, &authed, id).await?;
    let job = with_retry(&s.pool, |tx| {
        let (patch, key) = (patch.clone(), key.clone());
        async move { model::job::merge_metadata(tx, id, Some(&key), &patch).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::OK, job))
}

/// `PATCH /job_specs/{ref}/runs/{n}/metadata`: `update` on the spec, or the token of a job the
/// run created. The token's job is named as the request's parent only once it is known to be
/// in the run, which is what its token's rule checks.
pub async fn merge_run(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(RunItem { id: r, n }): Path<RunItem>,
    ApiJson(patch): ApiJson<Metadata>,
) -> Result<Json<SpecRun>> {
    let spec = scope.get::<JobSpec>(&s.pool, &r).await?;
    let request_parent = match authed.actor()? {
        Actor::Job(j) => {
            let job = s.pool.get::<Job>(j).await?;
            job.spec
                .spec_run
                .is_some_and(|run| run.spec == spec.id && run.number == n)
                .then_some(j.0)
        }
        _ => None,
    };
    authed.authorize(
        Operation::Update,
        ResourceKind::JobSpec,
        Target {
            object_id: Some(spec.id.0),
            object_name: Some(spec.name.clone()),
            request_parent,
            ..Target::default()
        },
    )?;
    let run = with_retry(&s.pool, |tx| {
        let patch = patch.clone();
        async move { model::spec::merge_run_metadata(tx, spec.id, n, &patch).await }
    })
    .await?;
    Ok(Json(run))
}
