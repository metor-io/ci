//! `metor-ci gate`: creating, listing, previewing and submitting gates (plan 26).

use std::collections::HashMap;

use metor_ci_types::api::{CreateGate, CreateJob, JobFilter};
use metor_ci_types::{JobId, JobStateKind};
use serde_json::{Map, Value};

use super::{job, list_page, spec};
use crate::args::{GateCmd, GateCreateArgs, Paging};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::input::{self, parse_kv};
use crate::output::{JobList, PreviewOut};
use crate::style::{ACCENT, OK};

pub async fn run(ctx: &Ctx, cmd: GateCmd) -> Result<u8> {
    match cmd {
        GateCmd::Create(a) => create(ctx, a).await,
        GateCmd::List {
            all_projects,
            paging,
        } => list(ctx, all_projects, &paging).await,
        GateCmd::Submit {
            id,
            args,
            prefilled,
            preview,
            follow,
        } => {
            let client = ctx.client()?;
            let job = client.jobs().get(id).await?;
            let Some(gate) = &job.spec.gate else {
                return Err(CliError::Usage(format!("job #{id} isn't a gate")));
            };
            let base = match &gate.prefill {
                Some(p) if prefilled => p.args.clone(),
                None if prefilled => {
                    return Err(CliError::Usage(format!(
                        "gate #{id} has no earlier submission to start from"
                    )));
                }
                _ => Map::new(),
            };
            let api = client.jobs();
            let asks = spec::Asks::new(&gate.inputs, gate.dynamic, spec::Asker::Gate(&api, id));
            let args = spec::collect_args(ctx, asks, base, &args).await?;
            if preview {
                let preview = client.jobs().preview(id, args).await?;
                ctx.p.print(&PreviewOut(preview))?;
                return Ok(0);
            }
            let submitted = client.jobs().submit_gate(id, args).await?;
            for line in &submitted.printed {
                ctx.p.status(line.clone());
            }
            let created = match submitted.jobs.len() {
                0 => "no jobs".to_owned(),
                _ => format!("created {}", crate::follow::id_list(&submitted.jobs)),
            };
            let pretty = format!(
                " {} submitted {:?} (#{id}): {created}",
                ctx.p.paint_out(OK, "✓"),
                job.name
            );
            let raw: Vec<String> = submitted.jobs.iter().map(JobId::to_string).collect();
            ctx.p.object_line(&submitted, pretty, raw.join("\n"))?;
            // The gate waits for its jobs, so following it covers them.
            job::follow_created(ctx, &client, client.jobs().get(id).await?, follow).await
        }
        GateCmd::Rerun { id } => {
            let gate = ctx.client()?.jobs().rerun(id).await?;
            let pretty = format!(
                " {} asked {:?} again as gate {}",
                ctx.p.paint_out(OK, "✓"),
                gate.name,
                ctx.p.paint_out(ACCENT, format!("#{}", gate.id))
            );
            ctx.p.object_line(&gate, pretty, gate.id)?;
            Ok(0)
        }
    }
}

async fn create(ctx: &Ctx, a: GateCreateArgs) -> Result<u8> {
    let mut values = Map::new();
    for v in &a.values {
        let (name, value) = parse_kv(v)?;
        values.insert(name, Value::String(value));
    }
    let gate = CreateGate {
        program: input::read_source(&a.file)?,
        entry: a.entry,
        values,
        optional: a.optional,
        timeout_secs: a.timeout.map(|t| t.as_secs_f64().ceil().max(1.0) as u64),
    };
    let req = CreateJob {
        metadata: Default::default(),
        name: Some(a.name),
        tasks: Vec::new(),
        gate: Some(gate),
        depends_on: a.depends_on,
        parent: None,
        runner_selector: Default::default(),
        allow_failure: false,
        queue: None,
        state: None,
    };
    job::submit(ctx, req, a.no_parent, a.follow).await
}

async fn list(ctx: &Ctx, all_projects: bool, paging: &Paging) -> Result<u8> {
    let client = ctx.client()?;
    let filter = JobFilter {
        state: Some(vec![JobStateKind::AwaitingInput]),
        ..JobFilter::default()
    };
    let api = if all_projects {
        client.jobs()
    } else {
        ctx.in_project(&client).jobs()
    };
    let projects = match all_projects && ctx.p.is_pretty() {
        true => Some(ctx.project_names(&client).await),
        false => None,
    };
    ctx.p.print(&JobList {
        jobs: list_page(&api, filter, paging).await?,
        runners: HashMap::new(),
        projects,
    })?;
    Ok(0)
}
