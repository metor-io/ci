//! Runner registration, heartbeat and removal (plan 03 §5).

use metor_ci_types::api::{ApiError, CreateRunner, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::stamp::{stamp_runner_create, stamp_runner_update};
use metor_ci_types::validate::{RunnerUpdate, validate_runner_create, validate_runner_update};
use metor_ci_types::{Actor, Object, ObjectType, Runner, RunnerCreator, RunnerId};
use sea_orm::sea_query::LockType;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use serde_json::json;

use super::ids;
use crate::db::entities::{DbObjectType, objects};
use crate::db::sql;
use crate::db::tx::MutationTx;
use crate::error::{Result, ServerError};

/// `POST /runners`: registration. 409 `already_exists` with the id if the name is taken (D34).
pub async fn create(
    mut tx: MutationTx,
    creator: RunnerCreator<'_>,
    req: CreateRunner,
) -> Result<Object<Runner>> {
    let mut runner = Runner {
        metadata: req.metadata,
        last_seen: Default::default(),
    };
    validate_runner_create(&req.name, &runner, creator)?;
    if let Some(existing) = find(tx.conn(), &Ref::Name(req.name.clone())).await? {
        return Err(already_exists(&req.name, Some(existing.id)));
    }
    stamp_runner_create(&mut runner, tx.now);
    let i = tx.stage_insert(req.name.clone(), &runner)?;
    match tx.commit().await {
        Ok(out) => out.object(i),
        // A concurrent registration won the unique index race.
        Err(e) if e.is_unique_violation() => Err(already_exists(&req.name, None)),
        Err(e) => Err(e),
    }
}

fn already_exists(name: &str, id: Option<i64>) -> ServerError {
    ApiError::new(
        Code::AlreadyExists,
        format!("runner {name:?} already exists"),
    )
    .with_details(json!({ "id": id }))
    .into()
}

/// `PUT /runners/{ref}`: a heartbeat touch (D35), a metadata change, or a no-op.
pub async fn update(
    mut tx: MutationTx,
    actor: &Actor,
    r: &Ref<Runner>,
    put: Put<Runner>,
) -> Result<Object<Runner>> {
    let expected = put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })?;
    let id = resolve(tx.conn(), r).await?;
    let row = tx
        .lock_one(id.0, ObjectType::Runner, LockType::NoKeyUpdate)
        .await?;
    MutationTx::check_version::<Runner>(&row, expected)?;
    let old = Object::<Runner>::try_from(row)?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut new = put.spec;
    stamp_runner_update(&old, &mut new, actor, tx.now);
    let i = match validate_runner_update(&old, &name, &new, actor)? {
        RunnerUpdate::NoOp => return Ok(old),
        RunnerUpdate::Touch => tx.stage_touch(id.0, new.last_seen),
        RunnerUpdate::Change => tx.stage_update(&old, name, &new)?,
    };
    tx.commit().await?.object(i)
}

/// `DELETE /runners/{ref}`: admin only (policy); 409 `runner_busy` while it owns active jobs.
pub async fn delete(mut tx: MutationTx, r: &Ref<Runner>, expected: Option<i64>) -> Result<()> {
    let id = resolve(tx.conn(), r).await?;
    let row = tx
        .lock_one(id.0, ObjectType::Runner, LockType::Update)
        .await?;
    if let Some(v) = expected {
        MutationTx::check_version::<Runner>(&row, v)?;
    }
    let busy = ids(tx.conn(), sql::RUNNER_ACTIVE_JOBS, vec![id.0.into()]).await?;
    if !busy.is_empty() {
        return Err(
            ApiError::new(Code::RunnerBusy, format!("runner {id} owns active jobs"))
                .with_details(json!({ "ids": busy }))
                .into(),
        );
    }
    tx.stage_delete(&Object::<Runner>::try_from(row)?)?;
    tx.commit().await?;
    Ok(())
}

/// The runner's row, by id or name.
pub async fn find(conn: &impl ConnectionTrait, r: &Ref<Runner>) -> Result<Option<objects::Model>> {
    let q = objects::Entity::find().filter(objects::Column::Type.eq(DbObjectType::Runner));
    let q = match r {
        Ref::Id(id) => q.filter(objects::Column::Id.eq(id.0)),
        Ref::Name(n) => q.filter(objects::Column::Name.eq(n.as_str())),
    };
    Ok(q.one(conn).await?)
}

/// The runner `r`; 404 if there is none.
pub async fn get(conn: &impl ConnectionTrait, r: &Ref<Runner>) -> Result<Object<Runner>> {
    let row = find(conn, r)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("runner {r}")))?;
    Ok(Object::try_from(row)?)
}

/// The id behind `r`; 404 if unknown.
pub async fn resolve(conn: &impl ConnectionTrait, r: &Ref<Runner>) -> Result<RunnerId> {
    match r {
        Ref::Id(id) => Ok(*id),
        Ref::Name(_) => find(conn, r)
            .await?
            .map(|m| RunnerId(m.id))
            .ok_or_else(|| ServerError::not_found(format!("runner {r}"))),
    }
}
