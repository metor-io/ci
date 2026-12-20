//! Job create, update, delete, and reap operations, including queue admission and slot release.

use chrono::TimeDelta;
use metor_ci_types::api::{ApiError, CreateJob, Enqueued, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::derive::Readiness;
use metor_ci_types::stamp::stamp_job_update;
use metor_ci_types::validate::{
    UpdateOutcome, validate_job_create, validate_job_delete, validate_job_update,
};
use metor_ci_types::{
    Actor, Job, JobId, JobState, Metadata, Object, Principal, ProjectId, Queue, QueueEntry,
    QueueEntryId, Runner, TaskKey, Trigger, ValidationError, Violation,
};
use serde_json::json;

use super::{children, queue};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// What a `POST /jobs` produced.
#[derive(Debug)]
pub enum Created {
    /// The job exists: it had no queue, took a free slot, or shares its parent's slot.
    Job(Box<Object<Job>>),
    /// The job waits in its queue as an entry.
    Enqueued(Enqueued),
}

impl Created {
    /// The created job, or `None` if it was enqueued.
    pub fn into_job(self) -> Option<Object<Job>> {
        match self {
            Self::Job(job) => Some(*job),
            Self::Enqueued(_) => None,
        }
    }
}

/// Where a job came from, recorded on it or on its queue entry. Server-set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    /// The controller that created it.
    pub trigger: Option<Trigger>,
    /// The caller that created it.
    pub created_by: Option<Principal>,
    /// The spec run that created it.
    pub spec_run: Option<metor_ci_types::spec::SpecRunRef>,
    /// What a gate asks, if the caller has read it already.
    pub gate: Option<GateSetup>,
}

/// The server-set parts of a new gate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GateSetup {
    /// Read from the gate's program by [`gate::describe`](super::gate::describe).
    pub inputs: Vec<metor_ci_types::spec::Input>,
    pub prefill: Option<metor_ci_types::gate::Prefill>,
}

/// [`create_with`] in the `default` project, without an origin: a shorthand for tests and
/// tools that don't care about projects.
pub async fn create(mut tx: Tx, actor: &Actor, req: CreateJob) -> Result<Created> {
    let project = super::project::default_id(tx.conn()).await?;
    create_with(tx, project, actor, req, Origin::default()).await
}

/// `POST /projects/{p}/jobs`: validates, then inserts the job with its initial state from
/// dependencies, or, for a job with a queue, admits it to a free slot or enqueues it. Its
/// parent, dependencies and queue must all be in `project` (D162).
pub async fn create_with(
    mut tx: Tx,
    project: ProjectId,
    actor: &Actor,
    req: CreateJob,
    origin: Origin,
) -> Result<Created> {
    let created = create_in(&mut tx, project, actor, req, origin).await?;
    tx.commit().await?;
    Ok(created)
}

