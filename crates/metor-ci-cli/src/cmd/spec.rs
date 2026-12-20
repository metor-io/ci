//! `spec` commands: apply, list, get, delete, run, rerun, runs, revisions, check.

use std::borrow::Cow;
use std::path::Path;

use metor_ci_client::{Api, Client, Mutate};
use metor_ci_types::api::{CreateJobSpec, JobSpecFilter, Ref, RunCreated, RunPage};
use metor_ci_types::spec::{Input, InputKind, JobSpec};
use metor_ci_types::{Job, JobId, JobSpecId, Object};
use serde_json::{Map, Value};

use super::{job, list_page};
use crate::args::{FollowOpts, SpecCmd};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::follow::{self, Mode};
use crate::input::{self, parse_kv};
use crate::output::{PreviewOut, RevisionsOut, RunOut, RunsOut, SpecCheckOut, SpecList, SpecView};

pub async fn run(ctx: &Ctx, cmd: SpecCmd) -> Result<u8> {
    match cmd {
        SpecCmd::List { name, paging } => {
            let client = ctx.client()?;
            let specs = list_page(
                &ctx.in_project(&client).job_specs(),
                JobSpecFilter {
                    name,
                    ..JobSpecFilter::default()
                },
                &paging,
            )
            .await?;
            ctx.p.print(&SpecList(specs))?;
            Ok(0)
        }
        SpecCmd::Get { spec, program } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let spec = specs.job_specs().get(Ref::parse(name)).await?;
            ctx.p.print(&SpecView { spec, program })?;
            Ok(0)
        }
        SpecCmd::Apply {
            file,
            name,
            description,
        } => apply(ctx, &file, name, description).await,
        SpecCmd::Delete { specs, yes } => {
            let client = ctx.client()?;
            super::delete_named(
                ctx,
                &ctx.in_project(&client).job_specs(),
                &specs,
                yes,
                "spec",
                |s| format!("Delete spec {} (#{})?", s.name, s.id),
            )
            .await
        }
        SpecCmd::Run {
            spec,
            args,
            preview,
            follow,
        } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let spec = specs.job_specs().get(Ref::parse(name)).await?;
            let api = specs.job_specs();
            let asks = Asks::new(
                &spec.spec.inputs,
                spec.spec.dynamic,
                Asker::Spec(&api, spec.id),
            );
            let args = collect_args(ctx, asks, Map::new(), &args).await?;
            if preview {
                let preview = specs.job_specs().preview(spec.id, args).await?;
                ctx.p.print(&PreviewOut(preview))?;
                return Ok(0);
            }
            let created = specs.job_specs().run(spec.id, args).await?;
            finish(ctx, &client, &spec.name, created, follow).await
        }
        SpecCmd::Rerun {
            spec,
            run,
            latest,
            follow,
        } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let spec = specs.job_specs().get(Ref::parse(name)).await?;
            let created = specs.job_specs().rerun(spec.id, run, latest).await?;
            finish(ctx, &client, &spec.name, created, follow).await
        }
        SpecCmd::Cancel { spec, run } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let spec = specs.job_specs().get(Ref::parse(name)).await?;
            let done = specs.job_specs().cancel_run(spec.id, run).await?;
            let entries = match done.entries {
                0 => String::new(),
                1 => ", 1 queue entry".to_string(),
                n => format!(", {n} queue entries"),
            };
            let pretty = format!(
                "{} {} #{run}: {} {}{entries}",
                ctx.p.paint_out(crate::style::ACCENT, "⊘"),
                spec.name,
                done.jobs,
                if done.jobs == 1 { "job" } else { "jobs" },
            );
            ctx.p
                .object_line(&done, pretty, format!("{}\t{}", done.jobs, done.entries))?;
            Ok(0)
        }
        SpecCmd::Runs {
            spec,
            limit,
            before,
            meta,
        } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let spec = specs.job_specs().get(Ref::parse(name)).await?;
            let runs = specs
                .job_specs()
                .runs(
                    spec.id,
                    &RunPage {
                        limit: Some(limit),
                        before,
                        meta: meta.into_iter().collect(),
                    },
                )
                .await?;
            ctx.p.print(&RunsOut {
                spec: spec.name,
                runs: runs.items,
            })?;
            Ok(0)
        }
        SpecCmd::Revisions { spec, show } => {
            let client = ctx.client()?;
            let (specs, name) = ctx.locate(&client, &spec);
            let revisions = specs.job_specs().revisions(Ref::parse(name)).await?.items;
            match show {
                Some(n) => {
                    let rev = revisions
                        .into_iter()
                        .find(|r| r.revision == n)
                        .ok_or_else(|| CliError::Usage(format!("{spec} has no revision {n}")))?;
                    print!("{}", rev.program);
                }
                None => ctx.p.print(&RevisionsOut(revisions))?,
            }
            Ok(0)
        }
        SpecCmd::Check { file, args } => {
            let program = input::read_source(&file)?;
            let program = metor_ci_starlark::Program::new(program);
            let described = program.describe()?;
            let asks = Asks::new(
                &described.inputs,
                described.dynamic,
                Asker::Program(&program),
            );
            let args = collect_args(ctx, asks, Map::new(), &args).await?;
            let inputs = program.form(&args)?.inputs;
            let ctx_value = serde_json::json!({
                "spec": {"name": spec_name(&file, None), "revision": 0},
                "run": {"number": 0},
                "trigger": {"kind": "manual"},
            });
            let run = program.run(&args, &ctx_value)?;
            for line in &run.printed {
                ctx.p.status(line.clone());
            }
            ctx.p.print(&SpecCheckOut {
                inputs,
                args: run.args,
                output: run.output,
            })?;
            Ok(0)
        }
    }
}

