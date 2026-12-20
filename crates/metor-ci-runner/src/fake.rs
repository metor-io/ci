//! In-memory test doubles: a [`FakeCp`] that validates, stamps and reconciles job writes like the
//! server, a [`FakeLogSink`] with the server's log-append rules, and a scripted [`FakeExecutor`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use futures_util::StreamExt;
use metor_ci_client::Error as ClientError;
use metor_ci_types::api::CallerInfo;
use metor_ci_types::api::{ApiError, AppendLogsResponse, JobFilter, LogChunkIn, Ref, ServerInfo};
use metor_ci_types::artifact::{ArtifactKind, BlobState, TestCounts, TestFormat};
use metor_ci_types::stamp::stamp_job_update;
use metor_ci_types::test_report::TestReport;
use metor_ci_types::validate::{UpdateOutcome, validate_job_update};
use metor_ci_types::{
    Actor, Artifact, ArtifactId, Code, Event, Job, JobId, JobState, LogStream, Object, Runner,
    RunnerId, Task, TaskKey, TaskState,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio::time::Instant;

use crate::api::{ControlPlane, JobEvents};
use crate::error::ExecError;
use crate::executor::{
    Executor, ExitOutcome, JobContext, JobEnv, OutputChunk, OutputStream, RecoveryReport,
    StopSignal, TaskHandle, TaskSpec,
};
use crate::logs::LogSink;

pub(crate) fn api_err(code: Code, msg: &str, details: Value) -> ClientError {
    ClientError::Api {
        status: code.http_status(),
        error: ApiError::new(code, msg).with_details(details),
    }
}

pub(crate) fn net_err() -> ClientError {
    ClientError::Unexpected {
        status: 503,
        body: "down".into(),
    }
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum Item {
    Ev(Event<Job>, Option<Job>),
    Resync,
}

#[derive(Default)]
pub(crate) struct State {
    pub seq: i64,
    pub jobs: BTreeMap<JobId, Object<Job>>,
    pub runners: BTreeMap<RunnerId, Object<Runner>>,
    history: Vec<(Event<Job>, Option<Job>)>,
    pub logs: BTreeMap<(JobId, String), Vec<LogChunkIn>>,
    /// Errors returned by the next `update_job` calls, before anything else.
    pub update_errors: VecDeque<Option<ClientError>>,
    /// Errors returned by the next `touch` calls.
    pub touch_errors: VecDeque<ClientError>,
    /// Errors returned by the next `job` calls.
    pub job_errors: VecDeque<ClientError>,
    /// Every `update_job` body, in order.
    pub puts: Vec<Object<Job>>,
    pub runner_gets: usize,
    pub job_gets: usize,
    pub lists: usize,
    /// Every upload, in order.
    pub uploads: Vec<Upload>,
    /// Errors returned by the next uploads.
    pub upload_errors: VecDeque<ClientError>,
}

/// One upload a [`FakeCp`] took.
#[derive(Clone, Debug)]
pub(crate) struct Upload {
    pub token: String,
    pub task: TaskKey,
    pub path: String,
    /// The file's bytes, or the report's case count.
    pub bytes: Option<Vec<u8>>,
    pub report: Option<TestCounts>,
    /// How many job PUTs had been sent when it happened.
    pub puts_before: usize,
}

/// An in-memory control plane acting as runner `me` for job writes.
#[derive(Clone)]
pub(crate) struct FakeCp {
    state: Arc<Mutex<State>>,
    tx: broadcast::Sender<Item>,
    pub me: Arc<Mutex<RunnerId>>,
    pub put_delay: Arc<Mutex<Duration>>,
    inflight: Arc<AtomicUsize>,
    pub max_inflight: Arc<AtomicUsize>,
}

impl Default for FakeCp {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            tx: broadcast::channel(4096).0,
            me: Arc::new(Mutex::new(RunnerId(0))),
            put_delay: Arc::default(),
            inflight: Arc::default(),
            max_inflight: Arc::default(),
        }
    }
}

