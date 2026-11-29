//! Dependent-job propagation (plan 03 §5).

use std::collections::BTreeSet;

use metor_ci_types::derive::{DepOutcome, Readiness};
use metor_ci_types::{Job, JobState, Object};
use sea_orm::sea_query::LockType;

use crate::db::{ObjectQueries, Tx, sql};
use crate::error::Result;

const CLOSURE_CAP: i64 = 10_000;

/// Re-evaluates the blocked dependents of `finished`, a job this transaction just made terminal.
/// Returns the dependents it skipped, which are now terminal too.
///
/// `late` is for a job that finished as a consequence of another, such as a parent its last child
/// settled (D116): the transaction already holds higher ids, so the dependents are locked out of
/// order and a deadlock is retried by `with_retry`.
pub async fn propagate(
    tx: &mut Tx,
    finished: &Object<Job>,
    late: bool,
) -> Result<Vec<Object<Job>>> {
    let query = if finished.spec.dep_outcome() == DepOutcome::Poisoned {
        sql::BLOCKED_DEPENDENT_CLOSURE
    } else {
        sql::BLOCKED_DIRECT_DEPENDENTS
    };
    let params = || vec![finished.id.0.into(), CLOSURE_CAP.into()];
    let first = tx.conn().ids(query, params()).await?;
    let mut dependents = if late {
        tx.lock_many_unordered::<Job>(&first, LockType::NoKeyUpdate)
            .await?
    } else {
        tx.lock_many::<Job>(&first, LockType::NoKeyUpdate).await?
    };
    // Dependents created between the scan and the lock (plan 03 §5.2).
    let seen: BTreeSet<i64> = first.into_iter().collect();
    let extra: Vec<i64> = tx
        .conn()
        .ids(query, params())
        .await?
        .into_iter()
        .filter(|i| !seen.contains(i))
        .collect();
    if !extra.is_empty() {
        dependents.extend(
            tx.lock_many_unordered::<Job>(&extra, LockType::NoKeyUpdate)
                .await?,
        );
        dependents.sort_by_key(|j| j.id);
    }
    let mut skipped = Vec::new();
    for old in dependents {
        if old.spec.state != JobState::Blocked {
            continue;
        }
        // Reads inside the transaction see the jobs it has already updated.
        let mut deps = Vec::with_capacity(old.spec.depends_on.len());
        for &d in &old.spec.depends_on {
            deps.extend(tx.conn().find::<Job>(d).await?.map(|j| j.spec));
        }
        let mut spec = old.spec.clone();
        if spec.apply_readiness(Readiness::of(&deps), tx.now) {
            let new = tx.update(&old, old.name.clone(), &spec).await?;
            if new.spec.state.is_terminal() {
                skipped.push(new);
            }
        }
    }
    Ok(skipped)
}
