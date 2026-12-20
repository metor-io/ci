//! The "schema module": each object type's operations, with their side effects, built
//! on the generic [`Tx`] writes and [`ObjectQueries`] reads.
//!
//! [`Tx`]: crate::db::Tx
//! [`ObjectQueries`]: crate::db::ObjectQueries

pub mod artifact;
pub mod children;
pub mod deps;
pub mod family;
pub mod gate;
pub mod id_token;
pub mod identity;
pub mod job;
pub mod list;
pub mod preview;
pub mod project;
pub mod queue;
pub mod runner;
pub mod session;
pub mod signin;
pub mod spec;
pub mod webhook;

use chrono::{DateTime, Utc};
use metor_ci_types::api::{ApiError, CursorPage, NameAddressable, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::{Object, ProjectId, Spec, Violation};
use serde_json::json;

use crate::db::{LockMode, ObjectQueries, Tx};
use crate::error::{Result, ServerError};

/// The largest secret accepted for webhooks and identity providers.
const MAX_SECRET: usize = 1024;

pub(super) fn already_exists<T: Spec>(what: &str, name: &str, id: Option<T::Id>) -> ServerError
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

/// The violation for a reference to an object in another project (D162).
pub(crate) fn crossing(path: &str, what: &str, r: &dyn std::fmt::Display) -> Violation {
    Violation::new(
        path,
        Code::CrossProject,
        format!("{what} {r} is in another project"),
    )
}

/// Inserts `spec` named `name` into `project` inside `tx`, returning 409 `already_exists` if
/// the name is taken there (D160).
pub(super) async fn insert_named_in<T>(
    tx: &mut Tx,
    project: Option<ProjectId>,
    what: &str,
    name: String,
    spec: &T,
) -> Result<Object<T>>
where
    T: NameAddressable,
    T::Id: serde::Serialize,
{
    let named = Ref::<T>::Name(name.clone());
    if let Some(existing) = tx.conn().find_ref_in(project, &named).await? {
        return Err(already_exists::<T>(what, &name, Some(existing.id)));
    }
    match tx.insert(project, name.clone(), spec).await {
        Ok(o) => Ok(o),
        Err(e) if e.is_unique_violation() => Err(already_exists::<T>(what, &name, None)),
        Err(e) => Err(e),
    }
}

/// Inserts `spec` named `name` and commits `tx`, returning 409 `already_exists` if taken.
pub(super) async fn insert_named<T>(
    mut tx: Tx,
    project: Option<ProjectId>,
    what: &str,
    name: String,
    spec: &T,
) -> Result<Object<T>>
where
    T: NameAddressable,
    T::Id: serde::Serialize,
{
    let obj = insert_named_in(&mut tx, project, what, name, spec).await?;
    tx.commit().await?;
    Ok(obj)
}

pub(super) fn precondition<T: Spec>(put: &Put<T>) -> Result<i64> {
    put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })
}

/// Writes or deletes a write-only secret and stamps `secret_set_at` in one transaction.
pub(super) async fn set_secret<T: Spec>(
    mut tx: Tx,
    id: T::Id,
    secret: Option<&str>,
    set_sql: &'static str,
    delete_sql: &'static str,
    stamp: impl FnOnce(&mut T, Option<DateTime<Utc>>),
) -> Result<Object<T>> {
    if let Some(s) = secret
        && !(1..=MAX_SECRET).contains(&s.len())
    {
        return Err(ServerError::api(
            Code::BadRequest,
            format!("secrets are 1-{MAX_SECRET} bytes"),
        ));
    }
    let old = tx.lock::<T>(id, LockMode::NoKeyUpdate, None).await?;
    let mut spec = old.spec.clone();
    let raw_id: i64 = id.into();
    match secret {
        Some(s) => {
            let now = tx.now;
            sqlx::query(set_sql)
                .bind(raw_id)
                .bind(s.as_bytes())
                .bind(now)
                .execute(tx.conn())
                .await?;
            stamp(&mut spec, Some(now));
        }
        None => {
            sqlx::query(delete_sql)
                .bind(raw_id)
                .execute(tx.conn())
                .await?;
            stamp(&mut spec, None);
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

/// Truncates a `limit + 1` fetch into a [`CursorPage`], setting `next_after` when more rows exist.
pub(super) fn cursor_page<R, T>(
    rows: Vec<R>,
    limit: u32,
    convert: impl FnMut(R) -> Result<T>,
    id_of: impl Fn(&T) -> i64,
) -> Result<CursorPage<T>> {
    let limit = limit as usize;
    let more = rows.len() > limit;
    let items: Vec<T> = rows
        .into_iter()
        .take(limit)
        .map(convert)
        .collect::<Result<_>>()?;
    let next_after = more.then(|| items.last().map(id_of)).flatten();
    Ok(CursorPage { items, next_after })
}