pub(crate) fn task(id: &str, deps: &[&str]) -> Task {
    Task {
        metadata: Default::default(),
        id: TaskKey::new(id).unwrap(),
        name: None,
        env_vars: BTreeMap::new(),
        cmds: vec![format!("echo {id}")],
        depends_on: deps.iter().map(|d| TaskKey::new(*d).unwrap()).collect(),
        timeout_secs: None,
        allow_failure: false,
        artifacts: Vec::new(),
        junit: Vec::new(),
        state: TaskState::Pending,
    }
}

pub(crate) fn job_spec(tasks: Vec<Task>) -> Job {
    Job {
        gate: None,
        metadata: Default::default(),
        subtree: None,
        tasks,
        state: JobState::Pending,
        depends_on: vec![],
        parent: None,
        queue: None,
        queue_entry: None,
        enqueued_at: None,
        trigger: None,
        created_by: None,
        spec_run: None,
        runner_selector: Default::default(),
        allow_failure: false,
    }
}

pub(crate) fn key(s: &str) -> TaskKey {
    TaskKey::new(s).unwrap()
}

fn matches(f: &JobFilter, j: &Job) -> bool {
    f.state.as_ref().is_none_or(|s| s.contains(&j.state.kind()))
        && f.runner_id.is_none_or(|r| j.state.owner() == Some(r))
        && f.parent.is_none_or(|p| j.parent == Some(p))
}

impl FakeCp {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(crate) fn set_me(&self, id: RunnerId) {
        *self.me.lock().unwrap() = id;
    }

    fn emit(&self, st: &mut State, ev: Event<Job>, prev: Option<Job>) {
        st.history.push((ev.clone(), prev.clone()));
        let _ = self.tx.send(Item::Ev(ev, prev));
    }

    pub(crate) fn insert_job(&self, spec: Job) -> Object<Job> {
        let mut st = self.lock();
        st.seq += 1;
        let now = Utc::now();
        let obj = Object {
            project: None,
            id: JobId(st.seq),
            name: "job".into(),
            version: st.seq,
            created_at: now,
            updated_at: now,
            derived: Default::default(),
            spec,
        };
        st.jobs.insert(obj.id, obj.clone());
        let seq = st.seq;
        self.emit(
            &mut st,
            Event::Create {
                seq,
                object: obj.clone(),
            },
            None,
        );
        obj
    }

    pub(crate) fn insert_runner(&self, name: &str) -> Object<Runner> {
        let mut st = self.lock();
        st.seq += 1;
        let now = Utc::now();
        let obj = Object {
            project: None,
            id: RunnerId(st.seq),
            name: name.into(),
            version: st.seq,
            created_at: now,
            updated_at: now,
            derived: Default::default(),
            spec: Runner {
                metadata: BTreeMap::new(),
                last_seen: now,
            },
        };
        st.runners.insert(obj.id, obj.clone());
        obj
    }

    pub(crate) fn get(&self, id: JobId) -> Object<Job> {
        self.lock().jobs[&id].clone()
    }

    pub(crate) fn resync(&self) {
        let _ = self.tx.send(Item::Resync);
    }

    /// Applies a job write as `actor`, exactly like the server's PUT.
    pub(crate) fn write(
        &self,
        actor: Actor,
        body: &Object<Job>,
    ) -> Result<Object<Job>, ClientError> {
        let mut st = self.lock();
        let old = st
            .jobs
            .get(&body.id)
            .cloned()
            .ok_or_else(|| api_err(Code::NotFound, "no job", Value::Null))?;
        if old.version != body.version {
            return Err(api_err(
                Code::VersionConflict,
                "conflict",
                json!({ "current": old }),
            ));
        }
        let now = Utc::now();
        let mut new = body.spec.clone();
        stamp_job_update(&old.spec, &mut new, now);
        match validate_job_update(&old, &body.name, &new, &actor) {
            Err(e) => {
                let error = ApiError::from(&e);
                return Err(ClientError::Api {
                    status: error.http_status(),
                    error,
                });
            }
            Ok(UpdateOutcome::NoOp) => return Ok(old),
            Ok(UpdateOutcome::Change) => {}
        }
        new.reconcile(now);
        st.seq += 1;
        let obj = Object {
            version: st.seq,
            updated_at: now,
            spec: new,
            ..old.clone()
        };
        st.jobs.insert(obj.id, obj.clone());
        let seq = st.seq;
        self.emit(
            &mut st,
            Event::Update {
                seq,
                object: obj.clone(),
            },
            Some(old.spec),
        );
        Ok(obj)
    }

