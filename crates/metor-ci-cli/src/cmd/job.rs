//! `job` commands.

use std::collections::HashMap;
use std::process::Command as Process;
use std::time::Duration;

use futures_util::StreamExt;
use metor_ci_client::{Client, CreateJobOutcome, EntryOutcome};
use metor_ci_types::api::{CreateJob, JobFilter, LogQuery, Put, Ref};
use metor_ci_types::{Job, JobId, JobState, Object, RunnerId, TaskKey};

use super::{confirm, list_page, watch};
use crate::args::{
    FollowOpts, JobCmd, JobCreateArgs, JobListArgs, JobLogsArgs, JobUpdateArgs, states,
};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::follow::{self, JobOutcome, Mode};
use crate::input;
use crate::output::{JobCreated, JobEnqueued, JobList, JobView, LogPrinter};
use crate::style::{self, ACCENT, DIM, OK};

pub async fn run(ctx: &Ctx, cmd: JobCmd) -> Result<u8> {
    match cmd {
        JobCmd::List(a) => list(ctx, a).await,
        JobCmd::Get { id } => get(ctx, id).await,
        JobCmd::Create(a) => create(ctx, a).await,
        JobCmd::Run(a) => {
            let spec = CreateJob::try_from(&*a)?;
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

/// The runner's name, if it can be fetched.
async fn runner_name(client: &Client, id: RunnerId) -> Option<String> {
    client.runners().get(Ref::Id(id)).await.ok().map(|r| r.name)
}

/// The name of the runner that owns or ran the job, keyed by id, for pretty views.
async fn owner_names(client: &Client, job: &Object<Job>) -> HashMap<RunnerId, String> {
    let Some(r) = job.spec.state.ran_by() else {
        return HashMap::new();
    };
    runner_name(client, r)
        .await
        .map(|name| HashMap::from([(r, name)]))
        .unwrap_or_default()
}

async fn list(ctx: &Ctx, a: JobListArgs) -> Result<u8> {
    let client = ctx.client()?;
    let ran_by = match &a.ran_by {
        Some(r) => Some(super::resolve_id(&client.runners(), r).await?),
        None => None,
    };
    let runner_id = match &a.runner {
        Some(r) => Some(super::resolve_id(&client.runners(), r).await?),
        None => None,
    };
    let filter = JobFilter {
        state: states(&a.state),
        parent: a.parent,
        root: a.root,
        depends_on: a.depends_on,
        runner_id,
        ran_by,
        name: a.name,
        queue: match &a.queue {
            Some(q) => Some(super::resolve_id(&ctx.in_project(&client).queues(), q).await?),
            None => None,
        },
        webhook: match &a.webhook {
            Some(w) => Some(super::resolve_id(&ctx.in_project(&client).webhooks(), w).await?),
            None => None,
        },
        meta: a.meta.into_iter().collect(),
        ..JobFilter::default()
    };
    let sp = ctx.p.spinner("listing jobs");
    let api = if a.all_projects {
        client.jobs()
    } else {
        ctx.in_project(&client).jobs()
    };
    let jobs = list_page(&api, filter, &a.paging).await?;
    let runners = if ctx.p.is_pretty() {
        ctx.runner_names(&client).await
    } else {
        HashMap::new()
    };
    let projects = match a.all_projects && ctx.p.is_pretty() {
        true => Some(ctx.project_names(&client).await),
        false => None,
    };
    drop(sp);
    let list = JobList {
        jobs,
        runners,
        projects,
    };
    ctx.p.print(&list)?;
    ctx.p.status(ctx.p.paint_err(DIM, list.summary()));
    Ok(0)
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
    if ctx.p.is_pretty() {
        // Best effort: an older server has no ID token list.
        if let Ok(list) = client.jobs().id_tokens(id).await
            && !list.items.is_empty()
        {
            ctx.p.print(&crate::output::IdTokenRecords {
                items: list.items,
                section: true,
            })?;
        }
    }
    Ok(0)
}

async fn create(ctx: &Ctx, a: JobCreateArgs) -> Result<u8> {
    let mut spec = input::read_job_file(&a.file, a.format)?;
    input::apply_env(&mut spec, &a.env)?;
    submit(ctx, spec, a.no_parent, a.follow).await
}

/// Validates locally, POSTs, prints, then follows or waits if asked.
pub(super) async fn submit(
    ctx: &Ctx,
    mut spec: CreateJob,
    no_parent: bool,
    f: FollowOpts,
) -> Result<u8> {
    if let Some(parent) = input::auto_parent(&mut spec, no_parent, ctx.ambient_job()) {
        let how = if spec.parent.is_some() {
            "child of"
        } else {
            "opens after"
        };
        ctx.p
            .status(ctx.p.paint_err(DIM, format!("↳ {how} #{parent}")));
    }
    input::validate_local(&spec)?;
    let client = ctx.client()?;
    let job = match ctx.in_project(&client).jobs().submit(&spec).await? {
        CreateJobOutcome::Created(job) => {
            ctx.p.print(&JobCreated((*job).clone()))?;
            if !f.follow && !f.wait {
                return Ok(0);
            }
            *job
        }
        CreateJobOutcome::Enqueued(enqueued) => {
            let queue = spec
                .queue
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            ctx.p.print(&JobEnqueued { enqueued, queue })?;
            if !f.follow && !f.wait {
                return Ok(0);
            }
            match await_pop(ctx, &client, enqueued, f.cancel_on_interrupt).await? {
                Some(job) => job,
                None => return Ok(JobOutcome::Cancelled.exit_code()),
            }
        }
    };
    follow_created(ctx, &client, job, f).await
}

/// Follows or waits for `job` if `f` asks to, and returns the exit code.
pub(super) async fn follow_created(
    ctx: &Ctx,
    client: &Client,
    job: Object<Job>,
    f: FollowOpts,
) -> Result<u8> {
    if !f.follow && !f.wait {
        return Ok(0);
    }
    let id = job.id;
    let mode = Mode {
        logs: f.follow,
        transitions: ctx.p.is_pretty(),
    };
    let fut = follow::follow(ctx, client, job, mode);
    let (outcome, _) = follow::interruptible(client, &[id], f.cancel_on_interrupt, fut).await?;
    Ok(outcome.exit_code())
}

/// Waits in the queue until the entry becomes a job (`Some`) or is removed (`None`). Ctrl-C
/// detaches, or with `--cancel-on-interrupt` removes the entry.
async fn await_pop(
    ctx: &Ctx,
    client: &Client,
    e: metor_ci_types::api::Enqueued,
    cancel: bool,
) -> Result<Option<Object<Job>>> {
    let sp = ctx.p.spinner("waiting for a queue slot");
    let queues = ctx.in_project(client).queues();
    let waited = tokio::select! {
        r = queues.await_entry(e.queue_id, e.entry_id) => r?,
        () = follow::ctrl_c() => {
            drop(sp);
            if cancel {
                ctx.in_project(client).queues().remove_entries(e.queue_id, &[e.entry_id]).await?;
                return Err(CliError::Interrupted(format!(
                    "interrupted; removed entry {} from the queue",
                    e.entry_id
                )));
            }
            return Err(CliError::Interrupted(format!(
                "detached; entry {} is still queued",
                e.entry_id
            )));
        }
    };
    drop(sp);
    Ok(match waited {
        EntryOutcome::Popped(job) => {
            ctx.p
                .status(ctx.p.paint_err(DIM, format!("↳ popped as job #{}", job.id)));
            Some(*job)
        }
        EntryOutcome::Removed => {
            ctx.p.warn(format!(
                "queue entry {} was removed before running",
                e.entry_id
            ));
            None
        }
    })
}

/// The server's current version from a `version_conflict`, if the error carries one.
fn conflict_version(e: &metor_ci_client::Error) -> Option<i64> {
    e.conflict_current::<serde_json::Value>()?
        .get("version")?
        .as_i64()
}

async fn update(ctx: &Ctx, a: JobUpdateArgs) -> Result<u8> {
    let client = ctx.client()?;
    let cur = client.jobs().get(a.id).await?;
    let edited: Put<Job> = match &a.file {
        Some(f) => input::parse_doc(f, input::read_source(f)?, a.format)?,
        None => edit(&cur, &editor())?,
    };
    let mut obj = cur;
    obj.spec = edited.spec;
    // An edited version is sent as is, so a stale one gets the server's 409.
    obj.version = edited.version.unwrap_or(obj.version);
    match client.jobs().update(&obj).await {
        Ok(job) => {
            ctx.p.print(&JobView {
                job,
                runners: HashMap::new(),
            })?;
            Ok(0)
        }
        Err(e) => match conflict_version(&e) {
            Some(to) => Err(CliError::Conflict {
                from: obj.version,
                to,
            }),
            None => Err(e.into()),
        },
    }
}

/// `$VISUAL`, else `$EDITOR`, else `vi`.
fn editor() -> String {
    std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into())
}

/// Opens the job (without `derived`) as TOML in `editor`, a shell command the file path is
/// appended to, and parses what comes back.
fn edit(cur: &Object<Job>, editor: &str) -> Result<Put<Job>> {
    let before = toml::to_string(&Put::from(cur))
        .map_err(|e| CliError::Usage(format!("cannot render the job as TOML: {e}")))?;
    let file = tempfile::Builder::new()
        .prefix(&format!("metor-ci-job-{}-", cur.id))
        .suffix(".toml")
        .tempfile()?;
    std::fs::write(file.path(), &before)?;
    let status = Process::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(file.path())
        .status()?;
    let after = std::fs::read_to_string(file.path())?;
    if !status.success() {
        return Err(CliError::EditAborted(format!(
            "{editor} exited with {status}"
        )));
    }
    if after == before {
        return Err(CliError::EditAborted("no changes".into()));
    }
    input::parse_doc(&file.path().display().to_string(), after, None)
}

async fn cancel(ctx: &Ctx, ids: &[JobId], wait: bool) -> Result<u8> {
    let client = ctx.client()?;
    let p = &ctx.p;
    let mut cancelled = Vec::new();
    for &id in ids {
        let before = client.jobs().get(id).await?;
        let already = before.spec.state.is_terminal()
            || matches!(before.spec.state, JobState::Cancelling { .. });
        let job = if already {
            before
        } else {
            client.jobs().cancel(id).await?
        };
        let state = job.spec.state.kind();
        let pretty = if already {
            format!("{} already {state}", p.paint_out(ACCENT, format!("#{id}")))
        } else {
            let runner = match job.spec.state.owner() {
                Some(r) => format!(
                    " (runner {})",
                    runner_name(&client, r)
                        .await
                        .unwrap_or_else(|| format!("#{r}"))
                ),
                None => String::new(),
            };
            format!(
                "{} {} {state}{runner}",
                p.paint_out(style::job_icon(state).1, "⊘"),
                p.paint_out(ACCENT, format!("#{id}"))
            )
        };
        p.object_line(&job, pretty, format!("{id}\t{state}"))?;
        cancelled.push(job);
    }
    if wait {
        let mode = Mode {
            logs: false,
            transitions: p.is_pretty(),
        };
        for job in cancelled {
            if !job.spec.state.is_terminal() {
                follow::follow(ctx, &client, job, mode).await?;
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
        if !confirm(ctx, yes, &format!("Delete job #{id} ({:?})?", job.name))? {
            continue;
        }
        client.jobs().delete_if(&job).await?;
        let pretty = format!(" {} deleted #{id}", ctx.p.paint_out(OK, "✓"));
        ctx.p.object_line(&job, pretty, id)?;
    }
    Ok(0)
}

pub(super) async fn wait(
    ctx: &Ctx,
    ids: &[JobId],
    timeout: Option<Duration>,
    cancel: bool,
) -> Result<u8> {
    let client = ctx.client()?;
    let mut jobs = Vec::new();
    for &id in ids {
        jobs.push(client.jobs().get(id).await?);
    }
    let all = futures_util::future::try_join_all(
        jobs.into_iter()
            .map(|j| follow::follow(ctx, &client, j, Mode::default())),
    );
    let fut = async {
        match timeout {
            Some(d) => tokio::time::timeout(d, all).await.map_err(|_| {
                CliError::WaitTimeout(format!(
                    "{} after {}",
                    follow::id_list(ids),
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
        ctx.p.object_line(
            job,
            format!(
                "{} {state}",
                ctx.p.paint_out(ACCENT, format!("#{}", job.id))
            ),
            format!("{}\t{}", job.id, job.spec.state.kind()),
        )?;
    }
    Ok(worst.exit_code())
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
    let mut tails = follow::tails(&client, job.id, keys);
    while let Some((k, item)) = tails.next().await {
        match item? {
            Some(c) => lp.chunk(&k, &c, &mut out)?,
            None => lp.eof(&k, &mut out)?,
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use metor_ci_types::{Code, Coded};

    use super::*;
    use crate::output::fixtures;

    #[test]
    fn edit_returns_the_edited_version() {
        let cur = fixtures::one_task_job();
        let edited = edit(&cur, "sed -i 's/^version = .*/version = 7/'").unwrap();
        assert_eq!(edited.version, Some(7));
        assert_eq!(edited.spec, cur.spec);
        let edited = edit(&cur, "sed -i '/^version = /d'").unwrap();
        assert_eq!(edited.version, None);
    }

    #[test]
    fn edit_without_changes_or_with_a_failing_editor_aborts() {
        let cur = fixtures::one_task_job();
        for editor in ["true", "false"] {
            let e = edit(&cur, editor).unwrap_err();
            assert_eq!(e.code(), Code::EditAborted, "{editor}: {e}");
        }
    }
}
