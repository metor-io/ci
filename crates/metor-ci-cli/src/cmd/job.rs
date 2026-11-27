use std::collections::HashMap;
use std::process::Command as Process;

use futures_util::stream::{self, SelectAll};
use futures_util::{StreamExt, TryStreamExt};
use metor_ci_client::Client;
use metor_ci_types::api::{CreateJob, JobFilter, LogQuery, Order, PageParams, Put, Ref};
use metor_ci_types::{Code, Job, JobId, JobState, Object, Runner, TaskKey};

use super::{confirm, watch};
use crate::args::{
    FollowOpts, JobCmd, JobCreateArgs, JobListArgs, JobLogsArgs, JobUpdateArgs, states,
};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::follow::{self, JobOutcome};
use crate::input;
use crate::output::{JobCreated, JobList, JobView, LogPrinter};
use crate::style::{self, ACCENT, DIM, OK};

pub async fn run(ctx: &Ctx, cmd: JobCmd) -> Result<u8> {
    match cmd {
        JobCmd::List(a) => list(ctx, a).await,
        JobCmd::Get { id } => get(ctx, id).await,
        JobCmd::Create(a) => create(ctx, a).await,
        JobCmd::Run(a) => {
            let spec = input::build_run(&a)?;
            submit(ctx, spec, a.no_parent, a.follow).await
        }
        JobCmd::Update(a) => update(ctx, a).await,
        JobCmd::Cancel { ids, wait } => cancel(ctx, &ids, wait).await,
        JobCmd::Delete { ids, yes } => delete(ctx, &ids, yes).await,
        JobCmd::Wait {
            ids,
            timeout,
            cancel_on_interrupt,
        } => wait(ctx, &ids, timeout, cancel_on_interrupt).await,
        JobCmd::Watch(a) => watch::jobs(ctx, a).await,
        JobCmd::Logs(a) => logs(ctx, a).await,
    }
}

/// Resolves a runner reference to an id; digits are ids, anything else a name (D34).
pub(crate) async fn runner_id(client: &Client, r: &str) -> Result<metor_ci_types::RunnerId> {
    Ok(match Ref::<Runner>::parse(r) {
        Ref::Id(id) => id,
        name => client.runners().get(name).await?.id,
    })
}

async fn list(ctx: &Ctx, a: JobListArgs) -> Result<u8> {
    let client = ctx.client()?;
    let runner_id = match &a.runner {
        Some(r) => Some(runner_id(&client, r).await?),
        None => None,
    };
    let filter = JobFilter {
        state: states(&a.state),
        parent: a.parent,
        runner_id,
        name: a.name,
    };
    let order = if a.paging.asc {
        Order::Asc
    } else {
        Order::Desc
    };
    let sp = ctx.p.spinner("listing jobs");
    let jobs = if a.paging.all {
        client.jobs().list_all(filter, order).try_collect().await?
    } else {
        let page = PageParams {
            limit: a.paging.limit,
            after: None,
            order: Some(order),
        };
        client.jobs().list(&filter, &page).await?.items
    };
    let runners = if ctx.p.is_pretty() {
        ctx.runner_names(&client).await
    } else {
        HashMap::new()
    };
    drop(sp);
    let list = JobList { jobs, runners };
    ctx.p.print(&list)?;
    ctx.p.status(ctx.p.err(DIM, list.summary()));
    Ok(0)
}

async fn owner_names(
    client: &Client,
    job: &Object<Job>,
) -> HashMap<metor_ci_types::RunnerId, String> {
    let mut m = HashMap::new();
    if let Some(r) = job.spec.state.owner()
        && let Ok(runner) = client.runners().get(Ref::Id(r)).await
    {
        m.insert(r, runner.name);
    }
    m
}

async fn get(ctx: &Ctx, id: JobId) -> Result<u8> {
    let client = ctx.client()?;
    let job = client.jobs().get(id).await?;
    let runners = if ctx.p.is_pretty() {
        owner_names(&client, &job).await
    } else {
        HashMap::new()
    };
    ctx.p.print(&JobView { job, runners })?;
    Ok(0)
}

async fn create(ctx: &Ctx, a: JobCreateArgs) -> Result<u8> {
    let spec = input::read_job_file(&a.file, a.format)?;
    submit(ctx, spec, a.no_parent, a.follow).await
}