    /// A user write: `f` mutates the current job.
    pub(crate) fn user(&self, id: JobId, f: impl FnOnce(&mut Job)) -> Object<Job> {
        let mut obj = self.get(id);
        f(&mut obj.spec);
        self.write(Actor::User, &obj).unwrap()
    }

    pub(crate) fn cancel(&self, id: JobId) -> Object<Job> {
        self.user(id, |j| {
            let runner_id = j.state.owner().unwrap();
            j.state = JobState::Cancelling {
                started_at: None,
                runner_id,
                requested_at: Default::default(),
            };
        })
    }

    pub(crate) fn log_text(&self, id: JobId, key: &str) -> String {
        let st = self.lock();
        st.logs
            .get(&(id, key.to_string()))
            .map(|c| c.iter().map(|c| c.data.as_str()).collect())
            .unwrap_or_default()
    }
}

impl LogSink for FakeCp {
    async fn append(
        &self,
        job: JobId,
        task: &TaskKey,
        chunks: &[LogChunkIn],
    ) -> Result<AppendLogsResponse, ClientError> {
        let mut st = self.lock();
        let terminal = st
            .jobs
            .get(&job)
            .and_then(|j| j.spec.task(task.as_str()))
            .is_none_or(|t| t.state.is_terminal());
        if terminal {
            return Err(api_err(Code::TaskTerminal, "task terminal", Value::Null));
        }
        let log = st.logs.entry((job, task.to_string())).or_default();
        for c in chunks {
            if log.last().is_none_or(|l| l.seq < c.seq) {
                log.push(c.clone());
            }
        }
        Ok(AppendLogsResponse {
            accepted_through: log.last().map_or(-1, |c| c.seq),
        })
    }
}

impl ControlPlane for FakeCp {
    async fn info(&self) -> Result<ServerInfo, ClientError> {
        Ok(ServerInfo {
            api_version: 1,
            server_version: "fake".into(),
            runner_stale_after_secs: 60,
            event_retention_hours: 24,
            now: Utc::now(),
            caller: CallerInfo::Admin,
            token_expires_at: None,
            public_url: None,
        })
    }

    async fn runner(&self, r: Ref<Runner>) -> Result<Object<Runner>, ClientError> {
        let mut st = self.lock();
        st.runner_gets += 1;
        st.runners
            .values()
            .find(|o| match &r {
                Ref::Id(id) => o.id == *id,
                Ref::Name(n) => o.name == *n,
            })
            .cloned()
            .ok_or_else(|| api_err(Code::NotFound, "no runner", Value::Null))
    }

    async fn register(
        &self,
        name: &str,
        metadata: BTreeMap<String, Value>,
    ) -> Result<Object<Runner>, ClientError> {
        let existing = self
            .lock()
            .runners
            .values()
            .find(|o| o.name == name)
            .map(|o| o.id);
        let id = match existing {
            Some(id) => id,
            None => self.insert_runner(name).id,
        };
        let mut st = self.lock();
        st.seq += 1;
        let seq = st.seq;
        let Some(r) = st.runners.get_mut(&id) else {
            unreachable!()
        };
        r.spec.metadata = metadata;
        r.spec.last_seen = Utc::now();
        r.version = seq;
        Ok(r.clone())
    }

