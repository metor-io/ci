//! Following a job: a pure `Follower` and the async driver that feeds it (plan 04 §4.4).

use std::collections::{BTreeSet, HashMap};
use std::pin::Pin;

use futures_util::stream::{self, BoxStream, SelectAll};
use futures_util::{FutureExt, StreamExt};
use metor_ci_client::Client;
use metor_ci_types::api::{LogChunk, Ref};
use metor_ci_types::{Event, Job, JobState, Object, RunnerId, TaskKey, TaskState};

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
    pub fn of(s: &JobState) -> Option<Self> {
        Some(match s {
            JobState::Succeeded { .. } => Self::Succeeded,
            JobState::Failed { .. } => Self::Failed,
            JobState::Cancelled { .. } => Self::Cancelled,
            JobState::Skipped { .. } => Self::Skipped,
            _ => return None,
        })
    }

    /// D44.11: 0 ok, 20 failed, 21 cancelled, 22 skipped.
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

    pub fn job(&self) -> &Object<Job> {
        &self.job
    }

    pub fn set_runner_name(&mut self, id: RunnerId, name: String) {
        self.runners.insert(id, name);
    }

    pub fn outcome(&self) -> Option<JobOutcome> {
        self.open
            .is_empty()
            .then(|| JobOutcome::of(&self.job.spec.state))
            .flatten()
    }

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

    fn diff(&self, new: &Object<Job>) -> Vec<Action> {
        let c = self.color;
        let mut out = Vec::new();
        for (old, t) in self.job.spec.tasks.iter().zip(&new.spec.tasks) {
            if old.state.kind() == t.state.kind() {
                continue;
            }
            let key = style::paint(c, style::task_color(t.id.as_str()), t.id.as_str());
            let (icon, st) = style::task_icon(t.state.kind());
            let dur = match (&old.state, style::task_times(&t.state)) {
                (TaskState::Running { started_at }, (_, Some(end))) => {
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
            let on = match new.spec.state.owner() {
                Some(r) => format!(
                    " on {}",
                    self.runners
                        .get(&r)
                        .cloned()
                        .unwrap_or_else(|| format!("runner #{r}"))
                ),
                None => String::new(),
            };
            out.push(Action::Status(format!(
                "{} {}{on}",
                style::paint(c, ACCENT, format!("#{}", new.id)),
                style::job_state(c, &new.spec.state, new.spec.allow_failure),
            )));
        }
        out
    }
}

type Inputs = SelectAll<BoxStream<'static, Result<Input>>>;

fn tails(client: &Client, job: &Object<Job>) -> Inputs {
    let mut all = SelectAll::new();
    for t in &job.spec.tasks {
        let k = t.id.clone();
        let k2 = k.clone();
        let s = client
            .logs(job.id, k.clone())
            .tail(None)
            .map(move |r| {
                r.map(|c| Input::Chunk(k.clone(), c))
                    .map_err(CliError::from)
            })
            .chain(stream::once(async move { Ok(Input::Eof(k2)) }));
        all.push(s.boxed());
    }
    all
}

/// Follows `job` until it is terminal (and, with `logs`, every tail reached `Eof`). Transitions
/// go to stderr when `transitions` is set; log lines go to stdout.
pub async fn follow(
    ctx: &Ctx,
    client: &Client,
    job: Object<Job>,
    logs: bool,
    transitions: bool,
) -> Result<(JobOutcome, Object<Job>)> {
    let p = &ctx.p;
    let mut tails = if logs {
        tails(client, &job)
    } else {
        SelectAll::new()
    };
    let keys: Vec<TaskKey> = job.spec.tasks.iter().map(|t| t.id.clone()).collect();
    let mut printer = LogPrinter::new(p, &keys, None, Vec::new());
    let mut f = Follower::new(job, if logs { keys } else { Vec::new() }, p.color_err);
    let mut watch = client.jobs().watch_one(f.job().id, Some(f.job().version));
    let mut stdout = std::io::stdout();
    loop {
        if let Some(o) = f.outcome() {
            return Ok((o, f.job));
        }
        let input = tokio::select! {
            ev = watch.next() => match ev {
                Some(ev) => Input::Event(Box::new(ev?)),
                // The watch ended without an error: re-read and resume.
                None => {
                    let cur = client.jobs().get(Ref::Id(f.job().id)).await?;
                    watch = client.jobs().watch_one(cur.id, Some(cur.version));
                    Input::Event(Box::new(Event::Update { seq: cur.version, object: cur }))
                }
            },
            Some(item) = next_or_pending(&mut tails) => item?,
        };
        if let Input::Event(ev) = &input
            && let Some(object) = ev.object()
            && let Some(r) = object.spec.state.owner()
            && transitions
            && !f.runners.contains_key(&r)
            && let Ok(runner) = client.runners().get(Ref::Id(r)).await
        {
            f.set_runner_name(r, runner.name);
        }
        for a in f.feed(input) {
            match a {
                Action::Status(s) if transitions => eprintln!("{s}"),
                Action::Status(_) => {}
                Action::Log(k, c) => printer.chunk(&k, &c, &mut stdout)?,
                Action::Flush(k) => printer.eof(&k, &mut stdout)?,
                Action::Deleted => return Err(CliError::JobDeleted(f.job().id)),
            }
        }
    }
}

/// `next()` that never resolves on an empty `SelectAll` (which would otherwise yield `None`).
fn next_or_pending(
    s: &mut Inputs,
) -> Pin<Box<dyn std::future::Future<Output = Option<Result<Input>>> + Send + '_>> {
    if s.is_empty() {
        std::future::pending().boxed()
    } else {
        s.next().boxed()
    }
}

/// Resolves when Ctrl-C is pressed.
pub async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Runs `fut` until Ctrl-C (D49): then optionally cancels `ids` and returns `Interrupted`.
pub async fn interruptible<T>(
    client: &Client,
    ids: &[metor_ci_types::JobId],
    cancel: bool,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        r = fut => r,
        () = ctrl_c() => {
            let list = ids.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(", ");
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
            (JobState::Succeeded { finished_at: at(0) }, 0),
            (
                JobState::Failed {
                    reason: JobFailure::TaskFailed,
                    finished_at: at(0),
                },
                20,
            ),
            (JobState::Cancelled { finished_at: at(0) }, 21),
            (JobState::Skipped { finished_at: at(0) }, 22),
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
            artifacts: vec![],
        };
        let failed = JobState::Failed {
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
    fn stale_events_ignored() {
        let job = fixtures::one_task_job();
        let mut f = Follower::new(job.clone(), [], false);
        let mut old = job.clone();
        old.version -= 1;
        old.spec.state = JobState::Cancelled { finished_at: at(0) };
        assert!(f.feed(ev(&old)).is_empty());
        assert_eq!(f.outcome(), None);
    }
}
