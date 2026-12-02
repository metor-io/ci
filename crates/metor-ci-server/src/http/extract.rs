//! Extractors that turn axum rejections into coded API errors.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Query, RawPathParams, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use metor_ci_types::api::{ApiError, Ref, Resource};
use metor_ci_types::codes::Code;
use metor_ci_types::{Object, Project, ProjectId, Spec};
use serde::de::DeserializeOwned;
use serde_json::json;

use sqlx::PgPool;

use crate::AppState;
use crate::db::ObjectQueries;
use crate::error::ServerError;
use crate::model;

/// `Json<T>` whose rejections are `bad_request` or `payload_too_large`.
#[derive(Debug)]
pub struct ApiJson<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ServerError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ServerError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(e) => Err(json_rejection(e)),
        }
    }
}

fn json_rejection(e: JsonRejection) -> ServerError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::new(Code::PayloadTooLarge, "request body too large").into();
    }
    bad_request(e.body_text())
}

/// `Query<T>` whose rejections are `bad_request`.
#[derive(Debug)]
pub struct ApiQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ServerError> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(Self(v)),
            Err(e) => Err(query_rejection(e)),
        }
    }
}

fn query_rejection(e: QueryRejection) -> ServerError {
    bad_request(e.body_text())
}

fn bad_request(reason: String) -> ServerError {
    ApiError::new(Code::BadRequest, reason.clone())
        .with_details(json!({ "reason": reason }))
        .into()
}

/// The project a request's path names (D165): `Some` under `/projects/{project}/`, `None` on
/// the flat routes. An unknown project is a 404.
#[derive(Debug)]
pub struct Scope(pub Option<Object<Project>>);

impl FromRequestParts<AppState> for Scope {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, ServerError> {
        let params = RawPathParams::from_request_parts(parts, s)
            .await
            .map_err(|e| bad_request(e.body_text()))?;
        let Some((_, name)) = params.iter().find(|(k, _)| *k == "project") else {
            return Ok(Self(None));
        };
        let project = model::project::find_named(&s.pool, name)
            .await?
            .ok_or_else(|| ServerError::not_found(format!("project {name:?}")))?;
        Ok(Self(Some(project)))
    }
}

impl Scope {
    /// Returns the project's id, if the path names one.
    pub fn id(&self) -> Option<ProjectId> {
        self.0.as_ref().map(|p| p.id)
    }

    /// Returns the project a create or a name lookup needs. The flat routes have none, and fail
    /// with `project_required`.
    pub fn require(&self) -> Result<ProjectId, ServerError> {
        self.id().ok_or_else(|| {
            ServerError::api(
                Code::ProjectRequired,
                "this route needs a project: use /api/v1/projects/{project}/...",
            )
        })
    }

    /// Returns the `T` that the path segment `r` names. A name needs the path's project; an id
    /// must belong to it, when there is one.
    pub async fn get<T: Resource>(&self, pool: &PgPool, r: &str) -> Result<Object<T>, ServerError> {
        let r = Ref::<T>::parse(r);
        if let Ref::Name(_) = r {
            self.require()?;
        }
        pool.get_ref_in(self.id(), &r).await
    }

    /// Returns 404 unless the `T` with `id` is in the path's project. Free on the flat routes.
    pub async fn holds<T: Spec>(&self, pool: &PgPool, id: T::Id) -> Result<(), ServerError> {
        let Some(p) = self.id() else {
            return Ok(());
        };
        match pool.find::<T>(id).await? {
            Some(o) if o.project == Some(p) => Ok(()),
            _ => Err(ServerError::not_found(format!("{} {id}", T::TYPE.as_str()))),
        }
    }

    /// Narrows a list or watch filter to the path's project. On the flat routes, the filter's
    /// own `project` stays.
    pub fn narrow<R: Resource>(&self, filter: &mut R::Filter) {
        if let Some(p) = self.id() {
            R::set_project(filter, p);
        }
    }
}

/// `{id}`: one object, by id or by name.
#[derive(Debug, serde::Deserialize)]
pub struct Item {
    pub id: String,
}

/// `{id}/.../{n}`: a spec and one of its runs.
#[derive(Debug, serde::Deserialize)]
pub struct RunItem {
    pub id: String,
    pub n: u64,
}

/// `{id}/tasks/{key}`: a job and one of its tasks.
#[derive(Debug, serde::Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub key: String,
}

/// `{id}/deliveries/{delivery}`: a webhook and one of its deliveries.
#[derive(Debug, serde::Deserialize)]
pub struct DeliveryItem {
    pub id: String,
    pub delivery: i64,
}
