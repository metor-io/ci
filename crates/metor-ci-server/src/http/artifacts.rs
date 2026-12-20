//! `/artifacts`: create, read, upload, complete, link, update and delete (plan 20).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{
    ArtifactFilter, CreateArtifact, NewArtifact, PageParams, Put, Ref, RunAction,
};
use metor_ci_types::validate::validate_artifact_create;
use metor_ci_types::{Artifact, ArtifactId, ArtifactKindName, Job, Object};

use super::ApiJson;
use super::ApiQuery;
use super::extract::{Item, Scope};
use super::objects::{DeleteParams, check_put, expected_version, list_response, object_response};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, Tx, with_retry};
use crate::error::{Result, ServerError};
use crate::model;
use crate::model::artifact::Created;
use crate::store::Audience;

/// The artifact id in a path segment. Artifacts have no unique names, so anything but digits
/// is a 404.
fn artifact_id(segment: &str) -> Result<ArtifactId> {
    match Ref::<Artifact>::parse(segment) {
        Ref::Id(id) => Ok(id),
        Ref::Name(_) => Err(ServerError::not_found(format!("artifact {segment:?}"))),
    }
}

/// The artifact a path names, which must be in the path's project.
async fn load(s: &AppState, scope: &Scope, segment: &str) -> Result<Object<Artifact>> {
    let id = artifact_id(segment)?;
    scope.holds::<Artifact>(&s.pool, id).await?;
    s.pool.get::<Artifact>(id).await
}

/// Runner and job tokens get URLs for `runner_endpoint`, everyone else for
/// `public_endpoint`.
fn audience(authed: &Authed) -> Audience {
    match authed.role() {
        metor_ci_auth::Role::Runner => Audience::Runner,
        _ => Audience::Public,
    }
}

/// Writes go to the artifact's job: a job token may write only its own job's (plan 20 §3).
fn on_job(job: metor_ci_types::JobId) -> Target {
    Target {
        object_parent: Some(job.0),
        ..Target::default()
    }
}

pub async fn list_artifacts(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(mut filter): ApiQuery<ArtifactFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Artifact, Target::default())?;
    scope.narrow::<Artifact>(&mut filter);
    filter.check()?;
    let as_of = s.hub.head();
    let list = model::list::artifacts(&s.pool, &filter, &page, as_of).await?;
    Ok(list_response(&s, list))
}

/// `201` with a new artifact, or `200` with the annotation it replaced.
pub async fn create_artifact(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiJson(req): ApiJson<CreateArtifact>,
) -> Result<Response> {
    authed.authorize(Operation::Create, ResourceKind::Artifact, on_job(req.job))?;
    scope.holds::<Job>(&s.pool, req.job).await?;
    // An action's program is checked like a saved spec's, and its inputs recorded (D188).
    let inputs = match &req.kind {
        NewArtifact::Action { program, .. } => {
            validate_artifact_create(&req)?;
            let program = metor_ci_starlark::Program::new(program);
            model::spec::blocking(move || program.describe())
                .await?
                .inputs
        }
        _ => Vec::new(),
    };
    let store = s.artifacts.clone();
    let created = with_retry(&s.pool, |tx| {
        let (req, inputs) = (req.clone(), inputs.clone());
        let store = store.clone();
        async move { model::artifact::create(tx, store.as_deref(), req, inputs).await }
    })
    .await?;
    Ok(match created {
        Created::New(o) => object_response(&s, StatusCode::CREATED, o),
        Created::Replaced(o) => object_response(&s, StatusCode::OK, o),
    })
}

pub async fn get_artifact(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let obj = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::Artifact,
        Target::object(obj.id.0),
    )?;
    Ok(object_response(&s, StatusCode::OK, obj))
}

/// `GET /artifacts/{id}/watch`: one artifact's events. The job page follows the action that
/// made its job this way.
pub async fn watch_artifact(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiQuery(q): ApiQuery<metor_ci_types::api::WatchParams>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> Result<Response> {
    let obj = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::Artifact,
        Target::object(obj.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(
            crate::hub::WatchFilter::all::<Artifact>(Some(obj.id.0)),
            q.since,
        )
        .await?;
    Ok(super::watch::upgrade(ws, &s, sub.into_inner()))
}

/// Replaces an annotation's style and body.
pub async fn put_artifact(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Artifact>>,
) -> Result<Response> {
    let current = load(&s, &scope, &id).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Artifact,
        on_job(current.spec.job),
    )?;
    let obj = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::artifact::update(tx, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Artifact>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, obj))
}

/// Admins, or whoever may delete the artifact's job. An annotation may also be removed by
/// whoever may update its job's artifacts, so a task can take back its own card (D187).
pub async fn delete_artifact(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = load(&s, &scope, &id).await?;
    let as_job = authed.authorize(
        Operation::Delete,
        ResourceKind::Job,
        Target::object(current.spec.job.0),
    );
    if as_job.is_err() && current.spec.kind_name() == ArtifactKindName::Annotation {
        authed.authorize(
            Operation::Update,
            ResourceKind::Artifact,
            on_job(current.spec.job),
        )?;
    } else {
        as_job?;
    }
    let expected = expected_version(&headers, q.version)?;
    let tx = Tx::begin(&s.pool).await?;
    model::artifact::delete(tx, current.id, expected)
        .await
        .map_err(|e| e.with_derived_current::<Artifact>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /artifacts/{id}/upload`: where to `PUT` the bytes.
pub async fn upload_url(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let current = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Artifact,
        on_job(current.spec.job),
    )?;
    let url = model::artifact::upload_url(
        &s.pool,
        s.artifacts.as_deref(),
        audience(&authed),
        current.id,
    )
    .await?;
    Ok(Json(url).into_response())
}

/// `POST /artifacts/{id}/complete`: checks the upload and marks the artifact ready.
pub async fn complete(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let current = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Artifact,
        on_job(current.spec.job),
    )?;
    let obj = model::artifact::complete(&s.pool, s.artifacts.as_deref(), current.id).await?;
    Ok(object_response(&s, StatusCode::OK, obj))
}

/// `POST /artifacts/{id}/link`: a presigned download URL (D191).
pub async fn link(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let current = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::Artifact,
        Target::object(current.id.0),
    )?;
    let link = model::artifact::link(
        &s.pool,
        s.artifacts.as_deref(),
        audience(&authed),
        current.id,
    )
    .await?;
    Ok(Json(link).into_response())
}

/// `POST /artifacts/{id}/run`: runs an action (D188). Needs `run` on `artifact` for its label
/// (D189), which users and admins have by default and job tokens don't.
pub async fn run_action(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiJson(req): ApiJson<RunAction>,
) -> Result<Response> {
    let current = load(&s, &scope, &id).await?;
    authed.authorize(
        Operation::Run,
        ResourceKind::Artifact,
        Target {
            object_id: Some(current.id.0),
            object_name: Some(current.spec.name().to_owned()),
            ..Target::default()
        },
    )?;
    let created_by = authed.principal();
    let ran = with_retry(&s.pool, |tx| {
        let (args, by) = (req.args.clone(), created_by.clone());
        async move { model::artifact::run(tx, current.id, args, by).await }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ran)).into_response())
}
