//! Parents and their child jobs: a parent whose tasks finish waits for its children,
//! settles to the worse of its own and their outcomes, and cancelling it cancels its subtree.
//!
//! A job that finishes locks its parent before reading the parent's other children, and a parent
//! whose tasks finish reads its children after locking itself. Under read committed, whichever of
//! the two commits second sees the other's write, so a parent is never left waiting with no
//! unfinished children.

use metor_ci_types::{Job, JobId, JobSpecId, JobState, Object, Queue};

use super::{deps, queue};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::Result;

/// The most descendants one cancel reaches.
const SUBTREE_CAP: i64 = 10_000;

/// Whether job `id` has a child that hasn't finished: a non-terminal job, or a queue entry not
/// yet popped. The caller holds `id` locked.
pub async fn has_unfinished_children(tx: &mut Tx, id: JobId) -> Result<bool> {
    if sqlx::query_scalar::<_, i64>(sql::NONTERMINAL_CHILD)
        .bind(id.0)
        .fetch_optional(tx.conn())
        .await?
        .is_some()
    {
        return Ok(true);
    }
    Ok(sqlx::query_scalar::<_, i64>(sql::QUEUES_WITH_CHILD_ENTRY)
        .bind(id.0)
        .fetch_optional(tx.conn())
        .await?
        .is_some())
}

/// Runs what follows a job becoming terminal, for `first` and every job that becomes terminal
/// in turn: unblocks or skips its dependents, releases its queue slot, and settles its parent.
/// `locked_queue` is `first`'s queue when the caller locked it up front.
pub async fn finished(
    tx: &mut Tx,
    first: Object<Job>,
    locked_queue: Option<Object<Queue>>,
) -> Result<()> {
    finished_from(tx, first, locked_queue, true).await
}

/// [`finished`] for a parent settled out of id order, such as by a queue entry's removal.
pub async fn finished_late(tx: &mut Tx, job: Object<Job>) -> Result<()> {
    finished_from(tx, job, None, false).await
}

/// [`finished`], for a job that may finish after the transaction locked higher ids: `in_order`
/// is false for the jobs a cancel cascade or a settled parent finished.
async fn finished_from(
    tx: &mut Tx,
    first: Object<Job>,
    mut locked_queue: Option<Object<Queue>>,
    in_order: bool,
) -> Result<()> {
    let first_id = first.id;
    let mut done = vec![first];
    while let Some(job) = done.pop() {
        let late = !in_order || job.id != first_id;
        done.extend(deps::propagate(tx, &job, late).await?);
        release_slot(tx, locked_queue.take(), &job).await?;
        if let Some(parent) = job.spec.parent {
            done.extend(settle(tx, parent).await?);
        }
    }
    Ok(())
}

/// Settles job `id` if it is waiting and has no unfinished children left. Locks it out of id
/// order, since the caller holds a child; a deadlock is retried by `with_retry`. Returns the
/// settled job, or `None` if it is gone or stays as it was.
pub async fn settle(tx: &mut Tx, id: JobId) -> Result<Option<Object<Job>>> {
    let Some(old) = tx
        .lock_many_unordered::<Job>(&[id.0], LockMode::NoKeyUpdate)
        .await?
        .pop()
    else {
        // A parent may be deleted while its children run.
        return Ok(None);
    };
    if !matches!(old.spec.state, JobState::Waiting { .. })
        || has_unfinished_children(tx, id).await?
    {
        return Ok(None);
    }
    let mut child_failed = false;
    let unsuccessful: Vec<i64> = sqlx::query_scalar(sql::UNSUCCESSFUL_CHILDREN)
        .bind(id.0)
        .fetch_all(tx.conn())
        .await?;
    for child in unsuccessful {
        if let Some(c) = tx.conn().find::<Job>(JobId(child)).await? {
            child_failed |= c.spec.fails_parent();
        }
    }
    let mut spec = old.spec.clone();
    spec.settle(child_failed, tx.now);
    Ok(Some(tx.update(&old, old.name.clone(), &spec).await?))
}

/// Removes the entries of run `number` of `spec` from every queue, then pops into any freed
/// room. Returns how many it removed.
pub async fn drop_run_entries(tx: &mut Tx, spec_id: JobSpecId, number: u64) -> Result<u32> {
    let n = i64::try_from(number).unwrap_or(i64::MAX);
    let ids: Vec<i64> = sqlx::query_scalar(sql::QUEUES_WITH_RUN_ENTRY)
        .bind(spec_id.0)
        .bind(n)
        .fetch_all(tx.conn())
        .await?;
    let mut removed = 0;
    for q in tx
        .lock_many_unordered::<Queue>(&ids, LockMode::NoKeyUpdate)
        .await?
    {
        let mut spec = q.spec.clone();
        let before = spec.entries.len();
        let of_run = |e: &metor_ci_types::QueueEntry| {
            e.spec_run
                .is_some_and(|r| r.spec == spec_id && r.number == number)
        };
        spec.entries.retain(|e| !of_run(e));
        removed += (before - spec.entries.len()) as u32;
        queue::settle(tx, &q, spec).await?;
    }
    Ok(removed)
}

