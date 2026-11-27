use chrono::TimeDelta;
use metor_ci_types::api::{ApiError, CreateJob, Put};
use metor_ci_types::codes::Code;
use metor_ci_types::derive::{apply_readiness, finalize_lost_job, job_readiness, reconcile_job};
use metor_ci_types::stamp::stamp_job_update;
use metor_ci_types::validate::{
    JobUpdate, validate_job_create, validate_job_delete, validate_job_update,
};
use metor_ci_types::{Actor, Job, JobId, Object, ObjectType, Runner, ValidationError, Violation};
use sea_orm::sea_query::LockType;
use sea_orm::{DatabaseConnection, EntityTrait};
use serde_json::json;

use super::{deps, ids};
use crate::db::convert::{prev_state_of, spec_to_payload, to_object};
use crate::db::entities::objects;
use crate::db::sql;
use crate::db::tx::{MutationTx, Result, Staged};
use crate::error::ServerError;

/// `POST /jobs`: validates, computes the initial state from dependencies, inserts.
pub async fn create(mut tx: MutationTx, actor: &Actor, mut req: CreateJob) -> Result<Object<Job>> {
    if let (Actor::Job(n), None) = (actor, req.parent) {
        req.parent = Some(*n); // D59: before validation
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
    let rows = tx.lock_many(&refs, LockType::Share).await?;
    let jobs: Vec<Object<Job>> = rows
        .into_iter()
        .filter(|r| ObjectType::from(r.r#type) == ObjectType::Job)
        .map(to_object)
        .collect::<std::result::Result<_, _>>()?;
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

    let deps: Vec<&Job> = job
        .depends_on
        .iter()
        .filter_map(|d| jobs.iter().find(|j| j.id == *d))
        .map(|j| &j.spec)
        .collect();
    apply_readiness(&mut job, job_readiness(deps), tx.now);
    let payload = spec_to_payload(&job)?;
    let i = tx.stage(Staged::Insert {
        ty: ObjectType::Job,
        name,
        payload,
    });
    tx.commit().await?.object(i)
}

/// `PUT /jobs/{id}`: version check, stamp, validate, reconcile, propagate.
pub async fn update(
    mut tx: MutationTx,
    actor: &Actor,
    id: JobId,
    put: Put<Job>,
) -> Result<Object<Job>> {
    let expected = put.version.ok_or_else(|| {
        ServerError::api(
            Code::PreconditionRequired,
            "PUT requires the current version",
        )
    })?;
    let row = tx
        .lock_one(id.0, ObjectType::Job, LockType::NoKeyUpdate)
        .await?;
    MutationTx::check_version::<Job>(&row, expected)?;
    let old: Object<Job> = to_object(row)?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut new = put.spec;
    stamp_job_update(&old.spec, &mut new, tx.now);
    if validate_job_update(&old, &name, &new, actor)? == JobUpdate::NoOp {
        return Ok(old);
    }
    let reconciled = reconcile_job(&mut new, tx.now);
    stage_job_update(&mut tx, &old, name, new)?;
    if reconciled.became_terminal {
        deps::propagate(&mut tx, id).await?;
    }
    let out = tx.commit().await?;
    out.object(0)
}

/// Stages a job update and records it in the overlay for propagation.
pub(crate) fn stage_job_update(
    tx: &mut MutationTx,
    old: &Object<Job>,
    name: String,
    new: Job,
) -> Result<usize> {
    let i = tx.stage(Staged::Update {
        id: old.id.0,
        name: name.clone(),
        payload: spec_to_payload(&new)?,
        prev_state: Some(prev_state_of(&old.spec)?),
    });
    tx.overlay.insert(
        old.id.0,
        Object {
            name,
            spec: new,
            ..old.clone()
        },
    );
    Ok(i)
}

/// `DELETE /jobs/{id}`: only terminal jobs without unfinished dependents (D44.2).
pub async fn delete(mut tx: MutationTx, id: JobId, expected: Option<i64>) -> Result<()> {
    let row = tx.lock_one(id.0, ObjectType::Job, LockType::Update).await?;
    if let Some(v) = expected {
        MutationTx::check_version::<Job>(&row, v)?;
    }
    let old: Object<Job> = to_object(row)?;
    let dependents: Vec<JobId> = ids(tx.conn(), sql::NONTERMINAL_DEPENDENTS, vec![id.0.into()])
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
    tx.stage(Staged::Delete {
        id: id.0,
        ty: ObjectType::Job,
        prev_state: Some(prev_state_of(&old.spec)?),
    });
    tx.commit().await?;
    Ok(())
}

/// The reaper: fails a job whose runner is gone or stale, re-checked after locking so a heartbeat
/// in between spares it. Returns whether it reaped.
pub async fn reap(mut tx: MutationTx, id: JobId, stale_after: TimeDelta) -> Result<bool> {
    let row = tx
        .lock_one(id.0, ObjectType::Job, LockType::NoKeyUpdate)
        .await?;
    let old: Object<Job> = to_object(row)?;
    let Some(owner) = old.spec.state.owner() else {
        return Ok(false);
    };
    let runner = objects::Entity::find_by_id(owner.0).one(tx.conn()).await?;
    let alive = match runner {
        Some(r) if ObjectType::from(r.r#type) == ObjectType::Runner => {
            to_object::<Runner>(r)?.spec.is_online(tx.now, stale_after)
        }
        _ => false,
    };
    if alive {
        return Ok(false);
    }
    let mut new = old.spec.clone();
    if !finalize_lost_job(&mut new, tx.now) {
        return Ok(false);
    }
    debug_assert!(validate_job_update(&old, &old.name, &new, &Actor::Server).is_ok());
    stage_job_update(&mut tx, &old, old.name.clone(), new)?;
    deps::propagate(&mut tx, id).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn get(db: &DatabaseConnection, id: JobId) -> Result<Object<Job>> {
    let row = objects::Entity::find_by_id(id.0)
        .one(db)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("job {id}")))?;
    if ObjectType::from(row.r#type) != ObjectType::Job {
        return Err(ServerError::not_found(format!("job {id}")));
    }
    Ok(to_object(row)?)
}
