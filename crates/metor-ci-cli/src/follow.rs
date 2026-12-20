//! Following a job: a pure [`Follower`] and the async driver that feeds it.
//!
//! [`Follower`] turns job events and log chunks into [`Action`]s without doing I/O, so the
//! transition rendering is unit-testable. [`follow`] wires it to a watch and the log tails.

use std::collections::{BTreeSet, HashMap};

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream, SelectAll};
use metor_ci_client::Client;
use metor_ci_types::api::{LogChunk, Ref};
use metor_ci_types::{
    Event, Job, JobId, JobState, Object, ObjectType, RunnerId, TaskKey, TaskState,
};

use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::LogPrinter;
use crate::style::{self, ACCENT};

/// A terminal job result, ordered from best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobOutcome {
    Succeeded,
    Skipped,
    Cancelled,
    Failed,
}

impl JobOutcome {
    /// The outcome of a terminal state; `None` while the job is still going.
    pub fn of(s: &JobState) -> Option<Self> {
        Some(match s {
            JobState::Succeeded { .. } => Self::Succeeded,
            JobState::Failed { .. } => Self::Failed,
            JobState::Cancelled { .. } => Self::Cancelled,
            JobState::Skipped { .. } => Self::Skipped,
            _ => return None,
        })
    }

    /// The process exit code: 0 ok, 20 failed, 21 cancelled, 22 skipped.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Succeeded => 0,
            Self::Failed => 20,
            Self::Cancelled => 21,
            Self::Skipped => 22,
        }
    }
}

/// What the follower consumes.
#[derive(Debug)]
pub enum Input {
    Event(Box<Event<Job>>),
    Chunk(TaskKey, LogChunk),
    Eof(TaskKey),
}

/// What the driver should do.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// A transition line for stderr.
    Status(String),
    Log(TaskKey, LogChunk),
    Flush(TaskKey),
    /// The job was deleted while following.
    Deleted,
}

/// Tracks a job and its log tails; done when the job is terminal and every tail hit `Eof`.
pub struct Follower {
    job: Object<Job>,
    open: BTreeSet<TaskKey>,
    color: bool,
    runners: HashMap<RunnerId, String>,
}

impl Follower {
    /// `tails` are the task keys whose logs are being tailed (empty when not following logs).
    pub fn new(job: Object<Job>, tails: impl IntoIterator<Item = TaskKey>, color: bool) -> Self {
        Self {
            job,
            open: tails.into_iter().collect(),
            color,
            runners: HashMap::new(),
        }
    }

    /// The latest version of the job seen.
    pub fn job(&self) -> &Object<Job> {
        &self.job
    }

    /// Whether the runner `id` already has a name for transition lines.
    pub fn knows_runner(&self, id: RunnerId) -> bool {
        self.runners.contains_key(&id)
    }

    pub fn set_runner_name(&mut self, id: RunnerId, name: String) {
        self.runners.insert(id, name);
    }

    /// The result once the job is terminal and no tail is open.
    pub fn outcome(&self) -> Option<JobOutcome> {
        self.open
            .is_empty()
            .then(|| JobOutcome::of(&self.job.spec.state))
            .flatten()
    }

    /// Consumes one input; stale events (older than the job held) produce nothing.
    pub fn feed(&mut self, input: Input) -> Vec<Action> {
        match input {
            Input::Chunk(k, c) => vec![Action::Log(k, c)],
            Input::Eof(k) => {
                self.open.remove(&k);
                vec![Action::Flush(k)]
            }
            Input::Event(ev) => match *ev {
                Event::Delete { .. } => vec![Action::Deleted],
                Event::Create { object, .. } | Event::Update { object, .. } => {
                    if object.version < self.job.version {
                        return Vec::new();
                    }
                    let out = self.diff(&object);
                    self.job = object;
                    out
                }
            },
        }
    }

    /// Status lines for every task and job state that changed between the held job and `new`.
    fn diff(&self, new: &Object<Job>) -> Vec<Action> {
        let c = self.color;
        let mut out = Vec::new();
        for (old, t) in self.job.spec.tasks.iter().zip(&new.spec.tasks) {
            if old.state.kind() == t.state.kind() {
                continue;
            }
            let key = style::paint(c, style::task_color(t.id.as_str()), t.id.as_str());
            let (icon, st) = style::task_icon(t.state.kind());
            let dur = match (&old.state, t.state.finished_at()) {
                (TaskState::Running { started_at }, Some(end)) => {
                    format!(" ({})", style::duration(end - *started_at))
                }
                _ => String::new(),
            };
            let label = match &t.state {
                TaskState::Failed { reason, .. } => {
                    format!("failed: {}", style::task_reason(reason))
                }
                s => s.kind().to_string(),
            };
            out.push(Action::Status(format!(
                "{} {key} {label}{dur}",
                style::paint(c, st, icon)
            )));
        }
        if self.job.spec.state.kind() != new.spec.state.kind() {
            out.push(Action::Status(self.job_line(new)));
        }
        out
    }

