//! Gates: reading what they ask, submitting them, asking again and timing out (plan 26).

use std::collections::{BTreeSet, HashMap};

use metor_ci_starlark::{Described, MAIN, Program, SpecSource, Specs};
use metor_ci_types::api::{CreateGate, CreateJob, Form, GateSubmitted, Preview, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::gate::{Gate, Prefill, Submission};
use metor_ci_types::plan::{Block, BlockSpec};
use metor_ci_types::spec::{Input, InputKind, JobSpec, SpecOutput};
use metor_ci_types::{Actor, Job, JobId, JobState, Object, Principal, ProjectId};
use serde_json::{Map, Value as Json, json};
use sqlx::{PgConnection, PgPool};

use super::job::{self, Created, GateSetup, Origin};
use super::spec::{self, blocking};
use super::{children, preview};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// Reads what calling `entry` of `program` asks for, with each spec block pinned to the current
/// revision of the spec it names in `project` (D296). Fails if one names no spec.
pub async fn describe(
    conn: &mut PgConnection,
    project: ProjectId,
    program: &str,
    entry: &str,
) -> Result<Described> {
    let program = Program::new(program).with_entry(entry);
    let first = {
        let program = program.clone();
        blocking(move || program.describe()).await?
    };
    let names: BTreeSet<String> = spec_blocks(&first.inputs)
        .map(|(s, _)| s.name.clone())
        .collect();
    if names.is_empty() {
        return Ok(first);
    }
    let mut specs = Specs::new();
    for name in names {
        let spec = conn
            .find_ref_in::<JobSpec>(Some(project), &Ref::Name(name.clone()))
            .await?
            .ok_or_else(|| {
                ServerError::api(
                    Code::SpecInvalid,
                    format!("a block runs the spec {name:?}, which this project doesn't have"),
                )
            })?;
        specs.insert(name, SpecSource::from(&spec));
    }
    blocking(move || program.with_specs(specs).describe()).await
}

/// Every spec a block of `inputs` runs, with the block.
fn spec_blocks(inputs: &[Input]) -> impl Iterator<Item = (&BlockSpec, &Block)> {
    inputs
        .iter()
        .filter_map(|i| match &i.kind {
            InputKind::Stages { blocks, .. } => Some(blocks),
            _ => None,
        })
        .flatten()
        .filter_map(|b| Some((b.spec.as_ref()?, b)))
}

/// The specs the blocks of stored `inputs` are pinned to. A deleted one is left out, which fails
/// only the plans that use it.
pub(super) async fn pinned(conn: &mut PgConnection, inputs: &[Input]) -> Result<Specs> {
    let mut specs = Specs::new();
    for (spec, block) in spec_blocks(inputs) {
        let Some(pin) = spec.pin else {
            continue;
        };
        let program: Option<String> = sqlx::query_scalar(sql::SPEC_REVISION_PROGRAM)
            .bind(pin.spec.0)
            .bind(i32::try_from(pin.revision).unwrap_or(i32::MAX))
            .fetch_optional(&mut *conn)
            .await?;
        if let Some(program) = program {
            specs.insert(
                spec.name.clone(),
                SpecSource {
                    pin,
                    program,
                    inputs: block.inputs.clone(),
                    dynamic: block.dynamic,
                },
            );
        }
    }
    Ok(specs)
}

/// What each gate of `output` asks, by its key. Gates that call the same function share one
/// reading of it.
pub(super) async fn setups(
    conn: &mut PgConnection,
    project: ProjectId,
    output: &SpecOutput,
    mut prefills: HashMap<u32, Prefill>,
) -> Result<HashMap<u32, GateSetup>> {
    let mut read: HashMap<(&str, &str), Described> = HashMap::new();
    let mut out = HashMap::new();
    for j in output.walk() {
        let Some(gate) = &j.job.gate else { continue };
        let key = (gate.program.as_str(), gate.entry.as_str());
        let asks = match read.get(&key) {
            Some(d) => d.clone(),
            None => {
                let d = describe(conn, project, key.0, key.1).await?;
                read.insert(key, d.clone());
                d
            }
        };
        let prefill = prefills.remove(&j.key);
        out.insert(j.key, GateSetup { asks, prefill });
    }
    Ok(out)
}

/// What the gates of a replayed run open on (D290): the submissions given to the run's gates `jobs`,
/// matched by name and function, in order.
pub(super) async fn replayed_prefills(
    conn: &mut PgConnection,
    jobs: &[JobId],
    output: &SpecOutput,
) -> Result<HashMap<u32, Prefill>> {
    let gates: Vec<_> = output
        .walk()
        .into_iter()
        .filter_map(|j| Some((j.key, j.job.name.as_deref(), j.job.gate.as_ref()?)))
        .collect();
    if gates.is_empty() {
        return Ok(HashMap::new());
    }
    let mut asked: Vec<(Object<Job>, bool)> = Vec::new();
    for id in jobs {
        if let Some(job) = conn.find::<Job>(*id).await?
            && job.spec.gate.is_some()
        {
            asked.push((job, false));
        }
    }
    let mut out = HashMap::new();
    for (key, name, gate) in gates {
        let found = asked.iter_mut().find(|(job, used)| {
            !used
                && Some(job.name.as_str()) == name
                && job
                    .spec
                    .gate
                    .as_ref()
                    .is_some_and(|g| g.entry == gate.entry)
        });
        if let Some((job, used)) = found {
            *used = true;
            if let Some(p) = job.spec.gate.as_ref().and_then(|g| g.next_prefill(job.id)) {
                out.insert(key, p);
            }
        }
    }
    Ok(out)
}

/// What a gate's function receives as `ctx`. A required gate also knows the run it belongs to.
async fn context(conn: &mut PgConnection, job: &Object<Job>, gate: &Gate) -> Result<Json> {
    let mut ctx = json!({
        "gate": {"id": job.id, "name": job.name, "depends_on": job.spec.depends_on},
        "values": gate.values,
    });
    if let Some(run) = job.spec.spec_run {
        ctx["run"] = json!({"number": run.number});
        if let Some(spec) = conn.find::<JobSpec>(run.spec).await? {
            ctx["spec"] = json!({"name": spec.name, "revision": run.revision});
        }
    }
    Ok(ctx)
}

/// The gate of `job`, if it is open.
fn open_gate(job: &Object<Job>) -> Result<&Gate> {
    let Some(gate) = &job.spec.gate else {
        return Err(not_a_gate(job.id));
    };
    if !matches!(job.spec.state, JobState::AwaitingInput { .. }) {
        return Err(metor_ci_types::api::ApiError::new(
            Code::GateNotOpen,
            format!("gate {} is {}", job.id, job.spec.state.kind()),
        )
        .with_details(json!({ "state": job.spec.state.kind() }))
        .into());
    }
    Ok(gate)
}

fn not_a_gate(id: JobId) -> ServerError {
    ServerError::api(Code::BadGate, format!("job {id} isn't a gate"))
}

fn project_of(job: &Object<Job>) -> Result<ProjectId> {
    job.project
        .ok_or_else(|| ServerError::api(Code::Internal, "the job has no project"))
}

/// The gate's program, entered at its function, with its spec blocks' pinned specs.
async fn program(conn: &mut PgConnection, gate: &Gate) -> Result<Program> {
    Ok(Program::new(&gate.program)
        .with_entry(&gate.entry)
        .with_specs(pinned(conn, &gate.inputs).await?))
}

/// Calls the gate's function with `args`.
async fn evaluate(
    conn: &mut PgConnection,
    job: &Object<Job>,
    gate: &Gate,
    args: Map<String, Json>,
) -> Result<metor_ci_starlark::Run> {
    let ctx = context(conn, job, gate).await?;
    let program = program(conn, gate).await?;
    blocking(move || program.run(&args, &ctx)).await
}

/// `POST /jobs/{id}/submit`: calls the gate's function with `args` and creates the jobs it
/// returns as the gate's children, in one transaction. The gate is locked throughout, so only
/// the first submission counts. An error leaves it open.
pub async fn submit(
    mut tx: Tx,
    id: JobId,
    args: Map<String, Json>,
    by: Principal,
) -> Result<GateSubmitted> {
    let old = tx.lock::<Job>(id, LockMode::NoKeyUpdate, None).await?;
    let gate = open_gate(&old)?;
    let project = project_of(&old)?;
    let ran = evaluate(tx.conn(), &old, gate, args).await?;
    let origin = Origin {
        trigger: None,
        created_by: Some(by.clone()),
        spec_run: old.spec.spec_run,
        gate: None,
    };
    let jobs = spec::create_tree(
        &mut tx,
        project,
        &ran.output,
        Some(id),
        &origin,
        HashMap::new(),
    )
    .await?;

    let submission = Submission {
        args: ran.args,
        submitted_by: by,
        submitted_at: tx.now,
    };
    // Optional gates are roots, so they aren't children to wait for.
    let has_children = ran.output.jobs.iter().any(|j| !is_optional(&j.job));
    let mut submitted = old.spec.clone();
    submitted.submit(submission, has_children);
    let new = tx.update(&old, old.name.clone(), &submitted).await?;
    let finished = if has_children {
        // Children that were skipped at once, for a failed job they depend on, won't settle it.
        children::settle(&mut tx, id).await?
    } else {
        Some(new)
    };
    if let Some(job) = finished {
        children::finished_late(&mut tx, job).await?;
    }
    tx.commit().await?;
    Ok(GateSubmitted {
        jobs,
        printed: ran.printed,
    })
}

fn is_optional(req: &CreateJob) -> bool {
    req.gate.as_ref().is_some_and(|g| g.optional)
}

/// `POST /jobs/{id}/preview`: what [`submit`] would create with `args` (D295).
pub async fn preview(
    pool: &PgPool,
    id: JobId,
    args: Map<String, Json>,
    stale_after: chrono::TimeDelta,
) -> Result<Preview> {
    let mut conn = pool.acquire().await?;
    let job = conn.get::<Job>(id).await?;
    let gate = open_gate(&job)?;
    let project = project_of(&job)?;
    let ran = evaluate(&mut conn, &job, gate, args).await?;
    Ok(Preview {
        jobs: preview::places(&mut conn, project, &ran.output, stale_after).await?,
        printed: ran.printed,
    })
}

/// `POST /jobs/{id}/form`: what the gate asks for with `args` so far (D300).
pub async fn form(pool: &PgPool, id: JobId, args: Map<String, Json>) -> Result<Form> {
    let mut conn = pool.acquire().await?;
    let job = conn.get::<Job>(id).await?;
    let program = program(&mut conn, open_gate(&job)?).await?;
    blocking(move || program.form(&args)).await
}

/// `POST /jobs/{id}/rerun`: asks gate `id`'s question again in a new optional gate, which opens
/// on the old submission (D290, D291). It reads the program again, so spec blocks are pinned to
/// their specs' current revisions.
pub async fn rerun(mut tx: Tx, id: JobId, by: Principal) -> Result<Object<Job>> {
    // Keeps the gate, and the jobs it depends on, until the new one exists.
    let old = tx.lock::<Job>(id, LockMode::Share, None).await?;
    let Some(gate) = &old.spec.gate else {
        return Err(not_a_gate(id));
    };
    if gate.submission.is_none() && !old.spec.state.is_terminal() {
        return Err(ServerError::api(
            Code::BadGate,
            format!("gate {id} hasn't been submitted yet"),
        ));
    }
    let mut depends_on = Vec::new();
    for d in &old.spec.depends_on {
        // A finished job may have been deleted since.
        if tx.conn().find::<Job>(*d).await?.is_some() {
            depends_on.push(*d);
        }
    }
    let project = project_of(&old)?;
    let described = describe(tx.conn(), project, &gate.program, &gate.entry).await?;
    let req = CreateJob {
        metadata: old.spec.metadata.clone(),
        name: Some(old.name.clone()),
        tasks: Vec::new(),
        gate: Some(CreateGate {
            optional: true,
            ..CreateGate::from(gate)
        }),
        depends_on,
        parent: None,
        runner_selector: Default::default(),
        allow_failure: false,
        queue: None,
        state: None,
    };
    let origin = Origin {
        created_by: Some(by),
        gate: Some(GateSetup {
            asks: described,
            prefill: gate.next_prefill(id),
        }),
        ..Origin::default()
    };
    tx.restart_lock_order();
    let created = job::create_in(&mut tx, project, &Actor::Server, req, origin).await?;
    let Created::Job(job) = created else {
        return Err(ServerError::api(Code::Internal, "a gate joined a queue"));
    };
    tx.commit().await?;
    Ok(*job)
}

/// Cancels gate `id` if it has been open for its timeout (D289), re-checked after locking so a
/// submission in between wins. Returns whether it did.
pub async fn expire(mut tx: Tx, id: JobId) -> Result<bool> {
    let job = tx.lock::<Job>(id, LockMode::NoKeyUpdate, None).await?;
    let JobState::AwaitingInput { since } = job.spec.state else {
        return Ok(false);
    };
    let timeout = job.spec.gate.as_ref().and_then(|g| g.timeout_secs);
    let open_for = (tx.now - since).num_seconds();
    if !timeout.is_some_and(|t| u64::try_from(open_for).is_ok_and(|o| o >= t)) {
        return Ok(false);
    }
    tx.restart_lock_order();
    children::cancel_many(&mut tx, &[id]).await?;
    tx.commit().await?;
    Ok(true)
}

/// [`describe`] for a spec, entered at `main`.
pub async fn describe_spec(
    conn: &mut PgConnection,
    project: ProjectId,
    program: &str,
) -> Result<Described> {
    describe(conn, project, program, MAIN).await
}
