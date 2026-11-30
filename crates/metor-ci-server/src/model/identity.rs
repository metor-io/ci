//! Identity providers and role bindings: CRUD, the write-only client secret and the
//! sign-in history.

use chrono::{DateTime, Utc};
use metor_ci_types::api::{
    CreateIdentityProvider, CreateRoleBinding, LoginAttempt, LoginAttemptList, PageParams, Put, Ref,
};
use metor_ci_types::codes::Code;
use metor_ci_types::validate::{
    UpdateOutcome, validate_identity_provider_create, validate_identity_provider_update,
    validate_role_binding_create, validate_role_binding_update,
};
use metor_ci_types::{
    Actor, IdentityProvider, IdentityProviderId, LoginAttemptId, Object, RoleBinding,
    RoleBindingId, SessionId, ValidationError, Violation,
};
use serde_json::Value;
use sqlx::PgPool;

use super::{cursor_page, insert_named, precondition};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

// ---------- providers ----------

/// `POST /identity_providers`.
pub async fn create_provider(
    tx: Tx,
    req: CreateIdentityProvider,
) -> Result<Object<IdentityProvider>> {
    let (name, provider) = req.into_parts();
    validate_identity_provider_create(&name, &provider)?;
    insert_named(tx, None, "identity provider", name, &provider).await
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
        .lock::<IdentityProvider>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    if validate_identity_provider_update(&old, &name, &put.spec, actor)? == UpdateOutcome::NoOp {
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
        .lock::<IdentityProvider>(id, LockMode::Update, expected)
        .await?;
    let in_use: bool = sqlx::query_scalar(sql::PROVIDER_IN_USE)
        .bind(id.0)
        .fetch_optional(tx.conn())
        .await?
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

/// `PUT /identity_providers/{ref}/secret` (`Some`) or `DELETE` (`None`): the secret is written
/// and `secret_set_at` stamped in one transaction.
pub async fn set_secret(
    tx: Tx,
    id: IdentityProviderId,
    secret: Option<&str>,
) -> Result<Object<IdentityProvider>> {
    super::set_secret(
        tx,
        id,
        secret,
        sql::PROVIDER_SECRET_SET,
        sql::PROVIDER_SECRET_DELETE,
        |spec: &mut IdentityProvider, ts| spec.secret_set_at = ts,
    )
    .await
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
    let limit = page.limit();
    let rows: Vec<AttemptRow> = sqlx::query_as(sql::ATTEMPT_LIST)
        .bind(id.0)
        .bind(page.after)
        .bind(i64::from(limit) + 1)
        .fetch_all(pool)
        .await?;
    cursor_page(rows, limit, AttemptRow::into_attempt, |a| a.id.0)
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

/// Adds a binding's `when` syntax error, if any, to `checked` so one 422 response lists every
/// problem (the types crate does not parse Starlark).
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

/// Resolves a binding's provider to an existing id and takes a shared row lock on it so a
/// concurrent provider delete cannot race past the binding insert.
async fn resolve_provider(tx: &mut Tx, binding: &mut RoleBinding) -> Result<()> {
    let bad = |p: &Ref<IdentityProvider>| -> ServerError {
        ValidationError::from(Violation::new(
            "/provider",
            Code::BadProvider,
            format!("no identity provider {p}"),
        ))
        .into()
    };
    let Some(p) = tx.conn().find_ref(&binding.provider).await? else {
        return Err(bad(&binding.provider));
    };
    let locked: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM objects WHERE id = $1 AND type = 'identity_provider'::object_type FOR SHARE",
    )
    .bind(p.id.0)
    .fetch_optional(tx.conn())
    .await?;
    if locked.is_none() {
        return Err(bad(&binding.provider));
    }
    binding.provider = Ref::Id(p.id);
    Ok(())
}

/// `POST /role_bindings`.
pub async fn create_binding(mut tx: Tx, req: CreateRoleBinding) -> Result<Object<RoleBinding>> {
    let (name, mut binding) = req.into_parts();
    with_when(validate_role_binding_create(&name, &binding), &binding)?;
    resolve_provider(&mut tx, &mut binding).await?;
    insert_named(tx, None, "role binding", name, &binding).await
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
        .lock::<RoleBinding>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    if with_when(
        validate_role_binding_update(&old, &name, &put.spec, actor),
        &put.spec,
    )? == UpdateOutcome::NoOp
    {
        return Ok(old);
    }
    let new = tx.update(&old, name, &put.spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /role_bindings/{ref}`. Live sessions keep their grant until they end.
pub async fn delete_binding(mut tx: Tx, id: RoleBindingId, expected: Option<i64>) -> Result<()> {
    let old = tx
        .lock::<RoleBinding>(id, LockMode::Update, expected)
        .await?;
    tx.delete(&old).await?;
    tx.commit().await
}