/// Validates locally, POSTs, prints, then follows or waits if asked.
async fn submit(ctx: &Ctx, mut spec: CreateJob, no_parent: bool, f: FollowOpts) -> Result<u8> {
    if let Some(parent) = input::auto_parent(&mut spec, no_parent, ctx.ambient_job()) {
        ctx.p
            .status(ctx.p.err(DIM, format!("↳ child of #{parent}")));
    }
    input::validate_local(&spec)?;
    let client = ctx.client()?;
    let job = client.jobs().create(&spec).await?;
    ctx.p.print(&JobCreated(job.clone()))?;
    if !f.follow && !f.wait {
        return Ok(0);
    }
    let id = job.id;
    let fut = follow::follow(ctx, &client, job, f.follow, ctx.p.is_pretty());
    let (outcome, _) = follow::interruptible(&client, &[id], f.cancel_on_interrupt, fut).await?;
    Ok(outcome.exit_code())
}

fn conflict_to(e: &metor_ci_client::Error) -> Option<i64> {
    match e {
        metor_ci_client::Error::Api { error, .. } if error.code == Code::VersionConflict => {
            error.details.pointer("/current/version")?.as_i64()
        }
        _ => None,
    }
}

async fn update(ctx: &Ctx, a: JobUpdateArgs) -> Result<u8> {
    let client = ctx.client()?;
    let cur = client.jobs().get(a.id).await?;
    let edited: Put<Job> = match &a.file {
        Some(f) => input::parse_doc(f, input::read_source(f)?, a.format)?,
        None => edit(&cur)?,
    };
    let mut obj = cur.clone();
    obj.spec = edited.spec;
    if a.file.is_some() {
        obj.version = edited.version.unwrap_or(cur.version);
    }
    match client.jobs().update(&obj).await {
        Ok(job) => {
            ctx.p.print(&JobView {
                job,
                runners: HashMap::new(),
            })?;
            Ok(0)
        }
        Err(e) => match conflict_to(&e) {
            Some(to) => Err(CliError::Conflict {
                from: obj.version,
                to,
            }),
            None => Err(e.into()),
        },
    }
}

/// Opens the job (without `derived`) as TOML in `$VISUAL`/`$EDITOR`/`vi`.
fn edit(cur: &Object<Job>) -> Result<Put<Job>> {
    let before = toml::to_string(&Put::from(cur))
        .map_err(|e| CliError::Usage(format!("cannot render the job as TOML: {e}")))?;
    let path = std::env::temp_dir().join(format!(
        "metor-ci-job-{}-{}.toml",
        cur.id,
        std::process::id()
    ));
    std::fs::write(&path, &before)?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    let status = Process::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status()?;
    let after = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    let after = after?;
    if !status.success() {
        return Err(CliError::EditAborted(format!(
            "{editor} exited with {status}"
        )));
    }
    if after == before {
        return Err(CliError::EditAborted("no changes".into()));
    }
    input::parse_doc(&path.display().to_string(), after, None)
}

/// Prints a per-object result: json object, raw line, or pretty line.
fn emit(ctx: &Ctx, obj: &Object<Job>, pretty: String, raw: String) -> Result<()> {
    if ctx.p.is_json() {
        ctx.p
            .line(serde_json::to_string(obj).map_err(std::io::Error::other)?)?;
    } else if ctx.p.is_pretty() {
        ctx.p.line(pretty)?;
    } else {
        ctx.p.line(raw)?;
    }
    Ok(())
}

async fn cancel(ctx: &Ctx, ids: &[JobId], wait: bool) -> Result<u8> {
    let client = ctx.client()?;
    let p = &ctx.p;
    let mut cancelled = Vec::new();
    for &id in ids {
        let before = client.jobs().get(id).await?;
        let k = before.spec.state.kind();
        let already = k.is_terminal() || matches!(before.spec.state, JobState::Cancelling { .. });
        let job = if already {
            before
        } else {
            client.jobs().cancel(id).await?
        };
        let state = job.spec.state.kind();
        let pretty = if already {
            format!("{} already {state}", p.out(ACCENT, format!("#{id}")))
        } else {
            let runner = match job.spec.state.owner() {
                Some(r) => format!(
                    " (runner {})",
                    owner_names(&client, &job)
                        .await
                        .remove(&r)
                        .unwrap_or(format!("#{r}"))
                ),
                None => String::new(),
            };
            format!(
                "{} {} {state}{runner}",
                p.out(style::job_icon(state).1, "⊘"),
                p.out(ACCENT, format!("#{id}"))
            )
        };
        emit(ctx, &job, pretty, format!("{id}\t{state}"))?;
        cancelled.push(job);
    }
    if wait {
        for job in cancelled {
            if !job.spec.state.is_terminal() {
                follow::follow(ctx, &client, job, false, p.is_pretty()).await?;
            }
        }
    }
    Ok(0)
}

