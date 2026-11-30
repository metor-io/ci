//! Identity providers and role bindings (plan 10 §3): CRUD, the write-only client secret and the
//! sign-in history.

use chrono::{DateTime, Utc};
use metor_ci_types::api::{
    ApiError, CreateIdentityProvider, CreateRoleBinding, LoginAttempt, LoginAttemptList,
    PageParams, Put, Ref,
};
use metor_ci_types::codes::Code;
use metor_ci_types::validate::{
    AccessUpdate, validate_identity_provider_create, validate_identity_provider_update,
    validate_role_binding_create, validate_role_binding_update,
};
use metor_ci_types::{
    Actor, IdentityProvider, IdentityProviderId, LoginAttemptId, Object, RoleBinding,
    RoleBindingId, SessionId, Spec, ValidationError, Violation,
};
use sea_orm::ConnectionTrait;
use sea_orm::sea_query::LockType;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::{ObjectQueries, Tx, sql, stmt};
use crate::error::{Result, ServerError};

/// The largest client secret accepted.
const MAX_SECRET: usize = 1024;

fn already_exists<T: Spec>(what: &str, name: &str, id: Option<T::Id>) -> ServerError
where
    T::Id: serde::Serialize,
{
    ApiError::new(
        Code::AlreadyExists,
        format!("{what} {name:?} already exists"),
    )
    .with_details(json!({ "id": id }))
    .into()
}

/// Inserts `spec` named `name`: 409 `already_exists` if the name is taken.
async fn insert_named<T>(mut tx: Tx, what: &str, name: String, spec: &T) -> Result<Object<T>>
where
    T: metor_ci_types::api::Resource,
    Ref<T>: From<String>,
    T::Id: serde::Serialize,
{
    if let Some(existing) = tx.conn().find_ref(&Ref::<T>::from(name.clone())).await? {
        return Err(already_exists::<T>(what, &name, Some(existing.id)));
    }
    let obj = match tx.insert(name.clone(), spec).await {
        Ok(o) => o,
        Err(e) if e.is_unique_violation() => return Err(already_exists::<T>(what, &name, None)),
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(obj)
}

fn precondition<T: Spec>(put: &Put<T>) -> Result<i64> {
    put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })
}

// ---------- providers ----------

/// `POST /identity_providers`.
pub async fn create_provider(
    tx: Tx,
    req: CreateIdentityProvider,
) -> Result<Object<IdentityProvider>> {
    let (name, provider) = req.into_parts();
    validate_identity_provider_create(&name, &provider)?;
    insert_named(tx, "identity provider", name, &provider).await
}

