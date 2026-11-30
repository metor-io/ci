//! Webhooks (plan 09 §2): CRUD, the write-only secret, delivery handling and the delivery
//! history.

use std::collections::BTreeMap;

use axum::body::Bytes;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use metor_ci_starlark as starlark;
use metor_ci_types::api::{
    ApiError, BodyEncoding, CreateWebhook, Delivery, DeliveryList, DeliveryOutcome, HookResponse,
    PageParams, Put, Ref,
};
use metor_ci_types::codes::Code;
use metor_ci_types::spec::RunTrigger;
use metor_ci_types::template::{DeliveryInfo, HookContext, HookInfo};
use metor_ci_types::validate::{
    ValidationError, Violation, WebhookUpdate, validate_webhook_create, validate_webhook_update,
};
use metor_ci_types::webhook::Scheme;
use metor_ci_types::{
    Actor, DeliveryId, JobId, Object, Principal, QueueEntryId, Webhook, WebhookId,
};
use sea_orm::ConnectionTrait;
use sea_orm::sea_query::LockType;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::PgPool;
use subtle::ConstantTimeEq;

use super::spec::RunOrigin;
use crate::AppState;
use crate::db::{ObjectQueries, Tx, sql, stmt, with_retry};
use crate::error::{Result, ServerError};

/// Headers never stored with a delivery or shown to templates, besides the verify header.
const PRIVATE_HEADERS: &[&str] = &["authorization", "cookie"];
/// The largest secret accepted.
const MAX_SECRET: usize = 1024;

/// Resolves the webhook's spec to an id and checks that `when` and `args` parse (D132).
async fn prepare(tx: &mut Tx, hook: &mut Webhook) -> Result<()> {
    let mut v = Vec::new();
    for (path, expr) in [("/when", &hook.when), ("/args", &hook.args)] {
        if let Some(Err(e)) = expr.as_deref().map(starlark::check_expr) {
            v.push(Violation::new(path, Code::TemplateSyntax, e.to_string()));
        }
    }
    match tx.conn().find_ref(&hook.spec).await? {
        Some(spec) => hook.spec = Ref::Id(spec.id),
        None => v.push(Violation::new(
            "/spec",
            Code::UnknownSpec,
            format!("no spec {}", hook.spec),
        )),
    }
    ValidationError::check(v).map_err(Into::into)
}

