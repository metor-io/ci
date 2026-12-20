//! CRUD handlers for jobs, runners, queues, and webhooks.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::{ETAG, IF_MATCH, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::headers::{X_METOR_SEQ, etag, parse_if_match};
use metor_ci_types::api::routes::{PREFIX, item_path};
use metor_ci_types::api::{
    ApiError, CreateJob, CreateQueue, CreateRunner, CreateWebhook, Delivery, DeliveryList,
    JobFamily, JobFilter, ListResponse, PageParams, Put, QueueFilter, Ref, Resource, RunnerFilter,
    SetSecret, WebhookFilter,
};
use metor_ci_types::codes::Code;
use metor_ci_types::{DeliveryId, Job, Object, Queue, Runner, Spec, Webhook};
use serde::Deserialize;

use super::extract::{DeliveryItem, Item, Scope};
use super::{ApiJson, ApiQuery, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, Tx, with_retry};
use crate::error::{Result, ServerError};
use crate::model;
use crate::model::job::{Created, Origin};

#[derive(Deserialize, Default)]
pub struct DeleteParams {
    #[serde(default)]
    pub(super) version: Option<i64>,
}

/// The object with `derived` stamped, an `ETag`, and a `Location` on 201.
pub(super) fn object_response<T: Resource>(
    s: &AppState,
    status: StatusCode,
    obj: Object<T>,
) -> Response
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

/// The page with `derived` stamped on every item and `as_of` in `X-Metor-Seq`.
pub(super) fn list_response<T: Spec>(s: &AppState, mut list: ListResponse<Object<T>>) -> Response {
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

/// The body version is required; `If-Match`, if sent, must equal it; the body id must match.
pub(super) fn check_put<T: Spec>(headers: &HeaderMap, put: &Put<T>, path_id: T::Id) -> Result<()> {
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
    if let Some(body) = put.id
        && body != path_id
    {
        let msg = format!("body id {body} != path id {path_id}");
        return Err(ApiError::new(Code::BadRequest, msg.clone())
            .with_details(serde_json::json!({ "reason": msg }))
            .into());
    }
    Ok(())
}

/// The version a DELETE is conditional on: `If-Match`, `?version=`, or neither. Both, if sent,
/// must agree.
pub(super) fn expected_version(headers: &HeaderMap, query: Option<i64>) -> Result<Option<i64>> {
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

// ---------- jobs ----------

pub async fn list_jobs(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(mut filter): ApiQuery<JobFilter>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Job, Target::default())?;
    scope.narrow::<Job>(&mut filter);
    filter.meta = metor_ci_types::metadata::MetaFilter::from_query(raw.as_deref().unwrap_or(""));
    filter.check()?;
    let as_of = s.hub.head();
    let list = model::list::jobs(&s.pool, &filter, &page, as_of).await?;
    Ok(list_response(&s, list))
}

pub async fn create_job(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiJson(req): ApiJson<CreateJob>,
) -> Result<Response> {
    let project = scope.require()?;
    authed.authorize(
        Operation::Create,
        ResourceKind::Job,
        Target {
            request_parent: req.parent.map(|p| p.0),
            ..Default::default()
        },
    )?;
    let actor = authed.actor()?;
    let origin = Origin {
        trigger: None,
        created_by: Some(authed.principal()),
        spec_run: None,
        gate: None,
    };
    let created = with_retry(&s.pool, |tx| {
        let (req, origin) = (req.clone(), origin.clone());
        async move { model::job::create_with(tx, project, &actor, req, origin).await }
    })
    .await?;
    Ok(match created {
        Created::Job(job) => object_response(&s, StatusCode::CREATED, *job),
        Created::Enqueued(e) => (StatusCode::ACCEPTED, Json(e)).into_response(),
    })
}

pub async fn get_job(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Response> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    authed.authorize(Operation::Read, ResourceKind::Job, Target::object(id.0))?;
    let job = s.pool.get::<Job>(id).await?;
    Ok(object_response(&s, StatusCode::OK, job))
}

/// `GET /jobs/{id}/family`.
pub async fn job_family(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
) -> Result<Json<JobFamily>> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    authed.authorize(Operation::Read, ResourceKind::Job, Target::object(id.0))?;
    let as_of = s.hub.head();
    let ctx = s.derive_ctx();
    let mut family = model::family::family(&s.pool, id, as_of).await?;
    family.jobs = family
        .jobs
        .into_iter()
        .map(|j| j.with_derived(&ctx))
        .collect();
    Ok(Json(family))
}