/// The spec's name: `--name`, or the file's stem.
fn spec_name(file: &str, name: Option<String>) -> String {
    name.unwrap_or_else(|| {
        Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("spec")
            .to_owned()
    })
}

/// Creates the spec, or replaces the program of the one with its name. The program is checked
/// locally first, so a bad program fails before it reaches the server.
async fn apply(
    ctx: &Ctx,
    file: &str,
    name: Option<String>,
    description: Option<String>,
) -> Result<u8> {
    if file == "-" && name.is_none() {
        return Err(CliError::Usage(
            "--name is required when reading a spec from stdin".into(),
        ));
    }
    let program = input::read_source(file)?;
    metor_ci_starlark::Program::new(&program).describe()?;
    let name = spec_name(file, name);
    let client = ctx.client()?;
    let specs = ctx.in_project(&client).job_specs();
    let spec = match specs.get(Ref::parse(&name)).await {
        Ok(current) => {
            specs
                .retry_on_conflict_from(current, |s| {
                    s.spec.program.clone_from(&program);
                    if description.is_some() {
                        s.spec.description.clone_from(&description);
                    }
                    Ok(Mutate::Write)
                })
                .await?
        }
        Err(e) if e.is(metor_ci_types::Code::NotFound) => {
            specs
                .create(&CreateJobSpec {
                    name,
                    description,
                    program,
                })
                .await?
        }
        Err(e) => return Err(e.into()),
    };
    ctx.p.print(&SpecView {
        spec,
        program: false,
    })?;
    Ok(0)
}