    /// A line with `job`'s state, its runner, and for an open gate how to answer it.
    fn job_line(&self, job: &Object<Job>) -> String {
        let on = match (&job.spec.state, job.spec.state.owner()) {
            (_, Some(r)) => format!(
                " on {}",
                self.runners
                    .get(&r)
                    .cloned()
                    .unwrap_or_else(|| format!("runner #{r}"))
            ),
            (JobState::AwaitingInput { .. }, _) => {
                format!(" · metor-ci gate answer {}", job.id)
            }
            _ => String::new(),
        };
        let c = self.color;
        format!(
            "{} {}{on}",
            style::paint(c, ACCENT, format!("#{}", job.id)),
            style::job_state(c, &job.spec.state, job.spec.allow_failure),
        )
    }
}

/// Every task's log tail merged into one stream. Each item names its task; `Ok(None)` is that
/// task's `Eof`.
pub type Tails = SelectAll<BoxStream<'static, (TaskKey, Result<Option<LogChunk>>)>>;

/// Tails the logs of `keys` on `job` from the beginning.
pub fn tails(client: &Client, job: JobId, keys: impl IntoIterator<Item = TaskKey>) -> Tails {
    let mut all = SelectAll::new();
    for key in keys {
        let k = key.clone();
        let s = client
            .logs(job, key)
            .tail(None)
            .map(|r| r.map(Some).map_err(CliError::from))
            .chain(stream::once(async { Ok(None) }))
            .map(move |r| (k.clone(), r));
        all.push(s.boxed());
    }
    all
}

/// What [`follow`] shows while it waits.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mode {
    /// Tail every task's logs to stdout and wait for each `Eof`.
    pub logs: bool,
    /// Print job and task transitions to stderr.
    pub transitions: bool,
}

/// Follows `job` until it is terminal (and, with `mode.logs`, every tail reached `Eof`).
pub async fn follow(
    ctx: &Ctx,
    client: &Client,
    job: Object<Job>,
    mode: Mode,
) -> Result<(JobOutcome, Object<Job>)> {
    let p = &ctx.p;
    let keys: Vec<TaskKey> = job.spec.tasks.iter().map(|t| t.id.clone()).collect();
    let mut tails = if mode.logs {
        tails(client, job.id, keys.clone())
    } else {
        SelectAll::new()
    };
    let mut printer = LogPrinter::new(p, &keys, None, Vec::new());
    let mut f = Follower::new(job, if mode.logs { keys } else { Vec::new() }, p.color_err);
    let mut watch = client.jobs().watch_one(f.job().id, Some(f.job().version));
    if mode.transitions && matches!(f.job().spec.state, JobState::AwaitingInput { .. }) {
        eprintln!("{}", f.job_line(f.job()));
    }
    let mut stdout = std::io::stdout();
    loop {
        if let Some(o) = f.outcome() {
            return Ok((o, f.job));
        }
        let input = tokio::select! {
            ev = watch.next() => match ev {
                Some(Ok(ev)) => Input::Event(Box::new(ev)),
                // The watch ended cleanly or fell behind the retention window: re-read and resume.
                None | Some(Err(metor_ci_client::Error::ResyncRequired { .. })) => {
                    let cur = client.jobs().get(Ref::Id(f.job().id)).await?;
                    watch = client.jobs().watch_one(cur.id, Some(cur.version));
                    Input::Event(Box::new(Event::Update { seq: cur.version, object: cur }))
                }
                Some(Err(e)) => return Err(e.into()),
            },
            Some((k, item)) = tails.next(), if !tails.is_empty() => match item? {
                Some(c) => Input::Chunk(k, c),
                None => Input::Eof(k),
            },
        };
        if mode.transitions
            && let Input::Event(ev) = &input
            && let Some(r) = ev.object().and_then(|o| o.spec.state.owner())
            && !f.knows_runner(r)
            && let Ok(runner) = client.runners().get(Ref::Id(r)).await
        {
            f.set_runner_name(r, runner.name);
        }
        for a in f.feed(input) {
            match a {
                Action::Status(s) if mode.transitions => eprintln!("{s}"),
                Action::Status(_) => {}
                Action::Log(k, c) => printer.chunk(&k, &c, &mut stdout)?,
                Action::Flush(k) => printer.eof(&k, &mut stdout)?,
                Action::Deleted => {
                    return Err(CliError::Deleted {
                        kind: ObjectType::Job,
                        id: f.job().id.into(),
                    });
                }
            }
        }
    }
}