async fn delete(ctx: &Ctx, ids: &[JobId], yes: bool) -> Result<u8> {
    let client = ctx.client()?;
    for &id in ids {
        let job = client.jobs().get(id).await?;
        if !job.spec.state.is_terminal() {
            return Err(CliError::JobNotTerminal {
                id,
                state: job.spec.state.kind().to_string(),
            });
        }
        if !confirm(ctx, yes, &format!("delete job #{id} ({:?})?", job.name))? {
            continue;
        }
        client.jobs().delete_if(&job).await?;
        let pretty = format!(" {} deleted #{id}", ctx.p.out(OK, "✓"));
        emit(ctx, &job, pretty, id.to_string())?;
    }
    Ok(0)
}

async fn wait(
    ctx: &Ctx,
    ids: &[JobId],
    timeout: Option<std::time::Duration>,
    cancel: bool,
) -> Result<u8> {
    let client = ctx.client()?;
    let mut jobs = Vec::new();
    for &id in ids {
        jobs.push(client.jobs().get(id).await?);
    }
    let all = futures_util::future::try_join_all(
        jobs.into_iter()
            .map(|j| follow::follow(ctx, &client, j, false, false)),
    );
    let fut = async {
        match timeout {
            Some(d) => tokio::time::timeout(d, all).await.map_err(|_| {
                CliError::WaitTimeout(format!(
                    "{} after {}",
                    list_ids(ids),
                    humantime::format_duration(d)
                ))
            })?,
            None => all.await,
        }
    };
    let results = follow::interruptible(&client, ids, cancel, fut).await?;
    let mut worst = JobOutcome::Succeeded;
    for (outcome, job) in &results {
        worst = worst.max(*outcome);
        let state = style::job_state(ctx.p.color_out, &job.spec.state, job.spec.allow_failure);
        emit(
            ctx,
            job,
            format!("{} {state}", ctx.p.out(ACCENT, format!("#{}", job.id))),
            format!("{}\t{}", job.id, job.spec.state.kind()),
        )?;
    }
    Ok(worst.exit_code())
}

fn list_ids(ids: &[JobId]) -> String {
    ids.iter()
        .map(|i| format!("#{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn logs(ctx: &Ctx, a: JobLogsArgs) -> Result<u8> {
    let client = ctx.client()?;
    let job = client.jobs().get(a.id).await?;
    let keys: Vec<TaskKey> = if a.tasks.is_empty() {
        job.spec.tasks.iter().map(|t| t.id.clone()).collect()
    } else {
        a.tasks
            .iter()
            .map(|k| {
                job.spec
                    .task(k)
                    .map(|t| t.id.clone())
                    .ok_or_else(|| CliError::Usage(format!("job #{} has no task {k:?}", job.id)))
            })
            .collect::<Result<_>>()?
    };
    let prefix = match (a.prefix, a.no_prefix) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    let mut lp = LogPrinter::new(&ctx.p, &keys, prefix, a.stream);
    let mut out = std::io::stdout();
    if !a.follow {
        for k in &keys {
            let api = client.logs(job.id, k.clone());
            let mut after = None;
            loop {
                let page = api.read(&LogQuery { after, limit: None }).await?;
                for c in &page.chunks {
                    lp.chunk(k, c, &mut out)?;
                }
                match page.next_after {
                    Some(n) if !page.complete && !page.chunks.is_empty() => after = Some(n),
                    _ => break,
                }
            }
            lp.eof(k, &mut out)?;
        }
        return Ok(0);
    }
    let mut all = SelectAll::new();
    for k in keys {
        let s = client
            .logs(job.id, k.clone())
            .tail(None)
            .map(|r| r.map(Some))
            .chain(stream::once(async { Ok(None) }))
            .map(move |r| (k.clone(), r));
        all.push(s.boxed());
    }
    while let Some((k, item)) = all.next().await {
        match item? {
            Some(c) => lp.chunk(&k, &c, &mut out)?,
            None => lp.eof(&k, &mut out)?,
        }
    }
    Ok(0)
}
