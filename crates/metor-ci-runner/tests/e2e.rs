//! Runner end-to-end tests (plan 05 §10): a real server, the real `LocalExecutor`, tempdir work
//! dirs. `db_e2e_child_job_via_cli` runs the built `metor-ci` binary; it builds it first with
//! `$CARGO build -p metor-ci` (the runner can't dev-depend on the binary crate, which depends on
//! it), and cargo reports where it put it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use metor_ci_auth::Role;
use metor_ci_client::{Client, Mutate};
use metor_ci_runner::{
    LocalExecutor, Runner, RunnerConfig, RunnerError, Shutdown, StartArgs, Stopped,
};
use metor_ci_server::testing::{TestServer, spawn_test_server_with, test_store};
use metor_ci_types::api::{CreateJob, CreateTask, JobFilter, LogChunkIn, LogQuery};
use metor_ci_types::{
    Event, Job, JobFailure, JobId, JobState, LogStream, Object, RunnerSelector, TaskFailure,
    TaskKey, TaskState, TaskStateKind,
};
use serde_json::json;
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::task::JoinHandle;

const WAIT: Duration = Duration::from_secs(30);

struct Env {
    server: TestServer,
    admin: Client,
    dirs: std::sync::Mutex<Vec<TempDir>>,
}

struct Running {
    shutdown: Shutdown,
    task: JoinHandle<Result<Stopped, RunnerError>>,
    work_dir: PathBuf,
}

impl Running {
    async fn drain(self) -> Result<Stopped, RunnerError> {
        self.shutdown.drain();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("runner stops")
            .expect("runner task")
    }
}

fn t(id: &str, cmds: &[&str], deps: &[&str]) -> CreateTask {
    CreateTask {
        metadata: Default::default(),
        id: TaskKey::new(id).unwrap(),
        name: None,
        env_vars: BTreeMap::new(),
        cmds: cmds.iter().map(|c| c.to_string()).collect(),
        depends_on: deps.iter().map(|d| TaskKey::new(*d).unwrap()).collect(),
        timeout_secs: None,
        allow_failure: false,
        artifacts: Vec::new(),
        junit: Vec::new(),
        state: None,
    }
}

fn job(tasks: Vec<CreateTask>) -> CreateJob {
    CreateJob {
        gate: None,
        metadata: Default::default(),
        name: None,
        tasks,
        depends_on: vec![],
        parent: None,
        runner_selector: RunnerSelector::default(),
        allow_failure: false,
        queue: None,
        state: None,
    }
}

impl Env {
    async fn new(pool: PgPool) -> Self {
        Self::with(pool, |_| {}).await
    }

    async fn with(
        pool: PgPool,
        adjust: impl FnOnce(&mut metor_ci_server::config::ServerConfig),
    ) -> Self {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        let server = spawn_test_server_with(pool, adjust).await;
        let admin = Client::new(&server.url, &server.admin_token).unwrap();
        Self {
            server,
            admin,
            dirs: Default::default(),
        }
    }

    fn cfg(&self, name: &str) -> RunnerConfig {
        let dir = TempDir::new().unwrap();
        let mut cfg = RunnerConfig::new(&self.server.url, name, dir.path().join("work"));
        self.dirs.lock().unwrap().push(dir);
        cfg.heartbeat_secs = 1;
        cfg.kill_grace_secs = 1;
        cfg.claim_jitter_ms = 20;
        cfg.log_flush_ms = 50;
        cfg
    }

    fn runner(&self, cfg: RunnerConfig, takeover: bool) -> Running {
        let args = StartArgs {
            name: None,
            takeover,
        };
        let cfg = cfg.finalize(&args).unwrap();
        let token = self.server.mint(Role::Runner, Some(cfg.name()));
        let client = Client::new(&self.server.url, token.clone()).unwrap();
        let work_dir = cfg.work_dir();
        let exec = LocalExecutor::from_config(&cfg);
        let shutdown = Shutdown::new();
        let runner = Runner::new(client, exec, cfg, token, takeover);
        let task = tokio::spawn(runner.run(shutdown.clone()));
        Running {
            shutdown,
            task,
            work_dir,
        }
    }

    fn start(&self, name: &str) -> Running {
        self.runner(self.cfg(name), true)
    }

    async fn create(&self, j: CreateJob) -> Object<Job> {
        self.admin
            .project("default")
            .jobs()
            .create(&j)
            .await
            .unwrap()
    }