    async fn touch(&self, me: &Object<Runner>) -> Result<Object<Runner>, ClientError> {
        let mut st = self.lock();
        if let Some(e) = st.touch_errors.pop_front() {
            return Err(e);
        }
        let Some(r) = st.runners.get_mut(&me.id) else {
            return Err(api_err(Code::NotFound, "no runner", Value::Null));
        };
        if r.version != me.version {
            return Err(api_err(
                Code::VersionConflict,
                "conflict",
                json!({ "current": r.clone() }),
            ));
        }
        r.spec.last_seen = Utc::now();
        Ok(r.clone())
    }

    async fn list_jobs(&self, filter: JobFilter) -> Result<(Vec<Object<Job>>, i64), ClientError> {
        let mut st = self.lock();
        st.lists += 1;
        Ok((
            st.jobs
                .values()
                .filter(|j| matches(&filter, &j.spec))
                .cloned()
                .collect(),
            st.seq,
        ))
    }

    fn watch_jobs(&self, filter: JobFilter, since: Option<i64>) -> JobEvents {
        let st = self.lock();
        let since = since.unwrap_or(st.seq);
        let backlog: Vec<Item> = st
            .history
            .iter()
            .filter(|(e, _)| e.seq() > since)
            .map(|(e, p)| Item::Ev(e.clone(), p.clone()))
            .collect();
        let rx = self.tx.subscribe();
        drop(st);
        let last = backlog
            .iter()
            .filter_map(|i| match i {
                Item::Ev(e, _) => Some(e.seq()),
                Item::Resync => None,
            })
            .max()
            .unwrap_or(since);
        let live = futures_util::stream::unfold((rx, last), |(mut rx, last)| async move {
            loop {
                match rx.recv().await {
                    Ok(Item::Ev(e, _)) if e.seq() <= last => continue,
                    Ok(i) => {
                        let seq = match &i {
                            Item::Ev(e, _) => e.seq(),
                            Item::Resync => last,
                        };
                        return Some((i, (rx, seq)));
                    }
                    Err(_) => return None,
                }
            }
        });
        futures_util::stream::iter(backlog)
            .chain(live)
            .filter_map(move |i| {
                let out = match i {
                    Item::Resync => Some(Err(ClientError::ResyncRequired {
                        since: None,
                        oldest_seq: 0,
                    })),
                    Item::Ev(e, prev) => {
                        let new_match = e.object().is_some_and(|o| matches(&filter, &o.spec));
                        let old_match = prev.as_ref().is_some_and(|p| matches(&filter, p));
                        (new_match || old_match).then_some(Ok(e))
                    }
                };
                async move { out }
            })
            .boxed()
    }

    async fn spec_run(
        &self,
        run: metor_ci_types::spec::SpecRunRef,
    ) -> Result<metor_ci_types::spec::SpecRun, ClientError> {
        Err(ClientError::Api {
            status: 404,
            error: metor_ci_types::api::ApiError::new(
                metor_ci_types::Code::NotFound,
                format!("run {}", run.number),
            ),
        })
    }

    async fn project(
        &self,
        id: metor_ci_types::ProjectId,
    ) -> Result<Object<metor_ci_types::Project>, ClientError> {
        Err(ClientError::Api {
            status: 404,
            error: metor_ci_types::api::ApiError::new(
                metor_ci_types::Code::NotFound,
                format!("project {id}"),
            ),
        })
    }

    async fn job(&self, id: JobId) -> Result<Object<Job>, ClientError> {
        let mut st = self.lock();
        st.job_gets += 1;
        if let Some(e) = st.job_errors.pop_front() {
            return Err(e);
        }
        st.jobs
            .get(&id)
            .cloned()
            .ok_or_else(|| api_err(Code::NotFound, "no job", Value::Null))
    }