/// [`create_with`] inside the caller's transaction, which commits.
pub async fn create_in(
    tx: &mut Tx,
    project: ProjectId,
    actor: &Actor,
    mut req: CreateJob,
    origin: Origin,
) -> Result<Created> {
    // A job token's parent defaults to its own job, before validation. An optional gate is a
    // root, so it depends on the job instead, unless it names others (D291).
    if let (Actor::Job(n), None) = (actor, req.parent) {
        if !req.gate.as_ref().is_some_and(|g| g.optional) {
            req.parent = Some(*n);
        } else if req.depends_on.is_empty() {
            req.depends_on.push(*n);
        }
    }
    // The spec stores the queue by id. A name is looked up in the project; an id from another
    // project is refused as crossing (D162).
    if let Some(r) = &req.queue {
        let found = match r {
            Ref::Id(_) => tx.conn().find_ref(r).await?,
            Ref::Name(_) => tx.conn().find_ref_in(Some(project), r).await?,
        };
        let id = match found {
            Some(q) if q.project != Some(project) => {
                return Err(ValidationError::from(super::crossing("/queue", "queue", r)).into());
            }
            Some(q) => q.id,
            None => {
                let v = Violation::new("/queue", Code::UnknownQueue, format!("no queue {r}"));
                return Err(ValidationError::from(v).into());
            }
        };
        req.queue = Some(Ref::Id(id));
    }
    let (name, mut job) = req.clone().into_parts();
    job.trigger = origin.trigger;
    job.created_by = origin.created_by.clone();
    // An optional gate is outside the run, which it must not hold up or fail (D288).
    job.spec_run = origin.spec_run.filter(|_| !job.is_optional_gate());
    validate_job_create(&name, &job, actor)?;
    if let Some(gate) = &mut job.gate {
        let setup = match origin.gate {
            Some(setup) => setup,
            None => GateSetup {
                inputs: super::gate::describe(tx.conn(), project, &gate.program, &gate.entry)
                    .await?
                    .inputs,
                prefill: None,
            },
        };
        gate.inputs = setup.inputs;
        gate.prefill = setup.prefill;
    }

    // Referenced jobs are locked FOR SHARE and the queue FOR NO KEY UPDATE, all in ascending
    // id order.
    let mut refs: Vec<i64> = job
        .depends_on
        .iter()
        .map(|d| d.0)
        .chain(job.parent.map(|p| p.0))
        .collect();
    refs.sort_unstable();
    refs.dedup();
    let split = job
        .queue
        .map_or(refs.len(), |q| refs.partition_point(|&r| r < q.0));
    let mut jobs = tx.lock_many::<Job>(&refs[..split], LockMode::Share).await?;
    let locked_queue = match job.queue {
        Some(q) => Some(tx.lock::<Queue>(q, LockMode::NoKeyUpdate, None).await?),
        None => None,
    };
    jobs.extend(tx.lock_many::<Job>(&refs[split..], LockMode::Share).await?);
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
    for (i, d) in job.depends_on.iter().enumerate() {
        if jobs.iter().any(|j| j.id == *d && j.spec.is_optional_gate()) {
            missing.push(Violation::new(
                format!("/depends_on/{i}"),
                Code::BadGate,
                format!("nothing can wait for the optional gate {d}"),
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
    // Children and dependencies stay in their project (D162).
    for (i, d) in job.depends_on.iter().enumerate() {
        if jobs
            .iter()
            .any(|j| j.id == *d && j.project != Some(project))
        {
            missing.push(super::crossing(&format!("/depends_on/{i}"), "job", d));
        }
    }
    if let Some(p) = job.parent
        && jobs.iter().any(|j| j.id == p && j.project != Some(project))
    {
        missing.push(super::crossing("/parent", "job", &p));
    }
    ValidationError::check(missing)?;
    check_no_ancestor_dependency(tx, &job).await?;
    // A child joins its parent's spec run, so the run holds every job below the ones it
    // created.
    if job.spec_run.is_none()
        && let Some(p) = job.parent
    {
        job.spec_run = jobs
            .iter()
            .find(|j| j.id == p)
            .and_then(|j| j.spec.spec_run);
    }

    let Some(q) = locked_queue else {
        let deps = job
            .depends_on
            .iter()
            .filter_map(|d| jobs.iter().find(|j| j.id == *d))
            .map(|j| &j.spec);
        job.apply_readiness(Readiness::of(deps), tx.now);
        let job = tx.insert(Some(project), name, &job).await?;
        return Ok(Created::Job(Box::new(job)));
    };

    // A child of a job in the same queue runs under its ancestor's slot.
    let inherits = matches!(actor, Actor::Job(n) if jobs.iter().any(|j| {
        j.id == *n && j.spec.queue == Some(q.id) && !j.spec.state.is_terminal()
    }));
    if inherits {
        let job = tx.insert(Some(project), name, &job).await?;
        return Ok(Created::Job(Box::new(job)));
    }
    if q.spec.admits_directly() {
        let job = tx.insert(Some(project), name, &job).await?;
        let mut spec = q.spec.clone();
        spec.active.push(job.id);
        tx.update(&q, q.name.clone(), &spec).await?;
        return Ok(Created::Job(Box::new(job)));
    }
    let now = tx.now;
    let mut spec = q.spec.clone();
    let updated = tx
        .update_at_seq(&q, q.name.clone(), |seq| {
            spec.entries.push(QueueEntry {
                id: QueueEntryId(seq),
                job: req,
                trigger: origin.trigger,
                created_by: origin.created_by,
                spec_run: job.spec_run,
                enqueued_at: now,
            });
            spec
        })
        .await?;
    let entry = updated
        .spec
        .entries
        .last()
        .map_or(QueueEntryId(0), |e| e.id);
    Ok(Created::Enqueued(Enqueued {
        queue_id: q.id,
        entry_id: entry,
        position: updated.spec.entries.len() as u32,
    }))
}

/// `PUT /jobs/{id}`: version check, stamp, validate, reconcile, propagate.
pub async fn update(mut tx: Tx, actor: &Actor, id: JobId, put: Put<Job>) -> Result<Object<Job>> {
    let expected = super::precondition(&put)?;
    // A write that finishes a job in a queue frees its slot, so lock the queue before the job
    // when it preserves ascending id order. `queue` is immutable, so either this matches the job's
    // queue or validation fails; any out-of-order queue is locked late in `release_slot`.
    let locked_queue = match put.spec.queue {
        Some(q) if put.spec.would_finish() && q.0 < id.0 => queue::lock(&mut tx, q).await?,
        _ => None,
    };
    let old = tx
        .lock::<Job>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    stamp_job_update(&old.spec, &mut spec, tx.now);
    if validate_job_update(&old, &name, &spec, actor)? == UpdateOutcome::NoOp {
        return Ok(old);
    }
    let cancelled_now = !matches!(
        old.spec.state,
        JobState::Cancelled { .. } | JobState::Cancelling { .. }
    ) && matches!(
        spec.state,
        JobState::Cancelled { .. } | JobState::Cancelling { .. }
    );
    if spec.reconcile(tx.now).became_terminal
        && children::has_unfinished_children(&mut tx, id).await?
    {
        spec.wait_for_children();
    }
    let new = tx.update(&old, name, &spec).await?;
    if cancelled_now {
        children::cancel_subtree(&mut tx, id).await?;
    }
    if new.spec.state.is_terminal() {
        // `cancel_subtree` may have updated the same queue (dropping child entries or releasing
        // cancelled children's slots), so discard the pre-cancel snapshot and re-read it.
        let locked_queue = if cancelled_now { None } else { locked_queue };
        children::finished(&mut tx, new.clone(), locked_queue).await?;
    }
    tx.commit().await?;
    Ok(new)
}

/// `PATCH /jobs/{id}/metadata` and `PATCH /jobs/{id}/tasks/{key}/metadata`: merges `patch`
/// into the job's or one task's metadata. A merge bumps the version and emits the job's
/// event like any write; it doesn't change state, so it is allowed in every state.
pub async fn merge_metadata(
    mut tx: Tx,
    id: JobId,
    task: Option<&TaskKey>,
    patch: &Metadata,
) -> Result<Object<Job>> {
    let old = tx.lock::<Job>(id, LockMode::NoKeyUpdate, None).await?;
    let mut spec = old.spec.clone();
    let (target, path) = match task {
        None => (&mut spec.metadata, "/metadata".to_owned()),
        Some(key) => {
            let ix = spec
                .tasks
                .iter()
                .position(|t| &t.id == key)
                .ok_or_else(|| ServerError::not_found(format!("task {key}")))?;
            (
                &mut spec.tasks[ix].metadata,
                format!("/tasks/{ix}/metadata"),
            )
        }
    };
    target.merge(patch);
    if let Some(problem) = target.problem() {
        return Err(ValidationError::from(Violation::new(path, Code::BadMetadata, problem)).into());
    }
    if spec == old.spec {
        return Ok(old);
    }
    let new = tx.update(&old, old.name.clone(), &spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /jobs/{id}`: only terminal jobs without unfinished dependents.
pub async fn delete(mut tx: Tx, id: JobId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Job>(id, LockMode::Update, expected).await?;
    let dependents = drop_open_gates(&mut tx, id).await?;
    if let Err(e) = validate_job_delete(&old, &dependents) {
        let err = match e.code() {
            Code::JobNotTerminal => ApiError::new(Code::JobNotTerminal, e.to_string())
                .with_details(json!({"state": old.spec.state.kind()})),
            _ => ApiError::new(Code::JobHasDependents, e.to_string())
                .with_details(json!({"ids": dependents})),
        };
        return Err(err.into());
    }
    super::artifact::delete_for_job(&mut tx, id).await?;
    tx.delete(&old).await?;
    tx.commit().await
}

/// Deletes the optional gates that wait on finished job `id` and were never submitted, and returns
/// its other unfinished dependents. Such a gate only offers something to do with the job, so it
/// goes with it instead of keeping it (plan 26 §3).
async fn drop_open_gates(tx: &mut Tx, id: JobId) -> Result<Vec<JobId>> {
    loop {
        // One page at a time; deleting the gates makes room for the next.
        let ids: Vec<i64> = sqlx::query_scalar(sql::NONTERMINAL_DEPENDENTS)
            .bind(id.0)
            .fetch_all(tx.conn())
            .await?;
        let dependents = tx
            .lock_many_unordered::<Job>(&ids, LockMode::Update)
            .await?;
        let (gates, others): (Vec<_>, Vec<_>) = dependents.into_iter().partition(|j| {
            j.spec
                .gate
                .as_ref()
                .is_some_and(|g| g.optional && g.submission.is_none())
        });
        if !others.is_empty() || gates.is_empty() {
            return Ok(others.iter().map(|j| j.id).collect());
        }
        for gate in gates {
            tx.delete(&gate).await?;
        }
    }
}

/// The reaper: fails a job whose runner is gone or stale, re-checked after locking so a heartbeat
/// in between spares it. Returns whether it reaped.
pub async fn reap(mut tx: Tx, id: JobId, stale_after: TimeDelta) -> Result<bool> {
    let queue_id = tx.conn().find::<Job>(id).await?.and_then(|j| j.spec.queue);
    let locked_queue = match queue_id {
        Some(q) => queue::lock(&mut tx, q).await?,
        None => None,
    };
    let old = tx.lock::<Job>(id, LockMode::NoKeyUpdate, None).await?;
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
    if children::has_unfinished_children(&mut tx, id).await? {
        spec.wait_for_children();
    }
    debug_assert!(validate_job_update(&old, &old.name, &spec, &Actor::Server).is_ok());
    let new = tx.update(&old, old.name.clone(), &spec).await?;
    if new.spec.state.is_terminal() {
        children::finished(&mut tx, new, locked_queue).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// How many parents up [`check_no_ancestor_dependency`] looks.
const MAX_ANCESTORS: usize = 1000;

/// Refuses a job that depends on one of its ancestors: the ancestor waits for it, so
/// neither would ever finish.
async fn check_no_ancestor_dependency(tx: &mut Tx, job: &Job) -> Result<()> {
    let Some(mut next) = job.parent.filter(|_| !job.depends_on.is_empty()) else {
        return Ok(());
    };
    let mut violations = Vec::new();
    for _ in 0..MAX_ANCESTORS {
        if let Some(i) = job.depends_on.iter().position(|d| *d == next) {
            violations.push(Violation::new(
                format!("/depends_on/{i}"),
                Code::DependsOnAncestor,
                format!("job {next} is an ancestor of this job and waits for it"),
            ));
        }
        // `parent` is immutable, so the chain can be read without locks.
        match tx
            .conn()
            .find::<Job>(next)
            .await?
            .and_then(|j| j.spec.parent)
        {
            Some(p) => next = p,
            None => break,
        }
    }
    ValidationError::check(violations).map_err(Into::into)
}