/// Cancels the non-terminal subtree of job `root`, which this transaction just cancelled, with
/// the form each job's state needs, and drops the queue entries of children not yet popped.
/// The jobs that became terminal go through [`finished`].
pub async fn cancel_subtree(tx: &mut Tx, root: JobId) -> Result<()> {
    cancel_trees(tx, &[root], &[]).await.map(|_| ())
}

/// Cancels jobs `ids` and their non-terminal subtrees in one pass, as cancelling each would
/// (D51, D118), such as every job of a spec run. Returns how many of `ids` it changed: finished
/// and cancelling jobs are left alone.
///
/// Every job is locked up front in ascending id order, descendants included, so the cascades
/// never lock a row below one they already hold.
pub async fn cancel_many(tx: &mut Tx, ids: &[JobId]) -> Result<u32> {
    cancel_trees(tx, ids, ids).await
}

/// The non-terminal descendants of every job in `roots`, ascending and without duplicates.
async fn descendants(tx: &mut Tx, roots: &[JobId]) -> Result<Vec<i64>> {
    let mut all = std::collections::BTreeSet::new();
    for root in roots {
        let found: Vec<i64> = sqlx::query_scalar(sql::NONTERMINAL_DESCENDANTS)
            .bind(root.0)
            .bind(SUBTREE_CAP)
            .fetch_all(tx.conn())
            .await?;
        all.extend(found);
    }
    Ok(all.into_iter().collect())
}

/// Cancels `cancel` and the non-terminal subtrees of `roots`, which include them. The jobs of
/// `roots` not in `cancel` were already cancelled by the caller. Returns how many of `cancel`
/// changed.
async fn cancel_trees(tx: &mut Tx, roots: &[JobId], cancel: &[JobId]) -> Result<u32> {
    let mut first = descendants(tx, roots).await?;
    first.extend(cancel.iter().map(|id| id.0));
    first.sort_unstable();
    first.dedup();
    let mut jobs = tx.lock_many::<Job>(&first, LockMode::NoKeyUpdate).await?;
    // Children created between the scan and the lock.
    let extra: Vec<i64> = descendants(tx, roots)
        .await?
        .into_iter()
        .filter(|i| first.binary_search(i).is_err())
        .collect();
    if !extra.is_empty() {
        jobs.extend(
            tx.lock_many_unordered::<Job>(&extra, LockMode::NoKeyUpdate)
                .await?,
        );
    }
    let mut ended = Vec::new();
    let mut parents: Vec<JobId> = roots.to_vec();
    let mut changed = 0;
    for old in jobs {
        parents.push(old.id);
        let Some(state) = cancelled(&old.spec.state, tx.now) else {
            continue;
        };
        if cancel.contains(&old.id) {
            changed += 1;
        }
        let mut spec = old.spec.clone();
        spec.state = state;
        spec.reconcile(tx.now);
        let new = tx.update(&old, old.name.clone(), &spec).await?;
        if new.spec.state.is_terminal() {
            ended.push(new);
        }
    }
    parents.sort_unstable();
    parents.dedup();
    for parent in parents {
        drop_child_entries(tx, parent).await?;
    }
    for job in ended {
        finished_from(tx, job, None, false).await?;
    }
    Ok(changed)
}

/// The state that cancels a job in `state`, or `None` if it is finished or already cancelling.
fn cancelled(state: &JobState, now: chrono::DateTime<chrono::Utc>) -> Option<JobState> {
    match state {
        JobState::Blocked
        | JobState::Pending
        | JobState::AwaitingInput { .. }
        | JobState::Waiting { .. } => {
            let mut s = JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: now,
            };
            s.inherit_run(state);
            Some(s)
        }
        JobState::Claimed { runner_id, .. } | JobState::Running { runner_id, .. } => {
            let mut s = JobState::Cancelling {
                runner_id: *runner_id,
                started_at: None,
                requested_at: now,
            };
            s.inherit_run(state);
            Some(s)
        }
        _ => None,
    }
}

/// Removes the queue entries whose job's parent is `parent`, then pops into any freed room.
async fn drop_child_entries(tx: &mut Tx, parent: JobId) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(sql::QUEUES_WITH_CHILD_ENTRY)
        .bind(parent.0)
        .fetch_all(tx.conn())
        .await?;
    for q in tx
        .lock_many_unordered::<Queue>(&ids, LockMode::NoKeyUpdate)
        .await?
    {
        let mut spec = q.spec.clone();
        spec.entries.retain(|e| e.job.parent != Some(parent));
        queue::settle(tx, &q, spec).await?;
    }
    Ok(())
}

/// Releases the queue slot of `job`, which just finished, and pops into it. Uses the queue
/// locked up front when there is one, otherwise locks it late.
async fn release_slot(tx: &mut Tx, locked: Option<Object<Queue>>, job: &Object<Job>) -> Result<()> {
    let Some(qid) = job.spec.queue else {
        return Ok(());
    };
    let queue = match locked {
        Some(q) if q.id == qid => Some(q),
        _ => {
            tracing::debug!(job = %job.id, "job finished without its queue locked first");
            queue::lock_late(tx, qid).await?
        }
    };
    match queue {
        Some(q) => queue::release(tx, &q, job.id).await,
        None => Ok(()),
    }
}
