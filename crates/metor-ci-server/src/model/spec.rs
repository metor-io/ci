//! JobSpecs: CRUD with revisions, runs that create a spec program's tree of jobs, and
//! re-runs.
//!
//! A spec's program is evaluated by `metor-ci-starlark` on the blocking pool. Saving runs only
//! the module's top level, to read the inputs. A run evaluates `main` inside the run's
//! transaction, after taking the spec's advisory lock, so the number `ctx.run.number` shows is
//! the one the run gets.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use metor_ci_starlark as starlark;
use metor_ci_types::api::{
    CreateJobSpec, Form, Preview, Put, RunCancelled, RunCreated, SpecChecked,
};
use metor_ci_types::codes::Code;
use metor_ci_types::gate::Prefill;
use metor_ci_types::spec::{
    JobSpec, RunTrigger, SpecJob, SpecOutput, SpecRevision, SpecRun, SpecRunRef,
};
use metor_ci_types::validate::{
    UpdateOutcome, ValidationError, Violation, validate_job_spec_create, validate_job_spec_update,
};
use metor_ci_types::{Actor, JobId, JobSpecId, Metadata, Object, Principal, ProjectId, Trigger};
use serde_json::{Map, Value as Json, json};
use sqlx::{PgConnection, PgExecutor, PgPool, Row, postgres::PgRow};

use super::job::{self, Created, Origin};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// A starlark failure as an API error.
pub fn starlark_error(e: starlark::Error) -> ServerError {
    match e {
        starlark::Error::Syntax(m) | starlark::Error::Invalid(m) => {
            ValidationError::from(Violation::new("/program", Code::SpecInvalid, m)).into()
        }
        starlark::Error::Failed(m) => ServerError::api(Code::SpecFailed, m),
        starlark::Error::Limit(m) => ServerError::api(Code::SpecLimit, m),
        starlark::Error::Output(m) => ServerError::api(Code::BadSpecOutput, m),
        starlark::Error::Args(problems) => ValidationError {
            violations: problems
                .into_iter()
                .map(|p| {
                    Violation::new(
                        format!("/args/{}", p.input),
                        Code::BadArgs,
                        format!("{} {}", p.input, p.message),
                    )
                })
                .collect(),
        }
        .into(),
    }
}

/// Runs `f` on the blocking pool, since evaluation is CPU-bound.
pub(crate) async fn blocking<R: Send + 'static>(
    f: impl FnOnce() -> std::result::Result<R, starlark::Error> + Send + 'static,
) -> Result<R> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ServerError::api(Code::Internal, format!("evaluation panicked: {e}")))?
        .map_err(starlark_error)
}

/// `POST /projects/{p}/job_specs`, with the program already described.
pub async fn create(
    mut tx: Tx,
    project: ProjectId,
    req: CreateJobSpec,
    described: starlark::Described,
    saved_by: Principal,
) -> Result<Object<JobSpec>> {
    let (name, mut spec) = req.into_parts();
    validate_job_spec_create(&name, &spec)?;
    spec.inputs = described.inputs;
    spec.dynamic = described.dynamic;
    spec.metadata = described.metadata;
    spec.revision = 1;
    let obj = super::insert_named_in(&mut tx, Some(project), "spec", name, &spec).await?;
    save_revision(&mut tx, &obj, &saved_by).await?;
    tx.commit().await?;
    Ok(obj)
}