/// Resolves when Ctrl-C is pressed.
pub async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// `#1, #2, #3`.
pub(crate) fn id_list(ids: &[JobId]) -> String {
    ids.iter()
        .map(|i| format!("#{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Runs `fut` until Ctrl-C: then optionally cancels `ids` and returns `Interrupted`.
pub async fn interruptible<T>(
    client: &Client,
    ids: &[JobId],
    cancel: bool,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        r = fut => r,
        () = ctrl_c() => {
            let list = id_list(ids);
            if cancel {
                for id in ids {
                    client.jobs().cancel(*id).await?;
                }
                Err(CliError::Interrupted(format!("interrupted; cancelled job {list}")))
            } else {
                Err(CliError::Interrupted(format!("detached; job {list} still running")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use metor_ci_types::{JobFailure, LogStream, TaskFailure};

    use super::*;
    use crate::output::fixtures;

    fn ev(job: &Object<Job>) -> Input {
        Input::Event(Box::new(Event::Update {
            seq: job.version,
            object: job.clone(),
        }))
    }

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + s, 0).unwrap()
    }

    fn step(job: &mut Object<Job>, state: JobState, task: Option<TaskState>) -> Input {
        job.version += 1;
        job.spec.state = state;
        if let Some(t) = task {
            job.spec.tasks[0].state = t;
        }
        ev(job)
    }

    #[test]
    fn outcomes_and_exit_codes() {
        for (state, code) in [
            (
                JobState::Succeeded {
                    runner_id: None,
                    started_at: None,
                    finished_at: at(0),
                },
                0,
            ),
            (
                JobState::Failed {
                    runner_id: None,
                    started_at: None,
                    reason: JobFailure::TaskFailed,
                    finished_at: at(0),
                },
                20,
            ),
            (
                JobState::Cancelled {
                    runner_id: None,
                    started_at: None,
                    finished_at: at(0),
                },
                21,
            ),
            (
                JobState::Skipped {
                    runner_id: None,
                    started_at: None,
                    finished_at: at(0),
                },
                22,
            ),
        ] {
            let mut job = fixtures::one_task_job();
            let mut f = Follower::new(job.clone(), [], false);
            assert_eq!(f.outcome(), None);
            f.feed(step(&mut job, state, None));
            assert_eq!(f.outcome().map(JobOutcome::exit_code), Some(code));
        }
        assert!(JobOutcome::Failed > JobOutcome::Cancelled);
        assert!(JobOutcome::Cancelled > JobOutcome::Skipped);
        assert!(JobOutcome::Skipped > JobOutcome::Succeeded);
    }

    #[test]
    fn waits_for_eof_after_terminal() {
        let mut job = fixtures::one_task_job();
        let key = job.spec.tasks[0].id.clone();
        let mut f = Follower::new(job.clone(), [key.clone()], false);
        let r = JobState::Running {
            runner_id: RunnerId(1),
            started_at: at(0),
        };
        let a = f.feed(step(
            &mut job,
            r,
            Some(TaskState::Running { started_at: at(0) }),
        ));
        assert_eq!(
            a,
            vec![
                Action::Status("● build running".into()),
                Action::Status("#7 ● running on runner #1".into()),
            ]
        );
        let done = TaskState::Failed {
            started_at: None,
            reason: TaskFailure::ExitCode { code: 101 },
            finished_at: at(112),
        };
        let failed = JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::TaskFailed,
            finished_at: at(112),
        };
        let a = f.feed(step(&mut job, failed, Some(done)));
        assert_eq!(
            a[0],
            Action::Status("✗ build failed: exit 101 (1m 52s)".into())
        );
        assert_eq!(f.outcome(), None, "a tail is still open");
        let chunk = LogChunk {
            seq: 1,
            stream: LogStream::Stdout,
            data: "x".into(),
            created_at: at(1),
        };
        assert_eq!(
            f.feed(Input::Chunk(key.clone(), chunk.clone())),
            vec![Action::Log(key.clone(), chunk)]
        );
        f.feed(Input::Eof(key));
        assert_eq!(f.outcome(), Some(JobOutcome::Failed));
    }

    #[test]
    fn an_open_gate_says_how_to_answer_it() {
        let mut job = fixtures::one_task_job();
        let mut f = Follower::new(job.clone(), [], false);
        let got = f.feed(step(
            &mut job,
            JobState::AwaitingInput { since: at(0) },
            None,
        ));
        let [Action::Status(line)] = &got[..] else {
            panic!("{got:?}")
        };
        assert!(
            line.ends_with("awaiting input · metor-ci gate answer 7"),
            "{line}"
        );
    }

    #[test]
    fn stale_events_ignored() {
        let job = fixtures::one_task_job();
        let mut f = Follower::new(job.clone(), [], false);
        let mut old = job.clone();
        old.version -= 1;
        old.spec.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: at(0),
        };
        assert!(f.feed(ev(&old)).is_empty());
        assert_eq!(f.outcome(), None);
    }
}
