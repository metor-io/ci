//! Project CRUD (plan 17 §1, §5). Anyone who can read may list projects; only admins change
//! them, since rights never reach projects (D161).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::{CreateProject, PageParams, ProjectFilter, Put, Ref};
use metor_ci_types::{Object, Project};

use super::objects::{DeleteParams, check_put, expected_version, list_response, object_response};
use super::{ApiJson, ApiQuery};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, Tx, with_retry};
use crate::error::Result;
use crate::model;

async fn project(s: &AppState, r: &str) -> Result<Object<Project>> {
    s.pool.get_ref(&Ref::<Project>::parse(r)).await
}

pub async fn list_projects(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<ProjectFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Project, Target::default())?;
    let list = model::list::projects(&s.pool, &filter, &page, s.hub.head()).await?;
    Ok(list_response(&s, list))
}

/// A single insert, like queues: a lost name race is 409, not retried.
pub async fn create_project(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateProject>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::Project,
        Target {
            object_name: Some(req.name.clone()),
            ..Target::default()
        },
    )?;
    let project = model::project::create(Tx::begin(&s.pool).await?, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, project))
}

pub async fn get_project(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let p = project(&s, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::Project, Target::named(&p))?;
    Ok(object_response(&s, StatusCode::OK, p))
}

pub async fn put_project(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Project>>,
) -> Result<Response> {
    let current = project(&s, &r).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Project,
        Target::named(&current),
    )?;
    let updated = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::project::update(tx, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Project>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, updated))
}

pub async fn delete_project(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = project(&s, &r).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Project,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| {
        model::project::delete(tx, current.id, expected)
    })
    .await
    .map_err(|e| e.with_derived_current::<Project>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}