async fn save_revision(tx: &mut Tx, spec: &Object<JobSpec>, by: &Principal) -> Result<()> {
    let by =
        serde_json::to_value(by).map_err(|e| ServerError::api(Code::Internal, e.to_string()))?;
    let rev = i32::try_from(spec.spec.revision).unwrap_or(i32::MAX);
    sqlx::query(sql::INSERT_SPEC_REVISION)
        .bind(spec.id.0)
        .bind(rev)
        .bind(&spec.spec.program)
        .bind(by)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// `PUT /job_specs/{ref}`: admins only. A changed program gets the next revision, with the
/// inputs and metadata read from it; the body's `inputs`, `revision` and `metadata` are the
/// server's to set.
pub async fn update(
    mut tx: Tx,
    actor: &Actor,
    id: JobSpecId,
    put: Put<JobSpec>,
    described: Option<starlark::Described>,
    saved_by: Principal,
) -> Result<Object<JobSpec>> {
    let expected = super::precondition(&put)?;
    let old = tx
        .lock::<JobSpec>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    let name = put.name.unwrap_or_else(|| old.name.clone());
    let mut spec = put.spec;
    if validate_job_spec_update(&old, &name, &spec, actor)? == UpdateOutcome::NoOp {
        return Ok(old);
    }
    let changed = spec.program != old.spec.program;
    let read = match (changed, described) {
        (true, Some(d)) => d,
        (true, None) => {
            super::gate::describe_spec(tx.conn(), project_of(&old)?, &spec.program).await?
        }
        (false, _) => starlark::Described {
            inputs: old.spec.inputs.clone(),
            dynamic: old.spec.dynamic,
            metadata: old.spec.metadata.clone(),
        },
    };
    (spec.inputs, spec.dynamic, spec.metadata) = (read.inputs, read.dynamic, read.metadata);
    spec.revision = old.spec.revision + u32::from(changed);
    spec.last_run = old.spec.last_run;
    let new = tx.update(&old, name, &spec).await?;
    if changed {
        save_revision(&mut tx, &new, &saved_by).await?;
    }
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /job_specs/{ref}`. Its revisions and runs go with it; the jobs its runs created
/// stay, still naming it.
pub async fn delete(mut tx: Tx, id: JobSpecId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<JobSpec>(id, LockMode::Update, expected).await?;
    let hooks: Vec<i64> = sqlx::query_scalar(sql::SPEC_WEBHOOKS)
        .bind(id.0)
        .fetch_all(tx.conn())
        .await?;
    if !hooks.is_empty() {
        return Err(metor_ci_types::api::ApiError::new(
            Code::SpecInUse,
            format!("webhooks still run spec {}", old.name),
        )
        .with_details(json!({ "webhooks": hooks }))
        .into());
    }
    tx.delete(&old).await?;
    tx.commit().await
}

/// Who asked for a run, and what the run's jobs hang under.
#[derive(Clone, Debug)]
pub struct RunOrigin {
    pub trigger: RunTrigger,
    pub created_by: Option<Principal>,
}

impl RunOrigin {
    /// A job token's runs create their tree under its job.
    fn parent(&self) -> Option<JobId> {
        match self.trigger {
            RunTrigger::Job { job_id } => Some(job_id),
            _ => None,
        }
    }

    /// The jobs' own trigger: a webhook run's jobs keep its delivery.
    fn job_trigger(&self) -> Option<Trigger> {
        match self.trigger {
            RunTrigger::Webhook {
                webhook_id,
                delivery_id,
            } => Some(Trigger::Webhook {
                webhook_id,
                delivery_id,
            }),
            _ => None,
        }
    }
}

/// A spec's current program, with the specs its blocks were pinned to when it was saved.
async fn program(conn: &mut PgConnection, spec: &Object<JobSpec>) -> Result<starlark::Program> {
    let specs = super::gate::pinned(conn, &spec.spec.inputs).await?;
    Ok(starlark::Program::new(&spec.spec.program).with_specs(specs))
}

fn project_of(spec: &Object<JobSpec>) -> Result<ProjectId> {
    spec.project
        .ok_or_else(|| ServerError::api(Code::Internal, "spec has no project"))
}

/// The context a program's `main` may take as `ctx`.
fn context(spec: &Object<JobSpec>, number: u64, origin: &RunOrigin) -> Json {
    json!({
        "spec": {"name": spec.name, "revision": spec.spec.revision},
        "run": {"number": number},
        "trigger": origin.trigger,
    })
}

/// `POST /job_specs/{ref}/runs`: evaluates the spec with `args` and creates the jobs.
pub async fn run(
    mut tx: Tx,
    spec_id: JobSpecId,
    args: Map<String, Json>,
    origin: RunOrigin,
) -> Result<RunCreated> {
    let (spec, number) = begin_run(&mut tx, spec_id).await?;
    let ctx = context(&spec, number, &origin);
    let program = program(tx.conn(), &spec).await?;
    let evaluated = blocking(move || program.run(&args, &ctx)).await?;
    finish_run(
        tx,
        &spec,
        number,
        spec.spec.revision,
        evaluated.args,
        &evaluated.output,
        evaluated.printed,
        origin,
        None,
        HashMap::new(),
    )
    .await
}

/// `POST /job_specs/{ref}/runs/{n}/rerun`: replays run `n`'s jobs exactly, or with `latest`
/// evaluates the newest revision with its arguments.
pub async fn rerun(
    mut tx: Tx,
    spec_id: JobSpecId,
    of: u64,
    latest: bool,
    origin: RunOrigin,
) -> Result<RunCreated> {
    let (spec, number) = begin_run(&mut tx, spec_id).await?;
    let (old, output) = load_run(tx.conn(), spec_id, of)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("run {of} of spec {}", spec.name)))?;
    if !latest {
        let prefills = super::gate::replayed_prefills(tx.conn(), &old.jobs, &output).await?;
        return finish_run(
            tx,
            &spec,
            number,
            old.revision,
            old.args,
            &output,
            Vec::new(),
            origin,
            Some(of),
            prefills,
        )
        .await;
    }
    let ctx = context(&spec, number, &origin);
    let program = program(tx.conn(), &spec).await?;
    let args = old.args.clone();
    let evaluated = blocking(move || program.run(&args, &ctx)).await?;
    let prefills = super::gate::replayed_prefills(tx.conn(), &old.jobs, &evaluated.output).await?;
    finish_run(
        tx,
        &spec,
        number,
        spec.spec.revision,
        evaluated.args,
        &evaluated.output,
        evaluated.printed,
        origin,
        Some(of),
        prefills,
    )
    .await
}

/// `POST /job_specs/{ref}/preview`: the jobs a run with `args` would create (D295).
pub async fn preview(
    pool: &PgPool,
    spec_id: JobSpecId,
    args: Map<String, Json>,
    origin: &RunOrigin,
    stale_after: chrono::TimeDelta,
) -> Result<Preview> {
    let mut conn = pool.acquire().await?;
    let spec = conn.get::<JobSpec>(spec_id).await?;
    let number: i64 = sqlx::query_scalar(sql::NEXT_SPEC_RUN)
        .bind(spec_id.0)
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or(1);
    let ctx = context(&spec, u64::try_from(number).unwrap_or(1), origin);
    let program = program(&mut conn, &spec).await?;
    let ran = blocking(move || program.run(&args, &ctx)).await?;
    let project = project_of(&spec)?;
    Ok(Preview {
        jobs: super::preview::places(&mut conn, project, &ran.output, stale_after).await?,
        printed: ran.printed,
    })
}

/// `POST /job_specs/{ref}/form`: what the spec asks for with `args` so far (D300).
pub async fn form(pool: &PgPool, spec_id: JobSpecId, args: Map<String, Json>) -> Result<Form> {
    let mut conn = pool.acquire().await?;
    let spec = conn.get::<JobSpec>(spec_id).await?;
    let program = program(&mut conn, &spec).await?;
    blocking(move || program.form(&args)).await
}

/// Takes the spec's run lock, shares a row lock on the spec, and reads its next run number.
async fn begin_run(tx: &mut Tx, spec_id: JobSpecId) -> Result<(Object<JobSpec>, u64)> {
    sqlx::query(sql::SPEC_RUN_LOCK)
        .bind(spec_id.0)
        .execute(tx.conn())
        .await?;
    let spec = tx.lock::<JobSpec>(spec_id, LockMode::Share, None).await?;
    let number: i64 = sqlx::query_scalar(sql::NEXT_SPEC_RUN)
        .bind(spec_id.0)
        .fetch_optional(tx.conn())
        .await?
        .unwrap_or(1);
    Ok((spec, u64::try_from(number).unwrap_or(1)))
}

#[allow(clippy::too_many_arguments)]
async fn finish_run(
    mut tx: Tx,
    spec: &Object<JobSpec>,
    number: u64,
    revision: u32,
    args: Map<String, Json>,
    output: &SpecOutput,
    printed: Vec<String>,
    origin: RunOrigin,
    rerun_of: Option<u64>,
    prefills: HashMap<u32, Prefill>,
) -> Result<RunCreated> {
    let job_origin = Origin {
        trigger: origin.job_trigger(),
        created_by: origin.created_by.clone(),
        spec_run: Some(SpecRunRef {
            spec: spec.id,
            revision,
            number,
        }),
        gate: None,
    };
    let project = project_of(spec)?;
    let parent = origin.parent();
    let jobs = create_tree(&mut tx, project, output, parent, &job_origin, prefills).await?;
    let created_at: DateTime<Utc> = sqlx::query_scalar(sql::INSERT_SPEC_RUN)
        .bind(spec.id.0)
        .bind(i64::try_from(number).unwrap_or(i64::MAX))
        .bind(i32::try_from(revision).unwrap_or(i32::MAX))
        .bind(Json::Object(args.clone()))
        .bind(to_json(output))
        .bind(to_json(&origin.trigger))
        .bind(origin.created_by.as_ref().map(to_json))
        .bind(to_json(&jobs))
        .bind(rerun_of.map(|n| i64::try_from(n).unwrap_or(i64::MAX)))
        .bind(to_json(&output.metadata))
        .fetch_optional(tx.conn())
        .await?
        .ok_or_else(|| ServerError::api(Code::Internal, "recording the run returned nothing"))?;
    tx.commit().await?;
    Ok(RunCreated {
        run: SpecRun {
            metadata: output.metadata.clone(),
            spec: spec.id,
            number,
            revision,
            args,
            trigger: origin.trigger,
            created_by: origin.created_by,
            created_at,
            jobs,
            rerun_of,
        },
        printed,
    })
}

/// A value for one of the run row's JSON columns. These types always serialize.
fn to_json<T: serde::Serialize>(v: &T) -> Json {
    serde_json::to_value(v).unwrap_or(Json::Null)
}

/// Creates a run's jobs: parents before children and dependencies before dependents, each
/// through the ordinary create path. Returns their ids, top-level jobs first.
///
/// A job with a queue may wait as a queue entry, which has no id yet, so it may have no
/// children or dependents in the run.
///
/// An optional gate is a root job even under `parent`. `prefills` has the submissions gates open on,
/// by key.
pub(crate) async fn create_tree(
    tx: &mut Tx,
    project: ProjectId,
    output: &SpecOutput,
    parent: Option<JobId>,
    origin: &Origin,
    prefills: HashMap<u32, Prefill>,
) -> Result<Vec<JobId>> {
    let mut parent_of: HashMap<u32, u32> = HashMap::new();
    fn parents(jobs: &[SpecJob], above: Option<u32>, out: &mut HashMap<u32, u32>) {
        for j in jobs {
            if let Some(p) = above {
                out.insert(j.key, p);
            }
            parents(&j.children, Some(j.key), out);
        }
    }
    parents(&output.jobs, None, &mut parent_of);
    let all = output.walk();
    let needed: std::collections::HashSet<u32> = all
        .iter()
        .flat_map(|j| j.after.iter().copied())
        .chain(parent_of.values().copied())
        .collect();
    for j in &all {
        if j.job.queue.is_some() && needed.contains(&j.key) {
            return Err(ServerError::api(
                Code::BadSpecOutput,
                format!(
                    "job {:?} names a queue, so it may wait without an id; it can't have \
                     children or dependents in the same run",
                    j.job.name.as_deref().unwrap_or("job")
                ),
            ));
        }
    }
    let mut gates = super::gate::setups(tx.conn(), project, output, prefills).await?;
    // Kahn's algorithm over parent and `after` edges, in tree order.
    let mut created: HashMap<u32, Option<JobId>> = HashMap::new();
    let mut pending: Vec<&SpecJob> = all.clone();
    while !pending.is_empty() {
        let ready = pending.iter().position(|j| {
            j.after.iter().all(|a| created.contains_key(a))
                && parent_of
                    .get(&j.key)
                    .is_none_or(|p| created.contains_key(p))
        });
        let Some(at) = ready else {
            return Err(ServerError::api(
                Code::BadSpecOutput,
                "the run's jobs depend on each other in a cycle",
            ));
        };
        let j = pending.remove(at);
        let id_of = |k: &u32| created.get(k).copied().flatten();
        let mut req = j.job.clone();
        req.parent = match parent_of.get(&j.key) {
            Some(p) => id_of(p),
            None => parent,
        };
        let creator = req.parent.map_or(Actor::Server, Actor::Job);
        if req.gate.as_ref().is_some_and(|g| g.optional) {
            req.parent = None;
        }
        req.depends_on.extend(j.after.iter().filter_map(id_of));
        // The parent and dependencies are usually jobs this loop just inserted.
        tx.restart_lock_order();
        let origin = Origin {
            gate: gates.remove(&j.key),
            ..origin.clone()
        };
        let id = match job::create_in(tx, project, &creator, req, origin).await? {
            Created::Job(job) => Some(job.id),
            Created::Enqueued(_) => None,
        };
        created.insert(j.key, id);
    }
    Ok(all
        .iter()
        .filter_map(|j| created.get(&j.key).copied().flatten())
        .collect())
}

/// A stored run and its output.
async fn load_run<'e>(
    exec: impl PgExecutor<'e>,
    spec: JobSpecId,
    number: u64,
) -> Result<Option<(SpecRun, SpecOutput)>> {
    let n = i64::try_from(number).unwrap_or(i64::MAX);
    let Some(row) = sqlx::query(sql::SPEC_RUN)
        .bind(spec.0)
        .bind(n)
        .fetch_optional(exec)
        .await?
    else {
        return Ok(None);
    };
    let output: Json = row.try_get(3)?;
    let output = serde_json::from_value(output).map_err(corrupt)?;
    Ok(Some((run_of(spec, &row)?, output)))
}

fn corrupt(e: serde_json::Error) -> ServerError {
    ServerError::api(Code::DbCorruptPayload, e.to_string())
}

fn run_of(spec: JobSpecId, row: &PgRow) -> Result<SpecRun> {
    let number: i64 = row.try_get(0)?;
    let revision: i32 = row.try_get(1)?;
    let args: Json = row.try_get(2)?;
    let trigger: Json = row.try_get(4)?;
    let created_by: Option<Json> = row.try_get(5)?;
    let jobs: Json = row.try_get(7)?;
    let rerun_of: Option<i64> = row.try_get(8)?;
    let metadata: Json = row.try_get(9)?;
    Ok(SpecRun {
        metadata: serde_json::from_value(metadata).map_err(corrupt)?,
        spec,
        number: u64::try_from(number).unwrap_or_default(),
        revision: u32::try_from(revision).unwrap_or_default(),
        args: serde_json::from_value(args).map_err(corrupt)?,
        trigger: serde_json::from_value(trigger).map_err(corrupt)?,
        created_by: created_by
            .map(serde_json::from_value)
            .transpose()
            .map_err(corrupt)?,
        created_at: row.try_get(6)?,
        jobs: serde_json::from_value(jobs).map_err(corrupt)?,
        rerun_of: rerun_of.and_then(|n| u64::try_from(n).ok()),
    })
}

/// `GET /job_specs/{ref}/runs/{n}`.
pub async fn get_run(pool: &PgPool, spec: JobSpecId, number: u64) -> Result<SpecRun> {
    load_run(pool, spec, number)
        .await?
        .map(|(run, _)| run)
        .ok_or_else(|| ServerError::not_found(format!("run {number}")))
}

/// `POST /job_specs/{ref}/runs/{n}/cancel`: cancels every unfinished job of the run, children
/// that joined it included (D169), and removes its entries still waiting in queues (D179).
///
/// The run's jobs and their subtrees are cancelled in one pass, so a job that is both in the
/// run and below another of its jobs is cancelled once.
pub async fn cancel_run(mut tx: Tx, spec: JobSpecId, number: u64) -> Result<RunCancelled> {
    let n = i64::try_from(number).unwrap_or(i64::MAX);
    if load_run(tx.conn(), spec, number).await?.is_none() {
        return Err(ServerError::not_found(format!("run {number}")));
    }
    let ids: Vec<i64> = sqlx::query_scalar(sql::CANCELLABLE_RUN_JOBS)
        .bind(spec.0)
        .bind(n)
        .fetch_all(tx.conn())
        .await?;
    let ids: Vec<JobId> = ids.into_iter().map(JobId).collect();
    let cancelled = RunCancelled {
        jobs: super::children::cancel_many(&mut tx, &ids).await?,
        entries: super::children::drop_run_entries(&mut tx, spec, number).await?,
    };
    tx.commit().await?;
    Ok(cancelled)
}

/// `PATCH /job_specs/{ref}/runs/{n}/metadata`: merges `patch` into the run's metadata.
/// The run's row is locked for the merge and its `updated_at` bumped.
pub async fn merge_run_metadata(
    mut tx: Tx,
    spec: JobSpecId,
    number: u64,
    patch: &Metadata,
) -> Result<SpecRun> {
    let n = i64::try_from(number).unwrap_or(i64::MAX);
    let current: Json = sqlx::query_scalar(sql::SPEC_RUN_METADATA_FOR_UPDATE)
        .bind(spec.0)
        .bind(n)
        .fetch_optional(tx.conn())
        .await?
        .ok_or_else(|| ServerError::not_found(format!("run {number}")))?;
    let mut metadata: Metadata = serde_json::from_value(current).map_err(corrupt)?;
    metadata.merge(patch);
    if let Some(problem) = metadata.problem() {
        return Err(
            ValidationError::from(Violation::new("/metadata", Code::BadMetadata, problem)).into(),
        );
    }
    sqlx::query(sql::SET_SPEC_RUN_METADATA)
        .bind(spec.0)
        .bind(n)
        .bind(to_json(&metadata))
        .execute(tx.conn())
        .await?;
    let (run, _) = load_run(tx.conn(), spec, number)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("run {number}")))?;
    tx.commit().await?;
    Ok(run)
}

/// `GET /job_specs/{ref}/runs`: newest first, `before` a number, at most `limit`.
pub async fn runs(
    pool: &PgPool,
    spec: JobSpecId,
    before: Option<u64>,
    meta: &metor_ci_types::metadata::MetaFilter,
    limit: u32,
) -> Result<metor_ci_types::api::SpecRunList> {
    let before = before.map_or(i64::MAX, |b| i64::try_from(b).unwrap_or(i64::MAX));
    let any = || Json::Object(Default::default());
    let [strings, typed] = meta.containment().unwrap_or_else(|| [any(), any()]);
    let rows = sqlx::query(sql::SPEC_RUNS)
        .bind(spec.0)
        .bind(before)
        .bind(i64::from(limit) + 1)
        .bind(strings)
        .bind(typed)
        .fetch_all(pool)
        .await?;
    let mut items: Vec<SpecRun> = rows
        .iter()
        .map(|r| run_of(spec, r))
        .collect::<Result<_>>()?;
    let next_before = (items.len() > limit as usize).then(|| {
        items.truncate(limit as usize);
        items.last().map(|r| r.number)
    });
    Ok(metor_ci_types::api::SpecRunList {
        items,
        next_before: next_before.flatten(),
    })
}

/// `GET /job_specs/{ref}/revisions`, newest first.
pub async fn revisions(pool: &PgPool, spec: JobSpecId) -> Result<Vec<SpecRevision>> {
    let rows = sqlx::query(sql::SPEC_REVISIONS)
        .bind(spec.0)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|r| {
            let revision: i32 = r.try_get(0)?;
            let saved_by: Option<Json> = r.try_get(3)?;
            Ok(SpecRevision {
                revision: u32::try_from(revision).unwrap_or_default(),
                program: r.try_get(1)?,
                saved_at: r.try_get(2)?,
                saved_by: saved_by
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(corrupt)?,
            })
        })
        .collect()
}

/// `POST /job_specs/check`: what a program declares and, with `args`, what it would create.
pub async fn check(program: String, args: Map<String, Json>) -> Result<SpecChecked> {
    blocking(move || {
        let program = starlark::Program::new(program);
        program.describe()?;
        let inputs = program.form(&args)?.inputs;
        let ctx = json!({"spec": {"name": "check", "revision": 0}, "run": {"number": 0},
                         "trigger": {"kind": "manual"}});
        let run = program.run(&args, &ctx)?;
        Ok(SpecChecked {
            inputs,
            output: run.output,
            printed: run.printed,
        })
    })
    .await
}