pub async fn put_job(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Job>>,
) -> Result<Response> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    check_put(&headers, &put, id)?;
    let current = s.pool.get::<Job>(id).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Job,
        Target {
            object_parent: current.spec.parent.map(|p| p.0),
            ..Target::object(id.0)
        },
    )?;
    let actor = authed.actor()?;
    let job = with_retry(&s.pool, |tx| {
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
    scope: Scope,
    Path(Item { id }): Path<Item>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let id = job_id(&id)?;
    scope.holds::<Job>(&s.pool, id).await?;
    authed.authorize(Operation::Delete, ResourceKind::Job, Target::object(id.0))?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| model::job::delete(tx, id, expected))
        .await
        .map_err(|e| e.with_derived_current::<Job>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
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
    let list = model::list::runners(
        &s.pool,
        &filter,
        &page,
        as_of,
        s.cfg.runner_stale_after_secs,
    )
    .await?;
    Ok(list_response(&s, list))
}

/// Registration is a single insert without a retry loop: a lost unique-index race is answered
/// with 409 `already_exists`, not retried.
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
    let tx = Tx::begin(&s.pool).await?;
    let runner = model::runner::create(tx, creator, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, runner))
}

pub async fn get_runner(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let runner = model::runner::get(&s.pool, &Ref::<Runner>::parse(&r)).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::Runner,
        Target::named(&runner),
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
    let current = model::runner::get(&s.pool, &Ref::<Runner>::parse(&r)).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Runner,
        Target::named(&current),
    )?;
    let actor = authed.actor_for(Operation::Update, ResourceKind::Runner, Some(&current.name))?;
    let id = Ref::Id(current.id);
    let runner = with_retry(&s.pool, |tx| {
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
    let current = model::runner::get(&s.pool, &Ref::<Runner>::parse(&r)).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Runner,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    let id = Ref::Id(current.id);
    with_retry(&s.pool, |tx| {
        let id = id.clone();
        async move { model::runner::delete(tx, &id, expected).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Runner>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- queues ----------

pub async fn list_queues(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(mut filter): ApiQuery<QueueFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Queue, Target::default())?;
    scope.narrow::<Queue>(&mut filter);
    let as_of = s.hub.head();
    let list = model::list::queues(&s.pool, &filter, &page, as_of).await?;
    Ok(list_response(&s, list))
}

/// Like runner registration, a single insert: a lost name race is 409, not retried.
pub async fn create_queue(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiJson(req): ApiJson<CreateQueue>,
) -> Result<Response> {
    let project = scope.require()?;
    authed.authorize(
        Operation::Create,
        ResourceKind::Queue,
        Target {
            object_name: Some(req.name.clone()),
            ..Default::default()
        },
    )?;
    let tx = Tx::begin(&s.pool).await?;
    let queue = model::queue::create(tx, project, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, queue))
}

pub async fn get_queue(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
) -> Result<Response> {
    let queue = scope.get::<Queue>(&s.pool, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::Queue, Target::named(&queue))?;
    Ok(object_response(&s, StatusCode::OK, queue))
}

pub async fn put_queue(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Queue>>,
) -> Result<Response> {
    let current = scope.get::<Queue>(&s.pool, &r).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Queue,
        Target::named(&current),
    )?;
    let actor = authed.actor_for(Operation::Update, ResourceKind::Queue, Some(&current.name))?;
    let queue = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::queue::update(tx, &actor, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Queue>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, queue))
}

pub async fn delete_queue(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = scope.get::<Queue>(&s.pool, &r).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Queue,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| model::queue::delete(tx, current.id, expected))
        .await
        .map_err(|e| e.with_derived_current::<Queue>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- webhooks ----------

pub async fn list_webhooks(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(mut filter): ApiQuery<WebhookFilter>,
) -> Result<Response> {
    authed.authorize(Operation::Read, ResourceKind::Webhook, Target::default())?;
    scope.narrow::<Webhook>(&mut filter);
    let as_of = s.hub.head();
    let list = model::list::webhooks(&s.pool, &filter, &page, as_of).await?;
    Ok(list_response(&s, list))
}

/// A single insert, like queues and runners: a lost name race is 409, not retried.
pub async fn create_webhook(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiJson(req): ApiJson<CreateWebhook>,
) -> Result<Response> {
    let project = scope.require()?;
    authed.authorize(
        Operation::Create,
        ResourceKind::Webhook,
        Target {
            object_name: Some(req.name.clone()),
            ..Default::default()
        },
    )?;
    let tx = Tx::begin(&s.pool).await?;
    let hook = model::webhook::create(tx, project, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, hook))
}

pub async fn get_webhook(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
) -> Result<Response> {
    let hook = scope.get::<Webhook>(&s.pool, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::Webhook, Target::named(&hook))?;
    Ok(object_response(&s, StatusCode::OK, hook))
}

pub async fn put_webhook(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<Webhook>>,
) -> Result<Response> {
    let current = scope.get::<Webhook>(&s.pool, &r).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Webhook,
        Target::named(&current),
    )?;
    let actor = authed.actor_for(
        Operation::Update,
        ResourceKind::Webhook,
        Some(&current.name),
    )?;
    let hook = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::webhook::update(tx, &actor, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<Webhook>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, hook))
}