/// What says which inputs a form has next, when they depend on each other (D300).
pub(super) enum Asker<'a> {
    Gate(&'a Api<Job>, JobId),
    Spec(&'a Api<JobSpec>, JobSpecId),
    /// A program on this machine.
    Program(&'a metor_ci_starlark::Program),
}

/// The inputs to collect arguments for.
pub(super) struct Asks<'a> {
    inputs: Cow<'a, [Input]>,
    /// `None` when `inputs` are all there are.
    asker: Option<Asker<'a>>,
}

impl<'a> Asks<'a> {
    /// The stored `inputs`, which are only the first ones asked for if `dynamic`.
    pub fn new(inputs: &'a [Input], dynamic: bool, asker: Asker<'a>) -> Self {
        Self {
            inputs: Cow::Borrowed(inputs),
            asker: dynamic.then_some(asker),
        }
    }

    /// Finds out what is asked for now that `args` are given.
    async fn refresh(&mut self, args: &Map<String, Value>) -> Result<()> {
        let args = args.clone();
        let form = match &self.asker {
            None => return Ok(()),
            Some(Asker::Gate(api, id)) => api.form(*id, args).await?,
            Some(Asker::Spec(api, id)) => api.form(*id, args).await?,
            Some(Asker::Program(program)) => program.form(&args)?,
        };
        self.inputs = Cow::Owned(form.inputs);
        Ok(())
    }

    /// Whether `name` is a stages input.
    fn is_plan(&self, name: &str) -> bool {
        self.inputs
            .iter()
            .any(|i| i.name == name && matches!(i.kind, InputKind::Stages { .. }))
    }

    /// The first required input that `args` leave out.
    fn missing(&self, args: &Map<String, Value>) -> Option<&Input> {
        self.inputs
            .iter()
            .find(|i| i.required() && !args.contains_key(&i.name))
    }
}

/// The arguments to send: `base`, then `-a NAME=VALUE` pairs, then replies to prompts for
/// required inputs left out, when stdin is a terminal, all checked against the inputs. A stages
/// input also takes `@FILE`, a plan as JSON. What `base` has for inputs that the other values
/// leave out of the form is dropped.
pub(super) async fn collect_args(
    ctx: &Ctx,
    mut asks: Asks<'_>,
    base: Map<String, Value>,
    given: &[String],
) -> Result<Map<String, Value>> {
    let given: Vec<(String, String)> = given.iter().map(|a| parse_kv(a)).collect::<Result<_>>()?;
    let mut args = base;
    for (k, v) in &given {
        args.insert(k.clone(), Value::String(v.clone()));
    }
    asks.refresh(&args).await?;
    for (k, v) in &given {
        if let Some(path) = v.strip_prefix('@')
            && asks.is_plan(k)
        {
            args.insert(k.clone(), Value::String(input::read_source(path)?));
            asks.refresh(&args).await?;
        }
    }
    while ctx.interactive()
        && let Some(input) = asks.missing(&args)
    {
        args.insert(input.name.clone(), prompt(input)?);
        asks.refresh(&args).await?;
    }
    if asks.asker.is_some() {
        args.retain(|name, _| {
            asks.inputs.iter().any(|i| i.name == *name) || given.iter().any(|(k, _)| k == name)
        });
    }
    // The server checks again; checking here names every problem before sending.
    metor_ci_types::spec::check_args(&asks.inputs, &args)
        .map_err(|problems| metor_ci_starlark::Error::Args(problems).into())
}

/// Asks for one input in the terminal, with a control by its kind.
fn prompt(input: &Input) -> Result<Value> {
    let label = match &input.description {
        Some(d) => format!("{} ({d})", input.name),
        None => input.name.clone(),
    };
    Ok(match &input.kind {
        InputKind::Choice { options } => {
            let mut select = cliclack::select(label);
            for o in options {
                select = select.item(o.clone(), o, "");
            }
            Value::String(select.interact()?)
        }
        InputKind::Choices { options } => {
            let mut select = cliclack::multiselect(label).required(false);
            for o in options {
                select = select.item(o.clone(), o, "");
            }
            Value::Array(select.interact()?.into_iter().map(Value::String).collect())
        }
        InputKind::Boolean => Value::Bool(cliclack::confirm(label).interact()?),
        _ => {
            let checked = input.clone();
            let text: String = cliclack::input(label)
                .validate(move |s: &String| {
                    checked.check(Some(&Value::String(s.clone()))).map(|_| ())
                })
                .interact()?;
            Value::String(text)
        }
    })
}

/// Prints the run, then follows or waits for its top-level jobs if asked. Parents wait for
/// their children, so the top-level jobs cover the whole tree.
async fn finish(
    ctx: &Ctx,
    client: &Client,
    spec: &str,
    created: RunCreated,
    f: FollowOpts,
) -> Result<u8> {
    for line in &created.printed {
        ctx.p.status(line.clone());
    }
    let ids = created.run.jobs.clone();
    ctx.p.print(&RunOut {
        spec: spec.to_owned(),
        created,
    })?;
    if !f.follow && !f.wait {
        return Ok(0);
    }
    let mut jobs: Vec<Object<Job>> = Vec::new();
    for id in &ids {
        jobs.push(client.jobs().get(*id).await?);
    }
    let roots: Vec<JobId> = jobs
        .iter()
        // The run doesn't wait for its optional gates (D288), so neither does this.
        .filter(|j| !j.spec.is_optional_gate())
        .filter(|j| j.spec.parent.is_none_or(|p| !ids.contains(&p)))
        .map(|j| j.id)
        .collect();
    if roots.is_empty() {
        return Ok(0);
    }
    if f.follow && roots.len() == 1 {
        let job = jobs.into_iter().find(|j| j.id == roots[0]).expect("a root");
        let mode = Mode {
            logs: true,
            transitions: ctx.p.is_pretty(),
        };
        let fut = follow::follow(ctx, client, job, mode);
        let (outcome, _) =
            follow::interruptible(client, &roots, f.cancel_on_interrupt, fut).await?;
        return Ok(outcome.exit_code());
    }
    job::wait(ctx, &roots, None, f.cancel_on_interrupt).await
}