/// `PUT /identity_providers/{ref}`: admins only.
pub async fn update_provider(
    mut tx: Tx,
    actor: &Actor,
    id: IdentityProviderId,
    put: Put<IdentityProvider>,
) -> Result<Object<IdentityProvider>> {
    let expected = precondition(&put)?;
    let old = tx
        .lock::<IdentityProvider>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    if validate_identity_provider_update(&old, &name, &put.spec, actor)? == AccessUpdate::NoOp {
        return Ok(old);
    }
    let new = tx.update(&old, name, &put.spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /identity_providers/{ref}`: 409 `provider_in_use` while bindings reference it. Its
/// secret, sessions and sign-in history go with it, so its sessions end at once.
pub async fn delete_provider(
    mut tx: Tx,
    id: IdentityProviderId,
    expected: Option<i64>,
) -> Result<()> {
    let old = tx
        .lock::<IdentityProvider>(id, LockType::Update, expected)
        .await?;
    let row = tx
        .conn()
        .query_one_raw(stmt(sql::PROVIDER_IN_USE, vec![id.0.into()]))
        .await?;
    let in_use: bool = row
        .map(|r| r.try_get_by_index(0))
        .transpose()?
        .unwrap_or(false);
    if in_use {
        return Err(ServerError::api(
            Code::ProviderInUse,
            format!(
                "role bindings still reference identity provider {}",
                old.name
            ),
        ));
    }
    tx.delete(&old).await?;
    tx.commit().await
}

/// `PUT /identity_providers/{ref}/secret` (`Some`) or `DELETE` (`None`), like webhook secrets
/// (D94): the secret is written and `secret_set_at` stamped in one transaction.
pub async fn set_secret(
    mut tx: Tx,
    id: IdentityProviderId,
    secret: Option<&str>,
) -> Result<Object<IdentityProvider>> {
    if let Some(s) = secret
        && !(1..=MAX_SECRET).contains(&s.len())
    {
        return Err(ServerError::api(
            Code::BadRequest,
            format!("secrets are 1-{MAX_SECRET} bytes"),
        ));
    }
    let old = tx
        .lock::<IdentityProvider>(id, LockType::NoKeyUpdate, None)
        .await?;
    let mut spec = old.spec.clone();
    match secret {
        Some(s) => {
            let values = vec![id.0.into(), s.as_bytes().to_vec().into(), tx.now.into()];
            tx.conn()
                .execute_raw(stmt(sql::PROVIDER_SECRET_SET, values))
                .await?;
            spec.secret_set_at = Some(tx.now);
        }
        None => {
            tx.conn()
                .execute_raw(stmt(sql::PROVIDER_SECRET_DELETE, vec![id.0.into()]))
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

/// The provider's client secret, if set.
pub async fn secret(pool: &PgPool, id: IdentityProviderId) -> Result<Option<String>> {
    let s: Option<Vec<u8>> = sqlx::query_scalar(sql::PROVIDER_SECRET_GET)
        .bind(id.0)
        .fetch_optional(pool)
        .await?;
    Ok(s.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// `GET /identity_providers/{ref}/attempts`: newest first.
pub async fn attempts(
    pool: &PgPool,
    id: IdentityProviderId,
    page: &PageParams,
) -> Result<LoginAttemptList> {
    let limit = i64::from(page.limit());
    let rows: Vec<AttemptRow> = sqlx::query_as(sql::ATTEMPT_LIST)
        .bind(id.0)
        .bind(page.after)
        .bind(limit + 1)
        .fetch_all(pool)
        .await?;
    let more = rows.len() as i64 > limit;
    let items: Vec<LoginAttempt> = rows
        .into_iter()
        .take(limit as usize)
        .map(AttemptRow::into_attempt)
        .collect::<Result<_>>()?;
    let next_after = more.then(|| items.last().map(|a| a.id.0)).flatten();
    Ok(LoginAttemptList { items, next_after })
}

#[derive(sqlx::FromRow)]
struct AttemptRow {
    id: i64,
    provider_id: i64,
    at: DateTime<Utc>,
    outcome: Value,
    subject: Option<String>,
    name: Option<String>,
    email: Option<String>,
    groups: Value,
    session_id: Option<i64>,
}

impl AttemptRow {
    fn into_attempt(self) -> Result<LoginAttempt> {
        let corrupt = |e: serde_json::Error| {
            ServerError::api(Code::DbCorruptPayload, format!("attempt {}: {e}", self.id))
        };
        Ok(LoginAttempt {
            id: LoginAttemptId(self.id),
            provider_id: IdentityProviderId(self.provider_id),
            at: self.at,
            outcome: serde_json::from_value(self.outcome).map_err(corrupt)?,
            subject: self.subject,
            name: self.name,
            email: self.email,
            groups: serde_json::from_value(self.groups).map_err(corrupt)?,
            session_id: self.session_id.map(SessionId),
        })
    }
}

// ---------- role bindings ----------

/// Adds a binding's `when` syntax error, if any, to `checked`, so one 422 lists every problem
/// (D127: the types crate can't parse Starlark).
fn with_when<T>(
    checked: std::result::Result<T, ValidationError>,
    binding: &RoleBinding,
) -> Result<T> {
    let when = match binding.when.as_deref().map(metor_ci_starlark::check_expr) {
        Some(Err(e)) => Some(Violation::new("/when", Code::TemplateSyntax, e.to_string())),
        _ => None,
    };
    match (checked, when) {
        (Ok(v), None) => Ok(v),
        (Ok(_), Some(w)) => Err(ValidationError::from(w).into()),
        (Err(mut e), w) => {
            e.violations.extend(w);
            Err(e.into())
        }
    }
}

/// Resolves a binding's provider to an existing id: 422 `bad_provider` if there is none.
async fn resolve_provider(tx: &mut Tx, binding: &mut RoleBinding) -> Result<()> {
    let Some(p) = tx.conn().find_ref(&binding.provider).await? else {
        let v = Violation::new(
            "/provider",
            Code::BadProvider,
            format!("no identity provider {}", binding.provider),
        );
        return Err(ValidationError::from(v).into());
    };
    binding.provider = Ref::Id(p.id);
    Ok(())
}

/// `POST /role_bindings`.
pub async fn create_binding(mut tx: Tx, req: CreateRoleBinding) -> Result<Object<RoleBinding>> {
    let (name, mut binding) = req.into_parts();
    with_when(validate_role_binding_create(&name, &binding), &binding)?;
    resolve_provider(&mut tx, &mut binding).await?;
    insert_named(tx, "role binding", name, &binding).await
}

/// `PUT /role_bindings/{ref}`: admins only; the provider can't change.
pub async fn update_binding(
    mut tx: Tx,
    actor: &Actor,
    id: RoleBindingId,
    mut put: Put<RoleBinding>,
) -> Result<Object<RoleBinding>> {
    let expected = precondition(&put)?;
    resolve_provider(&mut tx, &mut put.spec).await?;
    let old = tx
        .lock::<RoleBinding>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    if with_when(
        validate_role_binding_update(&old, &name, &put.spec, actor),
        &put.spec,
    )? == AccessUpdate::NoOp
    {
        return Ok(old);
    }
    let new = tx.update(&old, name, &put.spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /role_bindings/{ref}`. Live sessions keep their grant until they end (D109).
pub async fn delete_binding(mut tx: Tx, id: RoleBindingId, expected: Option<i64>) -> Result<()> {
    let old = tx
        .lock::<RoleBinding>(id, LockType::Update, expected)
        .await?;
    tx.delete(&old).await?;
    tx.commit().await
}
