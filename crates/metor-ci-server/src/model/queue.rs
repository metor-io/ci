//! Queue CRUD and the slot bookkeeping that job writes call into (plan 09 §1.2, D83–D90).
//!
//! A queue row is always locked before the rows of its jobs. Queue ids are smaller than the ids
//! of jobs that name them, and jobs in a queue have no dependencies, so dependency propagation
//! never reaches them (D87). Callers that may release a slot therefore lock the queue first.

use metor_ci_types::api::{ApiError, CreateQueue, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::validate::{QueueUpdate, validate_queue_create, validate_queue_update};
use metor_ci_types::{Actor, Job, JobId, Object, Queue, QueueId};
use sea_orm::sea_query::LockType;
use serde_json::json;

use crate::db::{ObjectQueries, Tx};
use crate::error::{Result, ServerError};

/// `POST /queues`: 409 `already_exists` if the name is taken.
pub async fn create(mut tx: Tx, req: CreateQueue) -> Result<Object<Queue>> {
    let (name, queue) = req.into_parts();
    validate_queue_create(&name, &queue)?;
    if let Some(existing) = tx
        .conn()
        .find_ref(&Ref::<Queue>::Name(name.clone()))
        .await?
    {
        return Err(already_exists(&name, Some(existing.id)));
    }
    let queue = match tx.insert(name.clone(), &queue).await {
        Ok(q) => q,
        Err(e) if e.is_unique_violation() => return Err(already_exists(&name, None)),
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(queue)
}

fn already_exists(name: &str, id: Option<QueueId>) -> ServerError {
    ApiError::new(
        Code::AlreadyExists,
        format!("queue {name:?} already exists"),
    )
    .with_details(json!({ "id": id }))
    .into()
}

/// `PUT /queues/{ref}`: entry removal, reordering and config changes (D86), then pops into any
/// slots the change freed.
pub async fn update(
    mut tx: Tx,
    actor: &Actor,
    id: QueueId,
    put: Put<Queue>,
) -> Result<Object<Queue>> {
    let expected = put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })?;
    let old = tx
        .lock::<Queue>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    if validate_queue_update(&old, &name, &put.spec, actor)? == QueueUpdate::NoOp {
        return Ok(old);
    }
    // A removed entry may have been the last unfinished child of a waiting parent (D116).
    let parents: Vec<JobId> = old
        .spec
        .entries
        .iter()
        .filter(|e| !put.spec.entries.iter().any(|n| n.id == e.id))
        .filter_map(|e| e.job.parent)
        .collect();
    let new = settle(&mut tx, &old, put.spec).await?;
    for parent in parents {
        if let Some(settled) = super::children::settle(&mut tx, parent).await? {
            super::children::finished_late(&mut tx, settled).await?;
        }
    }
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /queues/{ref}`: 409 `queue_busy` unless the queue is empty and idle (D90).
pub async fn delete(mut tx: Tx, id: QueueId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Queue>(id, LockType::Update, expected).await?;
    if !old.spec.is_idle() {
        let msg = format!(
            "queue {} has {} entries and {} active jobs",
            old.name,
            old.spec.entries.len(),
            old.spec.active.len()
        );
        return Err(ApiError::new(Code::QueueBusy, msg)
            .with_details(json!({
                "entries": old.spec.entries.len(),
                "active": old.spec.active,
            }))
            .into());
    }
    tx.delete(&old).await?;
    tx.commit().await
}

/// Locks queue `id` if it still exists. A job's queue may have been deleted while an inheriting
/// child still runs (D88), so a missing queue is not an error.
pub(crate) async fn lock(tx: &mut Tx, id: QueueId) -> Result<Option<Object<Queue>>> {
    Ok(tx
        .lock_many::<Queue>(&[id.0], LockType::NoKeyUpdate)
        .await?
        .pop())
}

/// Like [`lock`], out of ascending order: for the rare job write that finishes a job it didn't
/// expect to, after locking the job. A deadlock is retried by `with_retry`.
pub(crate) async fn lock_late(tx: &mut Tx, id: QueueId) -> Result<Option<Object<Queue>>> {
    Ok(tx
        .lock_many_unordered::<Queue>(&[id.0], LockType::NoKeyUpdate)
        .await?
        .pop())
}

/// Frees `job`'s slot, if it holds one, and pops into it (D89). `queue` must be locked.
pub(crate) async fn release(tx: &mut Tx, queue: &Object<Queue>, job: JobId) -> Result<()> {
    if !queue.spec.active.contains(&job) {
        return Ok(());
    }
    let mut spec = queue.spec.clone();
    spec.active.retain(|j| *j != job);
    settle(tx, queue, spec).await?;
    Ok(())
}

/// Writes `spec` over `old`, which must be locked, after popping every entry that fits: each
/// becomes a pending job holding a slot. Writes nothing if the result equals `old`.
pub(crate) async fn settle(
    tx: &mut Tx,
    old: &Object<Queue>,
    mut spec: Queue,
) -> Result<Object<Queue>> {
    let n = spec.pops_available();
    for entry in spec.entries.drain(..n).collect::<Vec<_>>() {
        let (name, mut job) = entry.job.into_parts();
        job.queue = Some(old.id);
        job.queue_entry = Some(entry.id);
        job.enqueued_at = Some(entry.enqueued_at);
        job.trigger = entry.trigger;
        job.created_by = entry.created_by;
        job.spec_run = entry.spec_run;
        let job = tx.insert::<Job>(name, &job).await?;
        spec.active.push(job.id);
    }
    if spec == old.spec {
        return Ok(old.clone());
    }
    tx.update(old, old.name.clone(), &spec).await
}