    async fn update_job(&self, job: &Object<Job>) -> Result<Object<Job>, ClientError> {
        let n = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_inflight.fetch_max(n, Ordering::SeqCst);
        let delay = *self.put_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        let injected = {
            let mut st = self.lock();
            st.puts.push(job.clone());
            st.update_errors.pop_front().flatten()
        };
        if let Some(e) = injected {
            return Err(e);
        }
        let me = *self.me.lock().unwrap();
        self.write(Actor::Runner(me), job)
    }

    async fn upload_file(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        local: &Path,
        path: &str,
    ) -> Result<Object<Artifact>, ClientError> {
        let bytes = std::fs::read(local).map_err(|e| ClientError::file(local, e))?;
        let size = bytes.len() as u64;
        self.record(Upload {
            token: token.into(),
            task: task.clone(),
            path: path.into(),
            bytes: Some(bytes),
            report: None,
            puts_before: 0,
        })?;
        Ok(artifact(
            job,
            task,
            ArtifactKind::File {
                path: path.into(),
                content_type: "application/octet-stream".into(),
                blob: BlobState::Ready {
                    size,
                    sha256: String::new(),
                },
            },
        ))
    }

    async fn upload_report(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        path: &str,
        report: &TestReport,
    ) -> Result<Object<Artifact>, ClientError> {
        self.record(Upload {
            token: token.into(),
            task: task.clone(),
            path: path.into(),
            bytes: None,
            report: Some(report.counts),
            puts_before: 0,
        })?;
        Ok(artifact(
            job,
            task,
            ArtifactKind::TestReport {
                path: path.into(),
                format: TestFormat::Junit,
                counts: report.counts,
                blob: BlobState::Ready {
                    size: 0,
                    sha256: String::new(),
                },
            },
        ))
    }
}

impl FakeCp {
    /// Records `u`, or fails with the next injected upload error.
    fn record(&self, mut u: Upload) -> Result<(), ClientError> {
        let mut st = self.lock();
        if let Some(e) = st.upload_errors.pop_front() {
            return Err(e);
        }
        u.puts_before = st.puts.len();
        st.uploads.push(u);
        Ok(())
    }
}

fn artifact(job: JobId, task: &TaskKey, kind: ArtifactKind) -> Object<Artifact> {
    let now = Utc::now();
    Object {
        project: None,
        id: ArtifactId(1),
        name: String::new(),
        version: 1,
        created_at: now,
        updated_at: now,
        derived: (),
        spec: Artifact {
            job,
            task: Some(task.clone()),
            spec_run: None,
            kind,
        },
    }
}

/// What a fake task does.
#[derive(Clone, Debug)]
pub(crate) enum Behavior {
    /// Writes `output`, waits `delay`, exits with `code`.
    Exit {
        code: i32,
        delay: Duration,
        output: String,
    },
    /// Runs until signalled; ignores SIGTERM if `ignore_term`.
    Hang { ignore_term: bool },
}

#[derive(Default)]
pub(crate) struct ExecState {
    pub behaviors: HashMap<String, Behavior>,
    pub prepare_error: Option<String>,
    pub spawn_errors: HashSet<String>,
    pub spawned: Vec<(String, Instant)>,
    pub signals: Vec<(String, StopSignal)>,
    pub exited: Vec<(String, Instant)>,
    pub cleaned: Vec<bool>,
    pub envs: HashMap<String, BTreeMap<String, String>>,
    /// The work directory jobs get; `/fake/work` when unset.
    pub workdir: Option<String>,
    #[allow(clippy::type_complexity)]
    pub on_spawn: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

#[derive(Clone, Default)]
pub(crate) struct FakeExecutor {
    pub state: Arc<Mutex<ExecState>>,
}

impl FakeExecutor {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ExecState> {
        self.state.lock().unwrap()
    }

    pub(crate) fn set(&self, task: &str, b: Behavior) {
        self.lock().behaviors.insert(task.into(), b);
    }
}

impl Executor for FakeExecutor {
    type Env = FakeEnv;

