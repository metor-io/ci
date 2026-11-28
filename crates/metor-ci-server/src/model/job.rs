//! Job create, update, delete and reap (plan 03 §5).

use chrono::TimeDelta;
use metor_ci_types::api::{ApiError, CreateJob, Put};
use metor_ci_types::codes::Code;
use metor_ci_types::derive::Readiness;
use metor_ci_types::stamp::stamp_job_update;
use metor_ci_types::validate::{
    JobUpdate, validate_job_create, validate_job_delete, validate_job_update,
};
use metor_ci_types::{Actor, Job, JobId, Object, Runner, ValidationError, Violation};
use sea_orm::sea_query::LockType;
use serde_json::json;

use super::deps;
use crate::db::{ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// `POST /jobs`: validates, computes the initial state from dependencies, inserts.
pub async fn create(mut tx: Tx, actor: &Actor, mut req: CreateJob) -> Result<Object<Job>> {
    // Queues are modeled in metor-ci-types, but the server doesn't admit or pop yet (plan 09 Q2).
    if req.queue.is_some() {
        let v = Violation::new(
            "/queue",
            Code::UnsupportedField,
            "queues are not supported yet",
        );
        return Err(ValidationError::from(v).into());
    }
    // A job token's parent defaults to its own job, before validation (D59).
    if let (Actor::Job(n), None) = (actor, req.parent) {
        req.parent = Some(*n);
    }
    let (name, mut job) = req.into_parts();
    validate_job_create(&name, &job, actor)?;

    let mut refs: Vec<i64> = job
        .depends_on
        .iter()
        .map(|d| d.0)
        .chain(job.parent.map(|p| p.0))
        .collect();
    refs.sort_unstable();
    refs.dedup();
    let jobs = tx.lock_many::<Job>(&refs, LockType::Share).await?;
    let mut missing = Vec::new();
    for (i, d) in job.depends_on.iter().enumerate() {
        if !jobs.iter().any(|j| j.id == *d) {
            missing.push(Violation::new(
                format!("/depends_on/{i}"),
                Code::UnknownJobDependency,
                format!("no job {d}"),
            ));
        }
    }
    if let Some(p) = job.parent
        && !jobs.iter().any(|j| j.id == p)
    {
        missing.push(Violation::new(
            "/parent",
            Code::UnknownParent,
            format!("no job {p}"),
        ));
    }
    ValidationError::check(missing)?;

    let deps = job
        .depends_on
        .iter()
        .filter_map(|d| jobs.iter().find(|j| j.id == *d))
        .map(|j| &j.spec);
    job.apply_readiness(Readiness::of(deps), tx.now);
    let job = tx.insert(name, &job).await?;
    tx.commit().await?;
    Ok(job)
}

/// `PUT /jobs/{id}`: version check, stamp, validate, reconcile, propagate.
pub async fn update(mut tx: Tx, actor: &Actor, id: JobId, put: Put<Job>) -> Result<Object<Job>> {
    let expected = put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })?;
    let old = tx
        .lock::<Job>(id, LockType::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    stamp_job_update(&old.spec, &mut spec, tx.now);
    if validate_job_update(&old, &name, &spec, actor)? == JobUpdate::NoOp {
        return Ok(old);
    }
    let reconciled = spec.reconcile(tx.now);
    let new = tx.update(&old, name, &spec).await?;
    if reconciled.became_terminal {
        deps::propagate(&mut tx, &new).await?;
    }
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /jobs/{id}`: only terminal jobs without unfinished dependents (D44.2).
pub async fn delete(mut tx: Tx, id: JobId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Job>(id, LockType::Update, expected).await?;
    let dependents: Vec<JobId> = tx
        .conn()
        .ids(sql::NONTERMINAL_DEPENDENTS, vec![id.0.into()])
        .await?
        .into_iter()
        .map(JobId)
        .collect();
    if let Err(e) = validate_job_delete(&old, &dependents) {
        let err = match e.code() {
            Code::JobNotTerminal => ApiError::new(Code::JobNotTerminal, e.to_string())
                .with_details(json!({"state": old.spec.state.kind()})),
            _ => ApiError::new(Code::JobHasDependents, e.to_string())
                .with_details(json!({"ids": dependents})),
        };
        return Err(err.into());
    }
    tx.delete(&old).await?;
    tx.commit().await
}

/// The reaper: fails a job whose runner is gone or stale, re-checked after locking so a heartbeat
/// in between spares it. Returns whether it reaped.
pub async fn reap(mut tx: Tx, id: JobId, stale_after: TimeDelta) -> Result<bool> {
    let old = tx.lock::<Job>(id, LockType::NoKeyUpdate, None).await?;
    let Some(owner) = old.spec.state.owner() else {
        return Ok(false);
    };
    let alive = tx
        .conn()
        .find::<Runner>(owner)
        .await?
        .is_some_and(|r| r.spec.is_online(tx.now, stale_after));
    if alive {
        return Ok(false);
    }
    let mut spec = old.spec.clone();
    if !spec.finalize_lost(tx.now) {
        return Ok(false);
    }
    debug_assert!(validate_job_update(&old, &old.name, &spec, &Actor::Server).is_ok());
    let new = tx.update(&old, old.name.clone(), &spec).await?;
    deps::propagate(&mut tx, &new).await?;
    tx.commit().await?;
    Ok(true)
}