    async fn wait_for(
        &self,
        id: JobId,
        what: &str,
        f: impl Fn(&Object<Job>) -> bool,
    ) -> Object<Job> {
        let deadline = Instant::now() + WAIT;
        loop {
            let j = self.admin.project("default").jobs().get(id).await.unwrap();
            if f(&j) {
                return j;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {j:#?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn terminal(&self, id: JobId) -> Object<Job> {
        self.wait_for(id, "terminal", |j| j.spec.state.is_terminal())
            .await
    }

    async fn task_running(&self, id: JobId, key: &str) -> Object<Job> {
        self.wait_for(id, "task running", |j| {
            task_kind(j, key) == TaskStateKind::Running
        })
        .await
    }

    async fn logs(&self, id: JobId, key: &str) -> Vec<(i32, LogStream, String)> {
        let page = self
            .admin
            .logs(id, TaskKey::new(key).unwrap())
            .read(&LogQuery::default())
            .await
            .unwrap();
        page.chunks
            .into_iter()
            .map(|c| (c.seq, c.stream, c.data))
            .collect()
    }

    async fn log_text(&self, id: JobId, key: &str, stream: LogStream) -> String {
        self.logs(id, key)
            .await
            .into_iter()
            .filter(|c| c.1 == stream)
            .map(|c| c.2)
            .collect()
    }

    async fn wait_log(&self, id: JobId, key: &str, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while !self
            .log_text(id, key, LogStream::System)
            .await
            .contains(needle)
        {
            assert!(
                Instant::now() < deadline,
                "log line {needle:?} never appeared"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn runner_registered(&self, name: &str) -> Object<metor_ci_types::Runner> {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(r) = self.admin.runners().get(name).await {
                return r;
            }
            assert!(Instant::now() < deadline, "runner {name} never registered");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn task_kind(j: &Object<Job>, key: &str) -> TaskStateKind {
    j.spec.task(key).unwrap().state.kind()
}

fn times(j: &Object<Job>, key: &str) -> (DateTime<Utc>, DateTime<Utc>) {
    let s = &j.spec.task(key).unwrap().state;
    (
        s.started_at().expect("started_at (D62)"),
        s.finished_at().expect("finished_at"),
    )
}

/// Running or sleeping (a zombie is dead, just not reaped yet).
fn pid_alive(pid: &str) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid.trim()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&out.stdout);
    !state.trim().is_empty() && !state.trim_start().starts_with('Z')
}

#[sqlx::test(migrations = false)]
async fn db_e2e_registers_and_heartbeats(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("hb-1");
    let first = env.runner_registered("hb-1").await;
    assert_eq!(first.spec.metadata["executor"], "local");
    assert!(first.spec.metadata.contains_key("memory"));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let later = env.admin.runners().get("hb-1").await.unwrap();
    assert!(
        later.spec.last_seen > first.spec.last_seen,
        "last_seen advances"
    );
    assert_eq!(
        later.version, first.version,
        "touch keeps the version (D35)"
    );
    assert!(later.derived.online);
    assert_eq!(r.drain().await.unwrap(), Stopped::Drained);
}

#[sqlx::test(migrations = false)]
async fn db_e2e_reregister_adopts_existing_runner(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut cfg = env.cfg("re-1");
    cfg.metadata.insert("tags".into(), json!(["a"]));
    let r = env.runner(cfg.clone(), true);
    let first = env.runner_registered("re-1").await;
    r.drain().await.unwrap();
    cfg.metadata.insert("tags".into(), json!(["b"]));
    let r = env.runner(cfg, true);
    let second = env
        .wait_for_runner("re-1", |o| {
            o.spec.metadata.get("tags") == Some(&json!(["b"]))
        })
        .await;
    assert_eq!(first.id, second.id);
    r.drain().await.unwrap();
}

impl Env {
    async fn wait_for_runner(
        &self,
        name: &str,
        f: impl Fn(&Object<metor_ci_types::Runner>) -> bool,
    ) -> Object<metor_ci_types::Runner> {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(r) = self.admin.runners().get(name).await
                && f(&r)
            {
                return r;
            }
            assert!(Instant::now() < deadline, "runner condition not reached");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[sqlx::test(migrations = false)]
async fn db_e2e_duplicate_runner_exits(pool: PgPool) {
    let env = Env::new(pool).await;
    let a = env.start("dup-1");
    env.runner_registered("dup-1").await;
    let b = env.runner(env.cfg("dup-1"), false);
    let res = tokio::time::timeout(WAIT, b.task).await.unwrap().unwrap();
    assert!(
        matches!(res, Err(RunnerError::NameLiveElsewhere(_))),
        "{res:?}"
    );
    a.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_multi_task_dag_succeeds(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("dag-1");
    let j = env
        .create(job(vec![
            t("a", &["echo a1", "echo a2 >&2", "echo a3"], &[]),
            t("b", &["echo b1", "sleep 0.6", "echo b2"], &["a"]),
            t("c", &["echo c1", "sleep 0.6", "echo c2"], &["a"]),
            t(
                "d",
                &["for i in $(seq 1 200); do echo line-$i; done"],
                &["b", "c"],
            ),
        ]))
        .await;
    let done = env.terminal(j.id).await;
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}"
    );
    for k in ["a", "b", "c", "d"] {
        assert_eq!(task_kind(&done, k), TaskStateKind::Succeeded);
    }
    let (a, b, c, d) = (
        times(&done, "a"),
        times(&done, "b"),
        times(&done, "c"),
        times(&done, "d"),
    );
    assert!(b.0 >= a.1 && c.0 >= a.1, "b and c start after a");
    assert!(b.0 < c.1 && c.0 < b.1, "b and c overlap");
    assert!(d.0 >= b.1 && d.0 >= c.1, "d starts after b and c");

    let logs = env.logs(j.id, "a").await;
    let seqs: Vec<i32> = logs.iter().map(|c| c.0).collect();
    assert_eq!(
        seqs,
        (0..seqs.len() as i32).collect::<Vec<_>>(),
        "no seq gaps"
    );
    assert_eq!(env.log_text(j.id, "a", LogStream::Stdout).await, "a1\na3\n");
    assert_eq!(env.log_text(j.id, "a", LogStream::Stderr).await, "a2\n");
    let sys = env.log_text(j.id, "a", LogStream::System).await;
    assert!(sys.contains("exited with code 0"), "{sys}");
    let expected: String = (1..=200).map(|i| format!("line-{i}\n")).collect();
    assert_eq!(env.log_text(j.id, "d", LogStream::Stdout).await, expected);
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_failed_task_skips_dependents(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("fail-1");
    let j = env
        .create(job(vec![
            t("a", &["exit 3"], &[]),
            t("b", &["true"], &["a"]),
            t("c", &["true"], &[]),
        ]))
        .await;
    let done = env.terminal(j.id).await;
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        }
    ));
    assert!(matches!(
        done.spec.task("a").unwrap().state,
        TaskState::Failed {
            reason: TaskFailure::ExitCode { code: 3 },
            ..
        }
    ));
    assert_eq!(task_kind(&done, "b"), TaskStateKind::Skipped);
    assert_eq!(task_kind(&done, "c"), TaskStateKind::Succeeded);
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_allow_failure_task_does_not_fail_job(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("af-1");
    let mut a = t("a", &["false | true", "false"], &[]);
    a.allow_failure = true;
    let j = env.create(job(vec![a, t("b", &["true"], &["a"])])).await;
    let done = env.terminal(j.id).await;
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}"
    );
    assert_eq!(task_kind(&done, "a"), TaskStateKind::Failed);
    assert_eq!(task_kind(&done, "b"), TaskStateKind::Succeeded);
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_cancel_running_job(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("cancel-1");
    let j = env
        .create(job(vec![
            t(
                "a",
                &["sleep 30 &", "echo $! > \"$METOR_CI_WORKDIR/pid\"", "wait"],
                &[],
            ),
            t("b", &["true"], &["a"]),
        ]))
        .await;
    env.task_running(j.id, "a").await;
    let pid_file = r.work_dir.join("jobs").join(j.id.to_string()).join("pid");
    let deadline = Instant::now() + WAIT;
    while !pid_file.exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(pid_alive(&pid));
    env.admin
        .project("default")
        .jobs()
        .cancel(j.id)
        .await
        .unwrap();
    // Watch delivery can lag under load, so time from the runner acting on the cancel.
    env.wait_log(j.id, "a", "sending SIGTERM").await;
    let acted = Instant::now();
    while pid_alive(&pid) {
        assert!(
            acted.elapsed() < Duration::from_secs(2),
            "process gone within grace + 1 s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let done = env.terminal(j.id).await;
    assert!(
        matches!(done.spec.state, JobState::Cancelled { .. }),
        "{done:#?}"
    );
    assert_eq!(task_kind(&done, "a"), TaskStateKind::Cancelled);
    assert_eq!(
        task_kind(&done, "b"),
        TaskStateKind::Cancelled,
        "pending tasks are cancelled"
    );
    assert!(!pid_alive(&pid), "the task's children are gone");
    let sys = env.log_text(j.id, "a", LogStream::System).await;
    assert!(sys.contains("cancelled"), "{sys}");
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_term_ignoring_task_is_sigkilled(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("term-1");
    let j = env
        .create(job(vec![t(
            "a",
            &["trap '' TERM", "while true; do sleep 0.1; done"],
            &[],
        )]))
        .await;
    env.task_running(j.id, "a").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    env.admin
        .project("default")
        .jobs()
        .cancel(j.id)
        .await
        .unwrap();
    env.wait_log(j.id, "a", "sending SIGTERM").await;
    let acted = Instant::now();
    let done = env.terminal(j.id).await;
    let took = acted.elapsed();
    assert!(
        took >= Duration::from_millis(700) && took < Duration::from_secs(5),
        "{took:?}"
    );
    assert_eq!(task_kind(&done, "a"), TaskStateKind::Cancelled);
    let sys = env.log_text(j.id, "a", LogStream::System).await;
    assert!(sys.contains("SIGKILL"), "{sys}");
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_task_timeout(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("to-1");
    let mut a = t("a", &["sleep 30"], &[]);
    a.timeout_secs = Some(1);
    let j = env.create(job(vec![a])).await;
    let done = env.terminal(j.id).await;
    assert!(matches!(
        done.spec.task("a").unwrap().state,
        TaskState::Failed {
            reason: TaskFailure::Timeout,
            ..
        }
    ));
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        }
    ));
    let (s, f) = times(&done, "a");
    assert!((f - s).num_milliseconds() < 4000);
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_two_runners_claim_race(pool: PgPool) {
    let env = Env::new(pool).await;
    let as_of = env
        .admin
        .project("default")
        .jobs()
        .list(&JobFilter::default(), &Default::default())
        .await
        .unwrap()
        .as_of;
    let mut events = env
        .admin
        .project("default")
        .jobs()
        .watch(JobFilter::default(), Some(as_of));
    let mk = |name: &str| {
        let mut cfg = env.cfg(name);
        cfg.max_concurrent_jobs = 4;
        cfg.claim_jitter_ms = 0;
        env.runner(cfg, true)
    };
    let (r1, r2) = (mk("race-1"), mk("race-2"));
    env.runner_registered("race-1").await;
    env.runner_registered("race-2").await;
    let mut ids = Vec::new();
    for _ in 0..20 {
        ids.push(env.create(job(vec![t("a", &["true"], &[])])).await.id);
    }
    let mut claims: BTreeMap<JobId, Vec<i64>> = BTreeMap::new();
    let mut finished = 0;
    while finished < ids.len() {
        let ev = tokio::time::timeout(WAIT, events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Event::Update { object, .. } = ev else {
            continue;
        };
        match object.spec.state {
            JobState::Claimed { runner_id, .. } => {
                claims.entry(object.id).or_default().push(runner_id.0)
            }
            ref s if s.is_terminal() => {
                assert!(matches!(s, JobState::Succeeded { .. }), "{object:#?}");
                finished += 1;
            }
            _ => {}
        }
    }
    for id in &ids {
        assert_eq!(
            claims.get(id).map(Vec::len),
            Some(1),
            "job {id} claimed exactly once: {claims:?}"
        );
    }
    r1.drain().await.unwrap();
    r2.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_selector_mismatch_not_claimed(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut cfg = env.cfg("sel-1");
    cfg.metadata.insert("tags".into(), json!(["gpu"]));
    let r = env.runner(cfg, true);
    let mut other = job(vec![t("a", &["true"], &[])]);
    other.runner_selector = RunnerSelector::exact("os", "plan9");
    let other = env.create(other).await;
    let mut mine = job(vec![t("a", &["true"], &[])]);
    mine.runner_selector = RunnerSelector::all([
        RunnerSelector::contains("tags", "gpu"),
        RunnerSelector::exact("os", std::env::consts::OS),
    ]);
    let mine = env.create(mine).await;
    let done = env.terminal(mine.id).await;
    assert!(matches!(done.spec.state, JobState::Succeeded { .. }));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        env.admin
            .project("default")
            .jobs()
            .get(other.id)
            .await
            .unwrap()
            .spec
            .state,
        JobState::Pending
    );
    r.drain().await.unwrap();
}

#[ignore]
#[sqlx::test(migrations = false)]
async fn db_e2e_capacity_limit_respected(pool: PgPool) {
    let env = Env::new(pool).await;
    let as_of = env
        .admin
        .project("default")
        .jobs()
        .list(&JobFilter::default(), &Default::default())
        .await
        .unwrap()
        .as_of;
    let mut events = env
        .admin
        .project("default")
        .jobs()
        .watch(JobFilter::default(), Some(as_of));
    let mut cfg = env.cfg("cap-1");
    cfg.max_concurrent_jobs = 2;
    let r = env.runner(cfg, true);
    for _ in 0..5 {
        env.create(job(vec![t("a", &["sleep 0.4"], &[])])).await;
    }
    let mut owned = std::collections::HashSet::new();
    let (mut max, mut finished) = (0, 0);
    while finished < 5 {
        let ev = tokio::time::timeout(WAIT, events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Some(o) = ev.object() else { continue };
        if o.spec.state.owner().is_some() {
            owned.insert(o.id);
        } else if o.spec.state.is_terminal() {
            owned.remove(&o.id);
            finished += 1;
        }
        max = max.max(owned.len());
    }
    assert_eq!(max, 2);
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_task_env_injected(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut cfg = env.cfg("env-1");
    cfg.env.insert("FROM_RUNNER".into(), "r".into());
    cfg.env.insert("OVERRIDE".into(), "runner".into());
    cfg.env_strip = vec!["LANG".into()];
    let r = env.runner(cfg, true);
    let mut a = t("a", &["env"], &[]);
    a.env_vars.insert("OVERRIDE".into(), "task".into());
    let j = env.create(job(vec![a])).await;
    let done = env.terminal(j.id).await;
    assert!(matches!(done.spec.state, JobState::Succeeded { .. }));
    let out = env.log_text(j.id, "a", LogStream::Stdout).await;
    let vars: BTreeMap<&str, &str> = out.lines().filter_map(|l| l.split_once('=')).collect();
    let ws = r.work_dir.join("jobs").join(j.id.to_string());
    assert_eq!(vars["CI"], "true");
    assert_eq!(vars["METOR_CI"], "true");
    assert_eq!(vars["METOR_CI_JOB_ID"], j.id.to_string());
    assert_eq!(vars["METOR_CI_TASK_KEY"], "a");
    assert_eq!(vars["METOR_CI_RUNNER_NAME"], "env-1");
    assert_eq!(vars["METOR_CI_WORKDIR"], ws.to_str().unwrap());
    assert!(vars["METOR_CI_API_URL"].starts_with(&env.server.url));
    assert_eq!(vars["FROM_RUNNER"], "r");
    assert_eq!(vars["OVERRIDE"], "task");
    assert_eq!(
        vars.get("PATH").copied(),
        std::env::var("PATH").ok().as_deref(),
        "host env inherited"
    );
    assert!(!vars.contains_key("LANG"), "env_strip");
    let runner_token = env.server.mint(Role::Runner, Some("env-1"));
    assert_ne!(vars["METOR_CI_TOKEN"], runner_token);
    assert!(
        vars["METOR_CI_TOKEN"].len() > runner_token.len(),
        "an attenuated token"
    );
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_job_token_scoped(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("tok-1");
    let j = env
        .create(job(vec![t(
            "a",
            &["echo \"$METOR_CI_TOKEN\"", "sleep 30"],
            &[],
        )]))
        .await;
    env.task_running(j.id, "a").await;
    let deadline = Instant::now() + WAIT;
    let token = loop {
        let out = env.log_text(j.id, "a", LogStream::Stdout).await;
        if let Some(t) = out.lines().next() {
            break t.to_string();
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let scoped = Client::new(&env.server.url, token).unwrap();
    let mut child = job(vec![t("x", &["true"], &[])]);
    child.runner_selector = RunnerSelector::exact("os", "plan9");
    let child = scoped
        .project("default")
        .jobs()
        .create(&child)
        .await
        .unwrap();
    assert_eq!(child.spec.parent, Some(j.id));

    let me = env.admin.runners().get("tok-1").await.unwrap();
    let mut claim = child.clone();
    claim.spec.state = JobState::Claimed {
        runner_id: me.id,
        claimed_at: Default::default(),
    };
    let err = scoped
        .project("default")
        .jobs()
        .update(&claim)
        .await
        .unwrap_err();
    assert_eq!(
        metor_ci_types::Coded::http_status(&err),
        403,
        "claim with a job token: {err:?}"
    );
    let chunk = LogChunkIn {
        seq: 10_000,
        stream: LogStream::Stdout,
        data: "x".into(),
    };
    let err = scoped
        .logs(j.id, TaskKey::new("a").unwrap())
        .append(&[chunk])
        .await
        .unwrap_err();
    assert_eq!(
        metor_ci_types::Coded::http_status(&err),
        403,
        "log append with a job token: {err:?}"
    );

    env.admin
        .project("default")
        .jobs()
        .cancel(j.id)
        .await
        .unwrap();
    env.terminal(j.id).await;
    let err = scoped
        .project("default")
        .jobs()
        .create(&job(vec![t("y", &["true"], &[])]))
        .await
        .unwrap_err();
    assert!(
        err.is(metor_ci_types::Code::TokenScopeInvalid),
        "dead once the job is terminal: {err:?}"
    );
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_restart_abandons_orphaned_jobs(pool: PgPool) {
    let env = Env::new(pool).await;
    // A previous process registered, claimed and started a task, then died.
    let token = env.server.mint(Role::Runner, Some("orphan-1"));
    let dead = Client::new(&env.server.url, token).unwrap();
    let me = dead
        .runners()
        .register("orphan-1", BTreeMap::new())
        .await
        .unwrap();
    let j = env
        .create(job(vec![t("a", &["true"], &[]), t("b", &["true"], &["a"])]))
        .await;
    let claimed = dead
        .project("default")
        .jobs()
        .retry_on_conflict(j.id, |o| {
            o.spec.state = JobState::Running {
                runner_id: me.id,
                started_at: Default::default(),
            };
            Ok(Mutate::Write)
        })
        .await
        .unwrap();
    dead.project("default")
        .jobs()
        .retry_on_conflict_from(claimed, |o| {
            o.spec.tasks[0].state = TaskState::Running {
                started_at: Default::default(),
            };
            Ok(Mutate::Write)
        })
        .await
        .unwrap();
    let r = env.start("orphan-1");
    let done = env.terminal(j.id).await;
    assert!(
        matches!(
            done.spec.state,
            JobState::Failed {
                reason: JobFailure::RunnerLost,
                ..
            }
        ),
        "{done:#?}"
    );
    assert!(matches!(
        done.spec.task("a").unwrap().state,
        TaskState::Failed {
            reason: TaskFailure::RunnerLost,
            ..
        }
    ));
    assert_eq!(task_kind(&done, "b"), TaskStateKind::Skipped);
    // The restarted runner keeps working.
    let next = env.create(job(vec![t("a", &["true"], &[])])).await;
    assert!(matches!(
        env.terminal(next.id).await.spec.state,
        JobState::Succeeded { .. }
    ));
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_setup_failure_fails_roots(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("setup-1");
    env.runner_registered("setup-1").await;
    std::fs::create_dir_all(&r.work_dir).unwrap();
    let _ = std::fs::remove_dir_all(r.work_dir.join("jobs"));
    std::fs::write(r.work_dir.join("jobs"), "not a dir").unwrap();
    let j = env
        .create(job(vec![t("a", &["true"], &[]), t("b", &["true"], &["a"])]))
        .await;
    let done = env.terminal(j.id).await;
    assert!(
        matches!(
            done.spec.state,
            JobState::Failed {
                reason: JobFailure::RunnerError,
                ..
            }
        ),
        "{done:#?}"
    );
    match &done.spec.task("a").unwrap().state {
        TaskState::Failed {
            reason: TaskFailure::RunnerError { code, .. },
            ..
        } => assert_eq!(code, "MCI-4001"),
        s => panic!("{s:?}"),
    }
    assert_eq!(task_kind(&done, "b"), TaskStateKind::Skipped);
    assert!(
        env.log_text(j.id, "a", LogStream::System)
            .await
            .contains("MCI-4001")
    );
    r.drain().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_e2e_graceful_shutdown_drains(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("drain-1");
    let j = env
        .create(job(vec![t("a", &["sleep 1", "echo done"], &[])]))
        .await;
    env.task_running(j.id, "a").await;
    r.shutdown.drain();
    let later = env.create(job(vec![t("a", &["true"], &[])])).await;
    let stopped = tokio::time::timeout(WAIT, r.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stopped, Stopped::Drained);
    let done = env.admin.project("default").jobs().get(j.id).await.unwrap();
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}"
    );
    assert_eq!(env.log_text(j.id, "a", LogStream::Stdout).await, "done\n");
    assert_eq!(
        env.admin
            .project("default")
            .jobs()
            .get(later.id)
            .await
            .unwrap()
            .spec
            .state,
        JobState::Pending
    );
}

#[sqlx::test(migrations = false)]
async fn db_e2e_abort_abandons_running_jobs(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = env.start("abort-1");
    let j = env.create(job(vec![t("a", &["sleep 30"], &[])])).await;
    env.task_running(j.id, "a").await;
    r.shutdown.drain();
    r.shutdown.abort();
    let stopped = tokio::time::timeout(WAIT, r.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stopped, Stopped::Aborted);
    let done = env.admin.project("default").jobs().get(j.id).await.unwrap();
    assert!(
        matches!(
            done.spec.state,
            JobState::Failed {
                reason: JobFailure::RunnerLost,
                ..
            }
        ),
        "{done:#?}"
    );
}

/// The built `metor-ci` binary (see the module docs).
fn metor_ci_bin() -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = std::process::Command::new(cargo)
        .args(["build", "-q", "-p", "metor-ci", "--bin", "metor-ci"])
        .args(["--message-format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "building metor-ci failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Cargo's layout under `target` isn't stable, so it says where the binary is.
    serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<serde_json::Value>()
        .map(Result::unwrap)
        .filter(|message| message["target"]["name"] == "metor-ci")
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .expect("cargo reports the metor-ci executable")
}

#[sqlx::test(migrations = false)]
async fn db_e2e_child_job_via_cli(pool: PgPool) {
    let bin = tokio::task::spawn_blocking(metor_ci_bin).await.unwrap();
    let env = Env::new(pool).await;
    let home = TempDir::new().unwrap();
    let mut cfg = env.cfg("cli-1");
    cfg.max_concurrent_jobs = 2;
    cfg.env
        .insert("MCI".into(), bin.to_string_lossy().into_owned());
    cfg.env.insert(
        "XDG_CONFIG_HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    cfg.env.insert("NO_COLOR".into(), "1".into());
    let r = env.runner(cfg, true);
    let file = r#"{"name": "from-file", "tasks": [{"id": "f", "cmds": ["echo from file"]}]}"#;
    let j = env
        .create(job(vec![t(
            "main",
            &[
                "\"$MCI\" job run -n child -o raw --wait -- echo child-ran",
                &format!("echo '{file}' | \"$MCI\" job create -f - --format json -o raw"),
            ],
            &[],
        )]))
        .await;
    let done = env.terminal(j.id).await;
    let out = env.log_text(j.id, "main", LogStream::Stdout).await;
    let err = env.log_text(j.id, "main", LogStream::Stderr).await;
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}\n{out}\n{err}"
    );
    let children = env
        .admin
        .project("default")
        .jobs()
        .list(
            &JobFilter {
                parent: Some(j.id),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap()
        .items;
    let names: std::collections::BTreeSet<&str> =
        children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["child", "from-file"].into_iter().collect(),
        "{out}\n{err}"
    );
    let child = children.iter().find(|c| c.name == "child").unwrap();
    assert!(matches!(child.spec.state, JobState::Succeeded { .. }));
    assert_eq!(
        env.log_text(child.id, "main", LogStream::Stdout).await,
        "child-ran\n"
    );
    r.drain().await.unwrap();
}

/// A parent whose task finishes waits for its child without holding the runner's only slot, so
/// the child runs on the same runner and the parent then succeeds (D116).
#[sqlx::test(migrations = false)]
async fn db_e2e_waiting_parent_frees_its_slot(pool: PgPool) {
    let env = Env::new(pool).await;
    let mut cfg = env.cfg("one-slot");
    cfg.max_concurrent_jobs = 1;
    let r = env.runner(cfg, true);
    let parent = env
        .create(job(vec![t(
            "spawn",
            &["echo \"$METOR_CI_TOKEN\"", "sleep 1"],
            &[],
        )]))
        .await;
    env.task_running(parent.id, "spawn").await;
    let deadline = Instant::now() + WAIT;
    let token = loop {
        let out = env.log_text(parent.id, "spawn", LogStream::Stdout).await;
        if let Some(t) = out.lines().next() {
            break t.to_string();
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let scoped = Client::new(&env.server.url, token).unwrap();
    let child = scoped
        .project("default")
        .jobs()
        .create(&job(vec![t("work", &["sleep 0.5"], &[])]))
        .await
        .unwrap();
    assert_eq!(child.spec.parent, Some(parent.id));

    let waiting = env
        .wait_for(parent.id, "waiting", |j| {
            j.spec.state.kind() == metor_ci_types::JobStateKind::Waiting
        })
        .await;
    assert_eq!(waiting.spec.state.owner(), None);
    let child = env.terminal(child.id).await;
    assert_eq!(
        child.spec.state.kind(),
        metor_ci_types::JobStateKind::Succeeded
    );
    let parent = env.terminal(parent.id).await;
    assert_eq!(
        parent.spec.state.kind(),
        metor_ci_types::JobStateKind::Succeeded
    );
    r.drain().await.unwrap();
}

/// A task records metadata on its run with `metor-ci meta`; a later task sees it, with the
/// job's and the run's, as `METOR_CI_META_*` (D155, D157).
#[sqlx::test(migrations = false)]
async fn db_e2e_tasks_record_and_read_metadata(pool: PgPool) {
    let bin = tokio::task::spawn_blocking(metor_ci_bin).await.unwrap();
    let env = Env::new(pool).await;
    let home = TempDir::new().unwrap();
    let mut cfg = env.cfg("meta-1");
    cfg.env
        .insert("MCI".into(), bin.to_string_lossy().into_owned());
    cfg.env.insert(
        "XDG_CONFIG_HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    cfg.env.insert("NO_COLOR".into(), "1".into());
    let r = env.runner(cfg, true);
    let program = r#"
def main():
    record = task("record", ['"$MCI" meta set --run git.commit=abc123 -o raw'])
    read = task("read", [
        'test "$METOR_CI_META_GIT_COMMIT" = abc123',
        'test "$METOR_CI_META_GIT_BRANCH" = main',
        'test "$METOR_CI_META_TEAM" = ci',
        'echo "$METOR_CI_META_STEP"',
    ], depends_on = ["record"], metadata = {"step": "read"})
    return run([job("j", [record, read], metadata = {"team": "ci"})],
               metadata = {"git.branch": "main"})
"#;
    let specs = env.admin.project("default").job_specs();
    specs
        .create(&metor_ci_types::api::CreateJobSpec {
            name: "meta".into(),
            description: None,
            program: program.into(),
        })
        .await
        .unwrap();
    let created = specs.run("meta", Default::default()).await.unwrap();
    let id = created.first_job().unwrap();
    let done = env.terminal(id).await;
    let out = env.log_text(id, "read", LogStream::Stdout).await;
    let err = format!(
        "{}{}",
        env.log_text(id, "record", LogStream::Stderr).await,
        env.log_text(id, "read", LogStream::Stderr).await
    );
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}\n{out}\n{err}"
    );
    assert_eq!(out, "read\n");
    let run = specs.spec_run("meta", 1).await.unwrap();
    assert_eq!(
        run.metadata.get("git.commit"),
        Some(&serde_json::json!("abc123"))
    );
    r.drain().await.unwrap();
}

/// Declared outputs and the `artifact` CLI against a real store: the runner uploads the globs'
/// matches after a failing task, and the task itself uploads and downloads with its job token.
#[sqlx::test(migrations = false)]
async fn db_e2e_outputs_reach_the_store(pool: PgPool) {
    let bin = tokio::task::spawn_blocking(metor_ci_bin).await.unwrap();
    let store = test_store().await;
    let env = Env::with(pool, |c| c.artifacts = Some(store)).await;
    let home = TempDir::new().unwrap();
    let mut cfg = env.cfg("outputs-1");
    cfg.env
        .insert("MCI".into(), bin.to_string_lossy().into_owned());
    cfg.env.insert(
        "XDG_CONFIG_HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    cfg.env.insert("NO_COLOR".into(), "1".into());
    let _r = env.runner(cfg, true);
    let junit = r#"<testsuites time="1.5"><testsuite name="s"><testcase name="ok" time="0.5"/><testcase name="bad"><failure message="boom">trace</failure></testcase></testsuite></testsuites>"#;
    let mut build = t(
        "build",
        &[
            "mkdir -p dist && printf bundle > dist/app.tar.gz",
            &format!("printf '%s' '{junit}' > junit.xml"),
            "printf 'by hand' > notes.txt",
            "\"$MCI\" -o raw artifact upload notes.txt",
            "mkdir dl && \"$MCI\" -o raw artifact download notes.txt -d dl",
            "test \"$(cat dl/notes.txt)\" = 'by hand'",
            "echo 'Deployed **staging**' | \"$MCI\" -o raw annotate --style warning --card deploy",
            "\"$MCI\" -o raw annotate --card gone 'soon gone'",
            "\"$MCI\" -o raw annotate --card gone --remove",
            "printf 'def main(ctx = None):\\n    return job(\"deploy\", [task(\"t\", \"echo %%d\" %% ctx.action.job)])\\n' > deploy.star",
            "\"$MCI\" -o raw action add --label Deploy -f deploy.star",
            "exit 3",
        ],
        &[],
    );
    build.artifacts = vec!["dist/*".into()];
    build.junit = vec!["junit.xml".into()];
    let j = env.create(job(vec![build])).await;
    let done = env.terminal(j.id).await;
    let out = env.log_text(j.id, "build", LogStream::Stderr).await;
    let system = env.log_text(j.id, "build", LogStream::System).await;
    assert!(
        matches!(done.spec.state, JobState::Failed { .. }),
        "{done:#?}\n{out}\n{system}"
    );
    assert!(system.contains("exited with code 3"), "{system}\n{out}");
    assert!(
        system.contains("uploaded dist/app.tar.gz (6 B) as artifact #"),
        "{system}"
    );
    assert!(
        system.contains("uploaded junit.xml as test report #")
            && system.contains("1 passed, 1 failed"),
        "{system}"
    );

    let api = env.admin.artifacts();
    let cards = metor_ci_types::api::ArtifactFilter {
        job: Some(vec![j.id]),
        kind: Some(vec![metor_ci_types::ArtifactKindName::Annotation]),
        ..Default::default()
    };
    let actions = metor_ci_types::api::ArtifactFilter {
        job: Some(vec![j.id]),
        kind: Some(vec![metor_ci_types::ArtifactKindName::Action]),
        ..Default::default()
    };
    let actions = api.list(&actions, &Default::default()).await.unwrap().items;
    assert_eq!(actions.len(), 1, "{actions:#?}");
    let ran = api
        .run(actions[0].id, &metor_ci_types::api::RunAction::default())
        .await
        .unwrap();
    let made = env.admin.jobs().get(ran.jobs[0]).await.unwrap();
    assert_eq!(made.spec.tasks[0].cmds, [format!("echo {}", j.id)]);
    let cards = api.list(&cards, &Default::default()).await.unwrap().items;
    assert_eq!(cards.len(), 1, "{cards:#?}");
    match &cards[0].spec.kind {
        metor_ci_types::artifact::ArtifactKind::Annotation {
            context,
            style,
            body,
        } => {
            assert_eq!(context, "deploy");
            assert_eq!(*style, metor_ci_types::artifact::AnnotationStyle::Warning);
            assert_eq!(body, "Deployed **staging**\n");
        }
        other => panic!("{other:?}"),
    }
    let filter = metor_ci_types::api::ArtifactFilter {
        job: Some(vec![j.id]),
        kind: Some(vec![
            metor_ci_types::ArtifactKindName::File,
            metor_ci_types::ArtifactKindName::TestReport,
        ]),
        ..Default::default()
    };
    let mut got = api.list(&filter, &Default::default()).await.unwrap().items;
    got.sort_by(|a, b| a.spec.name().cmp(b.spec.name()));
    let names: Vec<(&str, metor_ci_types::ArtifactKindName)> = got
        .iter()
        .map(|a| (a.spec.name(), a.spec.kind_name()))
        .collect();
    use metor_ci_types::ArtifactKindName::{File, TestReport};
    assert_eq!(
        names,
        [
            ("dist/app.tar.gz", File),
            ("junit.xml", TestReport),
            ("notes.txt", File),
        ]
    );
    assert!(
        got.iter()
            .all(|a| a.spec.task.as_ref().is_some_and(|k| k.as_str() == "build"))
    );
    assert!(
        got.iter()
            .all(|a| a.spec.blob().is_some_and(|b| b.is_ready()))
    );
    let bytes = api
        .download(got[0].id)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"bundle");
    let cases: Vec<metor_ci_types::test_report::TestCase> = serde_json::from_slice(
        &api.download(got[1].id)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cases.len(), 2);
    assert_eq!(cases[1].output.as_deref(), Some("trace"));
    match &got[1].spec.kind {
        metor_ci_types::artifact::ArtifactKind::TestReport { counts, .. } => {
            assert_eq!(counts.duration_ms, Some(1500));
        }
        other => panic!("{other:?}"),
    }
}

/// A task asks for an ID token with `metor-ci oidc token`; it verifies against the server's JWKS
/// and names the task's job, and the job's audit list records the task (plan 23).
#[sqlx::test(migrations = false)]
async fn db_e2e_tasks_get_id_tokens(pool: PgPool) {
    let bin = tokio::task::spawn_blocking(metor_ci_bin).await.unwrap();
    let keys = TempDir::new().unwrap();
    let key = metor_ci_auth::OidcKey::generate().unwrap();
    let key_path = metor_ci_auth::write_oidc(&key, keys.path(), false).unwrap();
    let env = Env::with(pool, |c| {
        c.oidc = Some(metor_ci_server::config::IdTokenConfig::new(key_path));
    })
    .await;
    let home = TempDir::new().unwrap();
    let mut cfg = env.cfg("oidc-1");
    cfg.env
        .insert("MCI".into(), bin.to_string_lossy().into_owned());
    cfg.env.insert(
        "XDG_CONFIG_HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    cfg.env.insert("NO_COLOR".into(), "1".into());
    let r = env.runner(cfg, true);
    let j = env
        .create(job(vec![t(
            "deploy",
            &["\"$MCI\" oidc token --audience sts.amazonaws.com --lifetime 10m -o raw"],
            &[],
        )]))
        .await;
    let done = env.terminal(j.id).await;
    let out = env.log_text(j.id, "deploy", LogStream::Stdout).await;
    let err = env.log_text(j.id, "deploy", LogStream::Stderr).await;
    assert!(
        matches!(done.spec.state, JobState::Succeeded { .. }),
        "{done:#?}\n{out}\n{err}"
    );
    let jwks = env.admin.jwks().await.unwrap();
    let claims =
        metor_ci_auth::verify_id_token(&jwks, out.trim(), std::time::SystemTime::now()).unwrap();
    assert_eq!(claims.job_id, j.id);
    assert_eq!(claims.aud, "sts.amazonaws.com");
    assert_eq!(claims.exp - claims.iat, 600);
    assert_eq!(claims.runner_name, "oidc-1");
    assert_eq!(claims.sub, "project:default:spec:none:trigger:manual");
    let list = env.admin.jobs().id_tokens(j.id).await.unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(
        list.items[0].task.as_ref().map(|t| t.as_str()),
        Some("deploy")
    );
    r.drain().await.unwrap();
}
