//! Dependent-job propagation (plan 03 §5).

use std::collections::BTreeSet;

use metor_ci_types::derive::{DepOutcome, apply_readiness, job_readiness};
use metor_ci_types::{Job, JobId, JobState, Object, ObjectType};
use sea_orm::EntityTrait;
use sea_orm::sea_query::LockType;

use super::ids;
use super::job::stage_job_update;
use crate::db::convert::to_object;
use crate::db::entities::objects;
use crate::db::sql;
use crate::db::tx::{MutationTx, Result};

const CLOSURE_CAP: i64 = 10_000;

/// Re-evaluates blocked dependents of a job that just became terminal (staged in the overlay).
pub async fn propagate(tx: &mut MutationTx, finished: JobId) -> Result<()> {
    let poisoned = tx
        .overlay
        .get(&finished.0)
        .is_some_and(|j| j.spec.dep_outcome() == DepOutcome::Poisoned);
    let query = if poisoned {
        sql::BLOCKED_DEPENDENT_CLOSURE
    } else {
        sql::BLOCKED_DIRECT_DEPENDENTS
    };
    let first = ids(
        tx.conn(),
        query,
        vec![finished.0.into(), CLOSURE_CAP.into()],
    )
    .await?;
    let mut rows = tx.lock_many(&first, LockType::NoKeyUpdate).await?;
    let seen: BTreeSet<i64> = first.iter().copied().collect();
    let extra: Vec<i64> = ids(
        tx.conn(),
        query,
        vec![finished.0.into(), CLOSURE_CAP.into()],
    )
    .await?
    .into_iter()
    .filter(|i| !seen.contains(i))
    .collect();
    if !extra.is_empty() {
        rows.extend(
            tx.lock_many_unordered(&extra, LockType::NoKeyUpdate)
                .await?,
        );
        rows.sort_by_key(|r| r.id);
    }
    for row in rows {
        let old: Object<Job> = to_object(row)?;
        if old.spec.state != JobState::Blocked {
            continue;
        }
        let mut deps = Vec::with_capacity(old.spec.depends_on.len());
        for d in &old.spec.depends_on {
            deps.push(dep_spec(tx, *d).await?);
        }
        let mut new = old.spec.clone();
        if apply_readiness(&mut new, job_readiness(deps.iter().flatten()), tx.now) {
            stage_job_update(tx, &old, old.name.clone(), new)?;
        }
    }
    Ok(())
}

/// A dependency's latest state: staged in this transaction, else read without a lock.
async fn dep_spec(tx: &MutationTx, id: JobId) -> Result<Option<Job>> {
    if let Some(o) = tx.overlay.get(&id.0) {
        return Ok(Some(o.spec.clone()));
    }
    let row = objects::Entity::find_by_id(id.0).one(tx.conn()).await?;
    Ok(match row {
        Some(r) if ObjectType::from(r.r#type) == ObjectType::Job => Some(to_object::<Job>(r)?.spec),
        _ => None,
    })
}