/// `POST /webhooks`: 409 `already_exists` if the name is taken.
pub async fn create(mut tx: Tx, req: CreateWebhook) -> Result<Object<Webhook>> {
    let (name, mut hook) = req.into_parts();
    validate_webhook_create(&name, &hook)?;
    prepare(&mut tx, &mut hook).await?;
    if let Some(existing) = tx
        .conn()
        .find_ref(&Ref::<Webhook>::Name(name.clone()))
        .await?
    {
        return Err(already_exists(&name, Some(existing.id)));
    }
    let hook = match tx.insert(name.clone(), &hook).await {
        Ok(h) => h,
        Err(e) if e.is_unique_violation() => return Err(already_exists(&name, None)),
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(hook)
}

fn already_exists(name: &str, id: Option<WebhookId>) -> ServerError {
    ApiError::new(
        Code::AlreadyExists,
        format!("webhook {name:?} already exists"),
    )
    .with_details(json!({ "id": id }))
    .into()
}

/// `PUT /webhooks/{ref}`: admins only (D99).
pub async fn update(
    mut tx: Tx,
    actor: &Actor,
    id: WebhookId,
    put: Put<Webhook>,
) -> Result<Object<Webhook>> {
    let expected = put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })?;
    let old = tx
        .lock::<Webhook>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    prepare(&mut tx, &mut spec).await?;
    if validate_webhook_update(&old, &name, &spec, actor)? == WebhookUpdate::NoOp {
        return Ok(old);
    }
    let new = tx.update(&old, name, &spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /webhooks/{ref}`: its secret and deliveries go with it. Jobs keep their trigger.
pub async fn delete(mut tx: Tx, id: WebhookId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Webhook>(id, LockType::Update, expected).await?;
    tx.delete(&old).await?;
    tx.commit().await
}

/// `PUT /webhooks/{ref}/secret` (`Some`) or `DELETE` (`None`): writes the secret and stamps
/// `secret_set_at` in one transaction, so watchers see rotations but never the secret (D94).
pub async fn set_secret(
    mut tx: Tx,
    id: WebhookId,
    secret: Option<&str>,
) -> Result<Object<Webhook>> {
    if let Some(s) = secret
        && !(1..=MAX_SECRET).contains(&s.len())
    {
        return Err(ServerError::api(
            Code::BadRequest,
            format!("secrets are 1-{MAX_SECRET} bytes"),
        ));
    }
    let old = tx.lock::<Webhook>(id, LockType::NoKeyUpdate, None).await?;
    let mut spec = old.spec.clone();
    match secret {
        Some(s) => {
            let values = vec![id.0.into(), s.as_bytes().to_vec().into(), tx.now.into()];
            tx.conn().execute_raw(stmt(sql::SECRET_SET, values)).await?;
            spec.secret_set_at = Some(tx.now);
        }
        None => {
            tx.conn()
                .execute_raw(stmt(sql::SECRET_DELETE, vec![id.0.into()]))
                .await?;
            spec.secret_set_at = None;
        }
    }
    let new = if spec == old.spec {
        old
    } else {
        tx.update(&old, old.name.clone(), &spec).await?
    };
    tx.commit().await?;
    Ok(new)
}

/// One request to `POST /hooks/{name}`.
pub struct Incoming {
    pub name: String,
    /// Lowercase names; the last value wins for a repeated header.
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub body: Bytes,
}

/// Handles a delivery (D93–D97): verify, parse, `when`, render, create the job, and record
/// what happened. Unknown names are 404 and not recorded; every other outcome is recorded.
pub async fn deliver(s: &AppState, inc: Incoming) -> Result<HookResponse> {
    let hook =
        s.db.find_ref(&Ref::<Webhook>::Name(inc.name.clone()))
            .await?
            .ok_or_else(|| ServerError::not_found(format!("webhook {:?}", inc.name)))?;
    let received_at = Utc::now();
    let (id,): (i64,) = sqlx::query_as(sql::DELIVERY_NEXT_ID)
        .fetch_one(&s.pool)
        .await?;
    let id = DeliveryId(id);
    let mut headers = inc.headers;
    let verify_header = hook.spec.verify.header();
    let presented = verify_header.as_ref().and_then(|h| headers.get(h).cloned());
    headers
        .retain(|k, _| Some(k) != verify_header.as_ref() && !PRIVATE_HEADERS.contains(&k.as_str()));
    let rec = Record {
        id,
        webhook_id: hook.id,
        received_at,
        headers: headers.clone(),
    };

    if let Some(scheme) = hook.spec.verify.scheme() {
        let secret: Option<Vec<u8>> = sqlx::query_scalar(sql::SECRET_GET)
            .bind(hook.id.0)
            .fetch_optional(&s.pool)
            .await?;
        let Some(secret) = secret else {
            let e = ServerError::api(
                Code::WebhookSecretMissing,
                format!("webhook {} has no secret", hook.name),
            );
            return Err(rec.reject(&s.pool, None, e).await);
        };
        if !verified(&scheme, &secret, presented.as_deref(), &inc.body) {
            let e = ServerError::api(
                Code::WebhookSignatureInvalid,
                "the delivery's signature or token doesn't match",
            );
            return Err(rec.reject(&s.pool, None, e).await);
        }
    }

    let content_type = headers.get("content-type").map(String::as_str);
    let body = match hook.spec.body_format.parse(content_type, &inc.body) {
        Ok(b) => b,
        Err(e) => {
            let e = ServerError::api(Code::BadRequest, e.to_string());
            return Err(rec.reject(&s.pool, Some(&inc.body), e).await);
        }
    };
    let ctx = HookContext {
        body,
        query: inc.query,
        headers,
        webhook: HookInfo {
            id: hook.id,
            name: hook.name.clone(),
        },
        delivery: DeliveryInfo { id, received_at },
    };
    let vars = match serde_json::to_value(&ctx) {
        Ok(Value::Object(vars)) => vars,
        _ => serde_json::Map::new(),
    };
    let (when, args) = (hook.spec.when.clone(), hook.spec.args.clone());
    let evaluated = tokio::task::spawn_blocking(move || {
        if let Some(w) = when
            && !starlark::eval_when(&w, &vars).map_err(|e| format!("when: {e}"))?
        {
            return Ok(None);
        }
        match args {
            Some(a) => starlark::eval_args(&a, &vars)
                .map(Some)
                .map_err(|e| format!("args: {e}")),
            None => Ok(Some(serde_json::Map::new())),
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("evaluation panicked: {e}")));
    let args = match evaluated {
        Ok(Some(args)) => args,
        Ok(None) => {
            rec.save(
                &s.pool,
                Some(&inc.body),
                DeliveryOutcome::Skipped,
                None,
                None,
                None,
            )
            .await?;
            return Ok(HookResponse {
                delivery_id: id,
                run: None,
                job_id: None,
                entry_id: None,
                skipped: true,
            });
        }
        Err(message) => return Err(rec.failed(&s.pool, &inc.body, message).await),
    };
    let Ref::Id(spec_id) = hook.spec.spec else {
        let message = format!(
            "webhook {} names spec {} by name",
            hook.name, hook.spec.spec
        );
        return Err(rec.failed(&s.pool, &inc.body, message).await);
    };
    let origin = RunOrigin {
        trigger: RunTrigger::Webhook {
            webhook_id: hook.id,
            delivery_id: id,
        },
        created_by: Some(Principal::Webhook { id: hook.id }),
    };
    let ran = with_retry(&s.db, |tx| {
        let (args, origin) = (args.clone(), origin.clone());
        async move { super::spec::run(tx, spec_id, args, origin).await }
    })
    .await;
    match ran {
        Ok(created) => {
            let first = created.first_job();
            let number = created.run.number;
            rec.save(
                &s.pool,
                Some(&inc.body),
                DeliveryOutcome::Created,
                first,
                None,
                Some(number),
            )
            .await?;
            Ok(HookResponse {
                delivery_id: id,
                run: Some(number),
                job_id: first,
                entry_id: None,
                skipped: false,
            })
        }
        Err(ServerError::Validation(v)) => {
            let outcome = DeliveryOutcome::Invalid {
                violations: v.violations.clone(),
            };
            rec.save(&s.pool, Some(&inc.body), outcome, None, None, None)
                .await?;
            Err(ServerError::Validation(v))
        }
        Err(e) if is_program_error(&e) => Err(rec.failed(&s.pool, &inc.body, e.to_string()).await),
        Err(e) => Err(rec.reject(&s.pool, Some(&inc.body), e).await),
    }
}

/// Whether running the spec failed because of its program or its spec, rather than the server:
/// recorded as `render_failed`.
fn is_program_error(e: &ServerError) -> bool {
    matches!(
        e.code(),
        Code::SpecFailed | Code::SpecLimit | Code::BadSpecOutput | Code::NotFound
    )
}

/// Whether `presented`, the verify header's value, proves the sender knows `secret`. Both
/// comparisons take constant time.
fn verified(scheme: &Scheme, secret: &[u8], presented: Option<&str>, body: &[u8]) -> bool {
    let Some(presented) = presented else {
        return false;
    };
    match scheme {
        Scheme::Token { .. } => presented.as_bytes().ct_eq(secret).into(),
        Scheme::HmacSha256 { prefix, .. } => {
            let Some(hex_sig) = presented.trim().strip_prefix(prefix.as_str()) else {
                return false;
            };
            let Ok(sig) = hex::decode(hex_sig) else {
                return false;
            };
            let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
                return false;
            };
            mac.update(body);
            mac.verify_slice(&sig).is_ok()
        }
    }
}

/// What every stored delivery row shares.
#[derive(Clone)]
struct Record {
    id: DeliveryId,
    webhook_id: WebhookId,
    received_at: DateTime<Utc>,
    headers: BTreeMap<String, String>,
}

impl Record {
    /// Stores the delivery on its own, outside any job transaction.
    async fn save(
        &self,
        pool: &PgPool,
        body: Option<&[u8]>,
        outcome: DeliveryOutcome,
        job_id: Option<JobId>,
        entry_id: Option<QueueEntryId>,
        run: Option<u64>,
    ) -> Result<()> {
        sqlx::query(sql::DELIVERY_INSERT)
            .bind(self.id.0)
            .bind(self.webhook_id.0)
            .bind(self.received_at)
            .bind(json!(self.headers))
            .bind(body)
            .bind(serde_json::to_value(&outcome).unwrap_or(Value::Null))
            .bind(job_id.map(|j| j.0))
            .bind(entry_id.map(|e| e.0))
            .bind(run.and_then(|n| i64::try_from(n).ok()))
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Records a delivery whose `when`, `args` or spec program failed, and returns the error
    /// the sender sees (D132).
    async fn failed(&self, pool: &PgPool, body: &[u8], message: String) -> ServerError {
        let outcome = DeliveryOutcome::RenderFailed {
            message: message.clone(),
        };
        if let Err(e) = self.save(pool, Some(body), outcome, None, None, None).await {
            tracing::warn!(delivery = %self.id, error = %e, "cannot record a failed delivery");
        }
        ServerError::api(Code::WebhookRenderFailed, message)
    }

    /// Records `error` as a rejected delivery and returns it. A failure to record is logged, so
    /// it never hides the error the sender should see.
    async fn reject(&self, pool: &PgPool, body: Option<&[u8]>, error: ServerError) -> ServerError {
        let outcome = DeliveryOutcome::Rejected {
            code: error.code().as_str().to_string(),
        };
        if let Err(e) = self.save(pool, body, outcome, None, None, None).await {
            tracing::warn!(delivery = %self.id, error = %e, "cannot record a rejected delivery");
        }
        error
    }
}

/// `GET /webhooks/{ref}/deliveries`: newest first, without bodies.
pub async fn deliveries(pool: &PgPool, hook: WebhookId, page: &PageParams) -> Result<DeliveryList> {
    let limit = i64::from(page.limit());
    let rows: Vec<DeliveryRow> = sqlx::query_as(sql::DELIVERY_LIST)
        .bind(hook.0)
        .bind(page.after)
        .bind(limit + 1)
        .fetch_all(pool)
        .await?;
    let more = rows.len() as i64 > limit;
    let items: Vec<Delivery> = rows
        .into_iter()
        .take(limit as usize)
        .map(DeliveryRow::into_delivery)
        .collect::<Result<_>>()?;
    let next_after = more.then(|| items.last().map(|d| d.id.0)).flatten();
    Ok(DeliveryList { items, next_after })
}

/// `GET /webhooks/{ref}/deliveries/{id}`, with the body.
pub async fn delivery(pool: &PgPool, hook: WebhookId, id: DeliveryId) -> Result<Delivery> {
    let row: Option<DeliveryRow> = sqlx::query_as(sql::DELIVERY_GET)
        .bind(hook.0)
        .bind(id.0)
        .fetch_optional(pool)
        .await?;
    row.ok_or_else(|| ServerError::not_found(format!("delivery {id}")))?
        .into_delivery()
}

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: i64,
    webhook_id: i64,
    received_at: DateTime<Utc>,
    headers: Value,
    body: Option<Vec<u8>>,
    outcome: Value,
    job_id: Option<i64>,
    entry_id: Option<i64>,
    run_number: Option<i64>,
}

impl DeliveryRow {
    fn into_delivery(self) -> Result<Delivery> {
        let corrupt = |e: serde_json::Error| {
            ServerError::api(Code::DbCorruptPayload, format!("delivery {}: {e}", self.id))
        };
        let (body, body_encoding) = match self.body {
            None => (None, BodyEncoding::Utf8),
            Some(b) => match String::from_utf8(b) {
                Ok(s) => (Some(s), BodyEncoding::Utf8),
                Err(e) => (Some(BASE64.encode(e.into_bytes())), BodyEncoding::Base64),
            },
        };
        Ok(Delivery {
            id: DeliveryId(self.id),
            webhook_id: WebhookId(self.webhook_id),
            received_at: self.received_at,
            headers: serde_json::from_value(self.headers).map_err(corrupt)?,
            body,
            body_encoding,
            outcome: serde_json::from_value(self.outcome).map_err(corrupt)?,
            run: self.run_number.and_then(|n| u64::try_from(n).ok()),
            job_id: self.job_id.map(JobId),
            entry_id: self.entry_id.map(QueueEntryId),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub's documented example: secret "It's a Secret to Everybody", payload
    /// "Hello, World!".
    #[test]
    fn github_hmac_vector() {
        let scheme = metor_ci_types::Verify::Github.scheme().unwrap();
        let sig = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        let secret = b"It's a Secret to Everybody";
        assert!(verified(&scheme, secret, Some(sig), b"Hello, World!"));
        assert!(!verified(&scheme, secret, Some(sig), b"Hello, World?"));
        assert!(!verified(&scheme, b"other", Some(sig), b"Hello, World!"));
        assert!(
            !verified(&scheme, secret, Some(&sig[7..]), b"Hello, World!"),
            "prefix required"
        );
        assert!(!verified(&scheme, secret, None, b"Hello, World!"));
    }

    #[test]
    fn token_compare() {
        let scheme = metor_ci_types::Verify::Gitlab.scheme().unwrap();
        assert!(verified(&scheme, b"s3cret", Some("s3cret"), b""));
        assert!(!verified(&scheme, b"s3cret", Some("s3cre"), b""));
        assert!(!verified(&scheme, b"s3cret", Some("s3cret!"), b""));
    }
}