pub async fn delete_webhook(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = scope.get::<Webhook>(&s.pool, &r).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::Webhook,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| {
        model::webhook::delete(tx, current.id, expected)
    })
    .await
    .map_err(|e| e.with_derived_current::<Webhook>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /webhooks/{ref}/secret`: sets the webhook's secret and responds with the updated webhook,
/// never the secret itself.
pub async fn put_webhook_secret(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiJson(body): ApiJson<SetSecret>,
) -> Result<Response> {
    secret(s, authed, scope, r, Some(body.secret)).await
}

/// `DELETE /webhooks/{ref}/secret`.
pub async fn delete_webhook_secret(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
) -> Result<Response> {
    secret(s, authed, scope, r, None).await
}

async fn secret(
    s: AppState,
    authed: Authed,
    scope: Scope,
    r: String,
    secret: Option<String>,
) -> Result<Response> {
    let current = scope.get::<Webhook>(&s.pool, &r).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::Webhook,
        Target::named(&current),
    )?;
    let hook = with_retry(&s.pool, |tx| {
        let secret = secret.clone();
        async move { model::webhook::set_secret(tx, current.id, secret.as_deref()).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::OK, hook))
}

/// `GET /webhooks/{ref}/deliveries`: newest first, without bodies.
pub async fn list_deliveries(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiQuery(page): ApiQuery<PageParams>,
) -> Result<Json<DeliveryList>> {
    let hook = scope.get::<Webhook>(&s.pool, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::Webhook, Target::named(&hook))?;
    Ok(Json(
        model::webhook::deliveries(&s.pool, hook.id, &page).await?,
    ))
}

/// `GET /webhooks/{ref}/deliveries/{id}`, with the body.
pub async fn get_delivery(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(DeliveryItem {
        id: r,
        delivery: id,
    }): Path<DeliveryItem>,
) -> Result<Json<Delivery>> {
    let hook = scope.get::<Webhook>(&s.pool, &r).await?;
    authed.authorize(Operation::Read, ResourceKind::Webhook, Target::named(&hook))?;
    Ok(Json(
        model::webhook::delivery(&s.pool, hook.id, DeliveryId(id)).await?,
    ))
}
