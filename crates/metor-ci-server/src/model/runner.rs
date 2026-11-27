//! Runner registration, heartbeat and removal (plan 03 §5).

use metor_ci_types::api::{ApiError, CreateRunner, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::stamp::{stamp_runner_create, stamp_runner_update};
use metor_ci_types::validate::{RunnerUpdate, validate_runner_create, validate_runner_update};
use metor_ci_types::{Actor, Object, Runner, RunnerCreator, RunnerId};
use sea_orm::sea_query::LockType;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;

use crate::db::entities::{DbObjectType, objects};
use crate::db::{ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// `POST /runners`: registration. 409 `already_exists` with the id if the name is taken (D34).
pub async fn create(
    mut tx: Tx,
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
    let runner = match tx.insert(req.name.clone(), &runner).await {
        Ok(runner) => runner,
        // A concurrent registration won the unique index race.
        Err(e) if e.is_unique_violation() => return Err(already_exists(&req.name, None)),
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(runner)
}

fn already_exists(name: &str, id: Option<RunnerId>) -> ServerError {
    ApiError::new(
        Code::AlreadyExists,
        format!("runner {name:?} already exists"),
    )
    .with_details(json!({ "id": id }))
    .into()
}

/// `PUT /runners/{ref}`: a heartbeat touch (D35), a metadata change, or a no-op.
pub async fn update(
    mut tx: Tx,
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
    let old = tx
        .lock::<Runner>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    stamp_runner_update(&old, &mut spec, actor, tx.now);
    let new = match validate_runner_update(&old, &name, &spec, actor)? {
        RunnerUpdate::NoOp => return Ok(old),
        RunnerUpdate::Touch => touch(&tx, id, &spec).await?,
        RunnerUpdate::Change => tx.update(&old, name, &spec).await?,
    };
    tx.commit().await?;
    Ok(new)
}

/// A heartbeat: sets `last_seen` and `updated_at` only, without a version bump or an event (D35).
async fn touch(tx: &Tx, id: RunnerId, spec: &Runner) -> Result<Object<Runner>> {
    let row = tx
        .returning(sql::TOUCH_OBJECT, vec![id.0.into(), spec.last_seen.into()])
        .await?;
    Ok(Object::try_from(row)?)
}

/// `DELETE /runners/{ref}`: admin only (policy); 409 `runner_busy` while it owns active jobs.
pub async fn delete(mut tx: Tx, r: &Ref<Runner>, expected: Option<i64>) -> Result<()> {
    let id = resolve(tx.conn(), r).await?;
    let old = tx.lock::<Runner>(id, LockType::Update, expected).await?;
    let busy = tx
        .conn()
        .ids(sql::RUNNER_ACTIVE_JOBS, vec![id.0.into()])
        .await?;
    if !busy.is_empty() {
        return Err(
            ApiError::new(Code::RunnerBusy, format!("runner {id} owns active jobs"))
                .with_details(json!({ "ids": busy }))
                .into(),
        );
    }
    tx.delete(&old).await?;
    tx.commit().await
}

/// The runner `r`, by id or name.
pub async fn find(conn: &impl ObjectQueries, r: &Ref<Runner>) -> Result<Option<Object<Runner>>> {
    match r {
        Ref::Id(id) => conn.find::<Runner>(*id).await,
        Ref::Name(n) => {
            let row = objects::Entity::find()
                .filter(objects::Column::Type.eq(DbObjectType::Runner))
                .filter(objects::Column::Name.eq(n.as_str()))
                .one(conn)
                .await?;
            Ok(row.map(Object::try_from).transpose()?)
        }
    }
}

/// The runner `r`; 404 if there is none.
pub async fn get(conn: &impl ObjectQueries, r: &Ref<Runner>) -> Result<Object<Runner>> {
    find(conn, r)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("runner {r}")))
}

/// The id behind `r`; 404 if unknown.
pub async fn resolve(conn: &impl ObjectQueries, r: &Ref<Runner>) -> Result<RunnerId> {
    match r {
        Ref::Id(id) => Ok(*id),
        Ref::Name(_) => Ok(get(conn, r).await?.id),
    }
}