    fn kind(&self) -> &'static str {
        "fake"
    }

    fn detect_metadata(&self) -> BTreeMap<String, Value> {
        BTreeMap::from([("executor_extra".into(), json!(true))])
    }

    async fn recover(&self) -> Result<RecoveryReport, ExecError> {
        Ok(RecoveryReport::default())
    }

    async fn prepare(&self, _job: &JobContext) -> Result<FakeEnv, ExecError> {
        let (error, workdir) = {
            let st = self.lock();
            (st.prepare_error.clone(), st.workdir.clone())
        };
        match error {
            Some(e) => Err(ExecError::Prepare(e)),
            None => Ok(FakeEnv {
                exec: self.clone(),
                workdir: workdir.unwrap_or_else(|| "/fake/work".into()),
            }),
        }
    }
}

pub(crate) struct FakeEnv {
    exec: FakeExecutor,
    workdir: String,
}

impl JobEnv for FakeEnv {
    type Task = FakeTask;

    fn workdir(&self) -> &str {
        &self.workdir
    }

    async fn spawn(&self, spec: TaskSpec) -> Result<FakeTask, ExecError> {
        let key = spec.key.to_string();
        let mut st = self.exec.lock();
        if st.spawn_errors.contains(&key) {
            return Err(ExecError::Spawn("no such file".into()));
        }
        if let Some(hook) = st.on_spawn.clone() {
            drop(st);
            hook(&key);
            st = self.exec.lock();
        }
        st.spawned.push((key.clone(), Instant::now()));
        st.envs.insert(key.clone(), spec.env);
        let behavior = st.behaviors.get(&key).cloned().unwrap_or(Behavior::Exit {
            code: 0,
            delay: Duration::ZERO,
            output: format!("hi {key}\n"),
        });
        let deadline = match &behavior {
            Behavior::Exit { delay, .. } => Some(Instant::now() + *delay),
            Behavior::Hang { .. } => None,
        };
        let ignore_term = matches!(behavior, Behavior::Hang { ignore_term: true });
        let (code, output) = match behavior {
            Behavior::Exit { code, output, .. } => (code, output),
            Behavior::Hang { .. } => (0, String::new()),
        };
        Ok(FakeTask {
            key,
            exec: self.exec.clone(),
            out: Some(spec.output),
            output,
            code,
            deadline,
            ignore_term,
            signal: Arc::new(Mutex::new(None)),
            notify: Arc::new(Notify::new()),
        })
    }

    async fn cleanup(self, keep: bool) -> Result<(), ExecError> {
        self.exec.lock().cleaned.push(keep);
        Ok(())
    }
}

pub(crate) struct FakeTask {
    key: String,
    exec: FakeExecutor,
    out: Option<mpsc::Sender<OutputChunk>>,
    output: String,
    code: i32,
    deadline: Option<Instant>,
    ignore_term: bool,
    signal: Arc<Mutex<Option<i32>>>,
    notify: Arc<Notify>,
}

impl TaskHandle for FakeTask {
    async fn wait(&mut self) -> Result<ExitOutcome, ExecError> {
        if let Some(out) = self.out.take() {
            if !self.output.is_empty() {
                let _ = out
                    .send(OutputChunk {
                        stream: OutputStream::Stdout,
                        bytes: self.output.clone().into(),
                    })
                    .await;
            }
            self.out = Some(out);
        }
        let outcome = loop {
            let notified = self.notify.notified();
            if let Some(s) = *self.signal.lock().unwrap() {
                break ExitOutcome::Signaled(s);
            }
            match self.deadline {
                Some(d) => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(d) => break ExitOutcome::Exited(self.code),
                        _ = notified => {}
                    }
                }
                None => notified.await,
            }
        };
        self.output.clear();
        self.out = None;
        self.exec
            .lock()
            .exited
            .push((self.key.clone(), Instant::now()));
        Ok(outcome)
    }

    async fn signal(&self, sig: StopSignal) -> Result<(), ExecError> {
        self.exec.lock().signals.push((self.key.clone(), sig));
        let n = match sig {
            StopSignal::Terminate if self.ignore_term => return Ok(()),
            StopSignal::Terminate => 15,
            StopSignal::Kill => 9,
        };
        self.signal.lock().unwrap().get_or_insert(n);
        self.notify.notify_waiters();
        Ok(())
    }
}

