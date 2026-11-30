//! Runner registration, heartbeat and removal.

use metor_ci_types::api::{ApiError, CreateRunner, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::stamp::{stamp_runner_create, stamp_runner_update};
use metor_ci_types::validate::{RunnerUpdate, validate_runner_create, validate_runner_update};
use metor_ci_types::{Actor, Object, Runner, RunnerCreator, RunnerId};
use serde_json::json;

use super::{insert_named, precondition};
use crate::db::{LockMode, ObjectQueries, ObjectRow, Tx, sql};
use crate::error::{Result, ServerError};

/// `POST /runners`: registration. 409 `already_exists` with the id if the name is taken.
pub async fn create(
    tx: Tx,
    creator: RunnerCreator<'_>,
    req: CreateRunner,
) -> Result<Object<Runner>> {
    let mut runner = Runner {
        metadata: req.metadata,
        last_seen: Default::default(),
    };
    validate_runner_create(&req.name, &runner, creator)?;
    stamp_runner_create(&mut runner, tx.now);
    insert_named(tx, None, "runner", req.name, &runner).await
}

/// `PUT /runners/{ref}`: a heartbeat touch, a metadata change, or a no-op.
pub async fn update(
    mut tx: Tx,
    actor: &Actor,
    r: &Ref<Runner>,
    put: Put<Runner>,
) -> Result<Object<Runner>> {
    let expected = precondition(&put)?;
    let id = resolve(tx.conn(), r).await?;
    let old = tx
        .lock::<Runner>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    stamp_runner_update(&old, &mut spec, actor, tx.now);
    let new = match validate_runner_update(&old, &name, &spec, actor)? {
        RunnerUpdate::NoOp => return Ok(old),
        RunnerUpdate::Touch => touch(&mut tx, id, &spec).await?,
        RunnerUpdate::Change => tx.update(&old, name, &spec).await?,
    };
    tx.commit().await?;
    Ok(new)
}

/// A heartbeat: sets `last_seen` and `updated_at` only, without a version bump or an event.
async fn touch(tx: &mut Tx, id: RunnerId, spec: &Runner) -> Result<Object<Runner>> {
    let row = sqlx::query_as::<_, ObjectRow>(sql::TOUCH_OBJECT)
        .bind(id.0)
        .bind(spec.last_seen)
        .fetch_optional(tx.conn())
        .await?
        .ok_or_else(|| ServerError::api(Code::NotFound, "object vanished"))?;
    Ok(Object::try_from(row)?)
}

/// `DELETE /runners/{ref}`: admin only (policy); 409 `runner_busy` while it owns active jobs.
pub async fn delete(mut tx: Tx, r: &Ref<Runner>, expected: Option<i64>) -> Result<()> {
    let id = resolve(tx.conn(), r).await?;
    let old = tx.lock::<Runner>(id, LockMode::Update, expected).await?;
    let busy: Vec<i64> = sqlx::query_scalar(sql::RUNNER_ACTIVE_JOBS)
        .bind(id.0)
        .fetch_all(tx.conn())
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
pub fn find<'e, C: ObjectQueries<'e> + 'e>(
    conn: C,
    r: &Ref<Runner>,
) -> impl std::future::Future<Output = Result<Option<Object<Runner>>>> + Send + use<'e, C> {
    conn.find_ref(r)
}

/// The runner `r`; 404 if there is none.
pub fn get<'e, C: ObjectQueries<'e> + 'e>(
    conn: C,
    r: &Ref<Runner>,
) -> impl std::future::Future<Output = Result<Object<Runner>>> + Send + use<'e, C> {
    conn.get_ref(r)
}

/// The id behind `r`; 404 if unknown.
pub async fn resolve<'e>(conn: impl ObjectQueries<'e> + 'e, r: &Ref<Runner>) -> Result<RunnerId> {
    match r {
        Ref::Id(id) => Ok(*id),
        Ref::Name(_) => Ok(get(conn, r).await?.id),
    }
}