/// An in-memory [`LogSink`] with the server's append rules (strict seqs, identical re-sends are
/// no-ops, `log_seq_conflict` on different content), injectable failures and a hold gate.
#[derive(Clone)]
pub(crate) struct FakeLogSink {
    state: Arc<Mutex<LogState>>,
    held: Arc<watch::Sender<bool>>,
}

#[derive(Default)]
struct LogState {
    stored: BTreeMap<(JobId, TaskKey), Vec<LogChunkIn>>,
    attempts: Vec<Vec<LogChunkIn>>,
    failures: VecDeque<ClientError>,
}

impl Default for FakeLogSink {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            held: Arc::new(watch::Sender::new(false)),
        }
    }
}

impl FakeLogSink {
    fn lock(&self) -> MutexGuard<'_, LogState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next append fails with `err` (queued in order).
    pub(crate) fn fail_next(&self, err: ClientError) {
        self.lock().failures.push_back(err);
    }

    /// The next `n` appends fail with a transient 503.
    pub(crate) fn fail_transient(&self, n: usize) {
        for _ in 0..n {
            self.fail_next(ClientError::Api {
                status: 503,
                error: ApiError::new(Code::Unavailable, "unavailable"),
            });
        }
    }

    /// An API error with `code`, carrying `details.seq` if given.
    pub(crate) fn api_error(code: Code, seq: Option<i32>) -> ClientError {
        let mut error = ApiError::new(code, code.as_str());
        if let Some(seq) = seq {
            error = error.with_details(json!({ "seq": seq }));
        }
        ClientError::Api {
            status: code.http_status(),
            error,
        }
    }

    /// Appends block until [`Self::release`].
    pub(crate) fn hold(&self) {
        self.held.send_replace(true);
    }

    pub(crate) fn release(&self) {
        self.held.send_replace(false);
    }

    /// Every append attempt, in order, including failed ones.
    pub(crate) fn attempts(&self) -> Vec<Vec<LogChunkIn>> {
        self.lock().attempts.clone()
    }

    /// Every stored chunk over all tasks, in seq order per task.
    pub(crate) fn accepted(&self) -> Vec<LogChunkIn> {
        self.lock().stored.values().flatten().cloned().collect()
    }

    /// The concatenated data of `stream` over all stored chunks.
    pub(crate) fn text(&self, stream: LogStream) -> String {
        self.accepted()
            .into_iter()
            .filter(|c| c.stream == stream)
            .map(|c| c.data)
            .collect()
    }
}

impl LogSink for FakeLogSink {
    async fn append(
        &self,
        job: JobId,
        task: &TaskKey,
        chunks: &[LogChunkIn],
    ) -> Result<AppendLogsResponse, ClientError> {
        let mut held = self.held.subscribe();
        let _ = held.wait_for(|h| !*h).await;
        let mut st = self.lock();
        st.attempts.push(chunks.to_vec());
        if let Some(e) = st.failures.pop_front() {
            return Err(e);
        }
        let stored = st.stored.entry((job, task.clone())).or_default();
        let mut max = stored.last().map_or(-1, |c| c.seq);
        for c in chunks {
            if c.seq <= max {
                if stored.iter().find(|s| s.seq == c.seq) != Some(c) {
                    return Err(Self::api_error(Code::LogSeqConflict, Some(c.seq)));
                }
                continue;
            }
            stored.push(c.clone());
            max = c.seq;
        }
        Ok(AppendLogsResponse {
            accepted_through: max,
        })
    }
}
