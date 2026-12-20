//! End-to-end tests: the real `metor-ci` binary against an in-process server (plan 04 §9).
//! Execution is simulated by driving job state through the client as a fake runner.

use std::collections::BTreeMap;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin;
use chrono::DateTime;
use metor_ci_auth::Role;
use metor_ci_client::{Client, Mutate};
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::api::{CreateJob, CreateTask, JobFilter, LogChunkIn, PageParams};
use metor_ci_types::{
    JobId, JobState, JobStateKind, LogStream, Object, Runner, TaskFailure, TaskKey, TaskState,
};
use serde_json::Value;
use sqlx::PgPool;
use tempfile::TempDir;

struct Env {
    server: TestServer,
    home: TempDir,
}

impl Env {
    async fn new(pool: PgPool) -> Self {
        Self {
            server: spawn_test_server(pool).await,
            home: TempDir::new().unwrap(),
        }
    }

    fn cmd(&self, token: Option<&str>, args: &[&str]) -> Command {
        let mut c = Command::new(cargo_bin!("metor-ci"));
        c.args(args)
            .env("METOR_CI_API_URL", &self.server.url)
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path())
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "off")
            .env_remove("METOR_CI_CONFIG")
            .env_remove("METOR_CI_OUTPUT")
            .env_remove("METOR_CI_JOB_ID")
            .env_remove("METOR_CI_PROJECT")
            .env_remove("METOR_CI_TOKEN")
            .env_remove("METOR_CI_CONTEXT")
            .env_remove("METOR_CI_CA_CERT")
            .stdin(Stdio::null());
        if let Some(t) = token {
            c.env("METOR_CI_TOKEN", t);
        }
        c
    }

    /// Runs the binary off the async runtime so the in-process server keeps serving.
    async fn run_with(&self, mut c: Command) -> Out {
        let out = tokio::task::spawn_blocking(move || c.output().unwrap())
            .await
            .unwrap();
        Out(out)
    }

    async fn admin(&self, args: &[&str]) -> Out {
        self.run_with(self.cmd(Some(&self.server.admin_token), args))
            .await
    }

    fn client(&self) -> Client {
        Client::new(&self.server.url, &self.server.admin_token).unwrap()
    }
}

struct Out(Output);

impl Out {
    fn code(&self) -> i32 {
        self.0.status.code().unwrap_or(-1)
    }
    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }
    #[track_caller]
    fn ok(&self) -> String {
        assert_eq!(self.code(), 0, "stderr: {}", self.stderr());
        self.stdout()
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.ok()).unwrap()
    }
    #[track_caller]
    fn fails(&self, code: i32, mci: &str) {
        assert_eq!(
            self.code(),
            code,
            "stdout: {} stderr: {}",
            self.stdout(),
            self.stderr()
        );
        assert!(self.stderr().contains(mci), "stderr: {}", self.stderr());
    }
}

fn spec(tasks: &[&str]) -> CreateJob {
    CreateJob {
        gate: None,
        metadata: Default::default(),
        name: Some("e2e".into()),
        tasks: tasks
            .iter()
            .map(|k| CreateTask {
                metadata: Default::default(),
                id: TaskKey::new(*k).unwrap(),
                name: None,
                env_vars: BTreeMap::new(),
                cmds: vec!["true".into()],
                depends_on: vec![],
                timeout_secs: None,
                allow_failure: false,
                artifacts: Vec::new(),
                junit: Vec::new(),
                state: None,
            })
            .collect(),
        depends_on: vec![],
        parent: None,
        runner_selector: Default::default(),
        allow_failure: false,
        queue: None,
        state: None,
    }
}

/// A runner simulated through the client with a runner token.
struct FakeRunner {
    c: Client,
    me: Object<Runner>,
}

impl FakeRunner {
    async fn new(env: &Env) -> Self {
        let token = env.server.mint(Role::Runner, Some("fake-1"));
        let c = Client::new(&env.server.url, token).unwrap();
        let me = c
            .runners()
            .register("fake-1", serde_json::from_str(r#"{"os":"linux"}"#).unwrap())
            .await
            .unwrap();
        Self { c, me }
    }

    /// Waits for a pending job to appear and returns its id.
    async fn next_pending(&self) -> JobId {
        let filter = JobFilter {
            state: Some(vec![JobStateKind::Pending]),
            ..Default::default()
        };
        for _ in 0..200 {
            let page = self
                .c
                .project("default")
                .jobs()
                .list(&filter, &PageParams::default())
                .await
                .unwrap();
            if let Some(j) = page.items.first() {
                return j.id;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no pending job appeared");
    }

    async fn put(&self, id: JobId, f: impl Fn(&mut Object<metor_ci_types::Job>)) {
        self.c
            .project("default")
            .jobs()
            .retry_on_conflict(id, |j| {
                f(j);
                Ok(Mutate::Write)
            })
            .await
            .unwrap();
    }

    /// Claims and runs every task, appending `log` lines, then finishes each task with
    /// `exit` (0 = success).
    async fn run(&self, id: JobId, log: &str, exit: i32) {
        let rid = self.me.id;
        let t0 = DateTime::default();
        self.put(id, |j| {
            j.spec.state = JobState::Running {
                runner_id: rid,
                started_at: t0,
            }
        })
        .await;
        self.put(id, |j| {
            for t in &mut j.spec.tasks {
                t.state = TaskState::Running { started_at: t0 };
            }
        })
        .await;
        let job = self.c.project("default").jobs().get(id).await.unwrap();
        for t in &job.spec.tasks {
            let chunks = [
                LogChunkIn {
                    seq: 1,
                    stream: LogStream::Stdout,
                    data: format!("{log} from {}\npart", t.id),
                },
                LogChunkIn {
                    seq: 2,
                    stream: LogStream::Stdout,
                    data: "ial\n".into(),
                },
            ];
            self.c.logs(id, t.id.clone()).append(&chunks).await.unwrap();
        }
        self.put(id, |j| {
            for t in &mut j.spec.tasks {
                t.state = if exit == 0 {
                    TaskState::Succeeded {
                        started_at: None,
                        finished_at: t0,
                    }
                } else {
                    TaskState::Failed {
                        started_at: None,
                        reason: TaskFailure::ExitCode { code: exit },
                        finished_at: t0,
                    }
                };
            }
        })
        .await;
    }
}

#[sqlx::test(migrations = false)]
async fn db_version_and_info(pool: PgPool) {
    let env = Env::new(pool).await;
    let raw = env.admin(&["version"]).await.ok();
    assert!(
        raw.starts_with(concat!(env!("CARGO_PKG_VERSION"), "\t")),
        "{raw}"
    );
    assert!(raw.contains("\t1\t"), "{raw}");
    let json = env.admin(&["-o", "json", "version"]).await.json();
    assert_eq!(json["server"]["api_version"], 1);
    assert_eq!(json["server"]["caller"]["role"], "admin");
    // Unreachable server: client version, a warning, exit 0.
    let mut c = env.cmd(None, &["version"]);
    c.env("METOR_CI_API_URL", "http://127.0.0.1:1");
    let out = env.run_with(c).await;
    assert!(out.ok().contains("\t-\t-\t-"));
    assert!(out.stderr().contains("unreachable"));
}

#[sqlx::test(migrations = false)]
async fn db_job_crud_cycle(pool: PgPool) {
    let env = Env::new(pool).await;
    let id = env
        .admin(&["job", "run", "-n", "hello", "--", "echo", "hi there"])
        .await
        .ok();
    let id = id.trim();
    assert!(
        id.parse::<i64>().is_ok(),
        "raw create prints only the id: {id:?}"
    );

    let job = env.admin(&["-o", "json", "job", "get", id]).await.json();
    assert_eq!(job["name"], "hello");
    assert_eq!(job["tasks"][0]["id"], "main");
    assert_eq!(job["tasks"][0]["cmds"][0], "echo 'hi there'");

    let list = env.admin(&["job", "list"]).await.ok();
    assert!(
        list.contains(&format!("{id}\tpending\thello\t-\t")),
        "{list}"
    );
    assert!(!list.contains('\u{1b}'), "piped output has no ANSI");
    let arr = env
        .admin(&["-o", "json", "job", "list", "--state", "active"])
        .await
        .json();
    assert_eq!(arr.as_array().unwrap().len(), 1);
    let none = env.admin(&["job", "list", "--state", "done"]).await.ok();
    assert_eq!(none, "");
    let roots = env
        .admin(&["-o", "json", "job", "list", "--root"])
        .await
        .json();
    assert_eq!(roots.as_array().unwrap().len(), 1);
    for args in [
        &["job", "list", "--root=false"][..],
        &["job", "list", "--depends-on", id],
        &["job", "list", "--ran-by", "1"],
    ] {
        assert_eq!(env.admin(args).await.ok(), "", "{args:?}");
    }

    env.admin(&["job", "delete", id, "-y"])
        .await
        .fails(4, "MCI-3007");
    assert_eq!(
        env.admin(&["job", "cancel", id]).await.ok(),
        format!("{id}\tcancelled\n")
    );
    // Already terminal: reported, exit 0.
    assert_eq!(
        env.admin(&["job", "cancel", id]).await.ok(),
        format!("{id}\tcancelled\n")
    );
    assert_eq!(env.admin(&["job", "wait", id]).await.code(), 21);
    assert_eq!(
        env.admin(&["job", "delete", id, "-y"]).await.ok(),
        format!("{id}\n")
    );
    env.admin(&["job", "get", id]).await.fails(3, "MCI-3004");
}

#[sqlx::test(migrations = false)]
async fn db_job_create_from_files_and_parent(pool: PgPool) {
    let env = Env::new(pool).await;
    let dir = env.home.path();
    let toml = dir.join("j.toml");
    std::fs::write(
        &toml,
        "name = \"ci\"\n[[tasks]]\nid = \"build\"\ncmds = [\"make\"]\n[[tasks]]\nid = \"test\"\ndepends_on = [\"build\"]\ncmds = [\"make test\"]\n",
    )
    .unwrap();
    let parent = env
        .admin(&["job", "create", "-f", toml.to_str().unwrap()])
        .await
        .ok();
    let parent = parent.trim();

    // Stdin JSON, with the parent taken from $METOR_CI_JOB_ID (D8).
    let mut c = env.cmd(
        Some(&env.server.admin_token),
        &["-o", "json", "job", "create", "-f", "-"],
    );
    c.env("METOR_CI_JOB_ID", parent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"tasks":[{"id":"a","cmds":["x"]}]}"#)
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    let child = Out(out).json();
    assert_eq!(child["parent"].as_i64(), parent.parse().ok());
    assert_eq!(child["name"], "job");

    // --no-parent opts out.
    let mut c = env.cmd(
        Some(&env.server.admin_token),
        &[
            "-o",
            "json",
            "job",
            "create",
            "-f",
            toml.to_str().unwrap(),
            "--no-parent",
        ],
    );
    c.env("METOR_CI_JOB_ID", parent);
    assert_eq!(env.run_with(c).await.json()["parent"], Value::Null);

    // An unknown field is a local parse error.
    std::fs::write(&toml, "bogus = 1\n[[tasks]]\nid='a'\ncmds=['x']\n").unwrap();
    let out = env
        .admin(&["job", "create", "-f", toml.to_str().unwrap()])
        .await;
    out.fails(2, "MCI-5102");
    assert!(out.stderr().contains("bogus"));
}

#[sqlx::test(migrations = false)]
async fn db_errors_render_with_registry_codes(pool: PgPool) {
    let env = Env::new(pool).await;
    // Local validation: same registry code the server would use.
    let local = env
        .admin(&["job", "run", "--task", "a=x", "--task", "a=y"])
        .await;
    local.fails(2, "MCI-1002");
    // Remote validation (needs the database): unknown dependency.
    let remote = env
        .admin(&["job", "run", "--depends-on", "999999", "--", "true"])
        .await;
    remote.fails(7, "MCI-1017");
    let json = env
        .admin(&[
            "-o",
            "json",
            "job",
            "run",
            "--depends-on",
            "999999",
            "--",
            "true",
        ])
        .await;
    assert_eq!(json.code(), 7);
    assert_eq!(json.stdout(), "");
    let wire: Value = serde_json::from_str(json.stderr().trim()).unwrap();
    assert_eq!(wire["code"], "MCI-1017");
    assert_eq!(wire["name"], "unknown_job_dependency");
    // Unauthenticated and forbidden.
    env.run_with(env.cmd(None, &["job", "list"]))
        .await
        .fails(5, "MCI-2001");
    let user = env.server.mint(Role::User, None);
    env.run_with(env.cmd(Some(&user), &["runner", "delete", "nope", "-y"]))
        .await
        .fails(3, "MCI-3004");
    FakeRunner::new(&env).await;
    let out = env
        .run_with(env.cmd(Some(&user), &["runner", "delete", "fake-1", "-y"]))
        .await;
    assert_eq!(out.code(), 5, "{}", out.stderr());
    // Unreachable server.
    let mut c = env.cmd(None, &["job", "list"]);
    c.env("METOR_CI_API_URL", "http://127.0.0.1:1");
    env.run_with(c).await.fails(6, "MCI-5001");
}

#[sqlx::test(migrations = false)]
async fn db_runner_commands(pool: PgPool) {
    let env = Env::new(pool).await;
    let r = FakeRunner::new(&env).await;
    let list = env.admin(&["runner", "list"]).await.ok();
    assert!(
        list.starts_with(&format!("{}\tfake-1\tonline\t", r.me.id)),
        "{list}"
    );
    assert!(list.contains(r#"{"os":"linux"}"#));
    assert_eq!(env.admin(&["runner", "list", "--offline"]).await.ok(), "");
    let one = env
        .admin(&["-o", "json", "runner", "get", "fake-1"])
        .await
        .json();
    assert_eq!(one["metadata"]["os"], "linux");
    assert_eq!(one["derived"]["online"], true);
    let by_id = env
        .admin(&["runner", "get", &r.me.id.to_string()])
        .await
        .ok();
    assert!(by_id.contains("fake-1"));
    // Runner filter on job list resolves names.
    assert_eq!(
        env.admin(&["job", "list", "--runner", "fake-1"]).await.ok(),
        ""
    );
    env.admin(&["runner", "delete", "fake-1", "-y"]).await.ok();
    env.admin(&["runner", "get", "fake-1"])
        .await
        .fails(3, "MCI-3004");
}

#[sqlx::test(migrations = false)]
async fn db_job_wait_exit_codes(pool: PgPool) {
    let env = Env::new(pool).await;
    let runner = FakeRunner::new(&env).await;
    let c = env.client();
    let ok = c
        .project("default")
        .jobs()
        .create(&spec(&["a", "b"]))
        .await
        .unwrap()
        .id;
    let bad = c
        .project("default")
        .jobs()
        .create(&spec(&["a"]))
        .await
        .unwrap()
        .id;
    let (ok_s, bad_s) = (ok.to_string(), bad.to_string());

    let wait_ok = env.run_with(env.cmd(Some(&env.server.admin_token), &["job", "wait", &ok_s]));
    let drive = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        runner.run(ok, "hello", 0).await;
    };
    let (out, ()) = tokio::join!(wait_ok, drive);
    assert_eq!(out.ok(), format!("{ok}\tsucceeded\n"));

    let wait_bad = env.run_with(env.cmd(
        Some(&env.server.admin_token),
        &["job", "wait", &ok_s, &bad_s],
    ));
    let drive = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        runner.run(bad, "oops", 3).await;
    };
    let (out, ()) = tokio::join!(wait_bad, drive);
    assert_eq!(out.code(), 20, "worst result wins: {}", out.stderr());

    let pending = c
        .project("default")
        .jobs()
        .create(&spec(&["a"]))
        .await
        .unwrap()
        .id
        .to_string();
    env.admin(&["job", "wait", &pending, "--timeout", "500ms"])
        .await
        .fails(24, "MCI-5107");

    // Logs of a finished job, in task order, with prefixes for several tasks.
    let logs = env.admin(&["job", "logs", &ok_s]).await.ok();
    assert_eq!(
        logs,
        "a\thello from a\na\tpartial\nb\thello from b\nb\tpartial\n"
    );
    let one = env.admin(&["job", "logs", &ok_s, "b"]).await.ok();
    assert_eq!(one, "hello from b\npartial\n");
    let json = env
        .admin(&["-o", "json", "job", "logs", &ok_s, "a"])
        .await
        .ok();
    let first: Value = serde_json::from_str(json.lines().next().unwrap()).unwrap();
    assert_eq!(first["task_key"], "a");
    assert_eq!(first["seq"], 1);
    // -f on a finished job replays and exits at Eof.
    let followed = env.admin(&["job", "logs", &ok_s, "a", "-f"]).await.ok();
    assert_eq!(followed, "hello from a\npartial\n");
}

#[sqlx::test(migrations = false)]
async fn db_job_run_wait_and_follow(pool: PgPool) {
    let env = Env::new(pool).await;
    let runner = FakeRunner::new(&env).await;

    let run = env.admin(&["job", "run", "--wait", "--", "true"]);
    let drive = async {
        let id = runner.next_pending().await;
        runner.run(id, "x", 0).await;
    };
    let (out, ()) = tokio::join!(run, drive);
    assert_eq!(out.code(), 0, "{}", out.stderr());

    let run = env.admin(&["job", "run", "-F", "--task", "a=x", "--task", "b=y"]);
    let drive = async {
        let id = runner.next_pending().await;
        runner.run(id, "boom", 1).await;
        id
    };
    let (out, id) = tokio::join!(run, drive);
    assert_eq!(out.code(), 20, "{}", out.stderr());
    let stdout = out.stdout();
    let mut lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.remove(0), id.to_string(), "the id comes first");
    lines.sort();
    assert_eq!(
        lines,
        [
            "a\tboom from a",
            "a\tpartial",
            "b\tboom from b",
            "b\tpartial"
        ]
    );

    // Pretty mode puts transitions on stderr, never on stdout.
    let run = env.admin(&["-o", "pretty", "job", "run", "-w", "--", "true"]);
    let drive = async {
        let id = runner.next_pending().await;
        runner.run(id, "x", 0).await;
    };
    let (out, ()) = tokio::join!(run, drive);
    assert!(out.ok().contains("created job"));
    assert!(out.stderr().contains("succeeded"), "{}", out.stderr());
    assert!(!out.stdout().contains('\u{1b}'), "NO_COLOR is honored");
}

#[sqlx::test(migrations = false)]
async fn db_queue_commands(pool: PgPool) {
    let env = Env::new(pool).await;
    let runner = FakeRunner::new(&env).await;

    let q = env
        .admin(&["-o", "json", "queue", "create", "bench"])
        .await
        .json();
    assert_eq!(q["concurrency"], 1);

    // The first job takes the slot: raw output is its id.
    let first: JobId = env
        .admin(&["job", "run", "--queue", "bench", "--", "true"])
        .await
        .ok()
        .trim()
        .parse()
        .unwrap();

    // The second waits in the queue, then runs once the first finishes.
    let run = env.admin(&["job", "run", "--queue", "bench", "--wait", "--", "true"]);
    let drive = async {
        // Let the CLI enqueue before the slot frees.
        for _ in 0..200 {
            let q = env
                .client()
                .project("default")
                .queues()
                .get("bench")
                .await
                .unwrap();
            if !q.spec.entries.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        runner.run(first, "x", 0).await;
        let popped = runner.next_pending().await;
        runner.run(popped, "y", 0).await;
        popped
    };
    let (out, popped) = tokio::join!(run, drive);
    assert_eq!(out.code(), 0, "{}", out.stderr());
    assert!(out.stdout().starts_with("entry:"), "{}", out.stdout());
    let job = env
        .client()
        .project("default")
        .jobs()
        .get(popped)
        .await
        .unwrap();
    assert!(job.spec.queue_entry.is_some());

    // Enqueue behind a running holder, then remove the entry.
    let holder: JobId = env
        .admin(&["job", "run", "--queue", "bench", "--", "true"])
        .await
        .ok()
        .trim()
        .parse()
        .unwrap();
    let entry = env
        .admin(&["job", "run", "--queue", "bench", "--", "true"])
        .await
        .ok();
    let entry = entry
        .trim()
        .strip_prefix("entry:")
        .expect("enqueued")
        .to_string();
    let q = env
        .admin(&["-o", "json", "queue", "get", "bench"])
        .await
        .json();
    assert_eq!(q["derived"]["waiting"], 1);
    assert_eq!(q["active"], serde_json::json!([holder.0]));
    let q = env
        .admin(&["-o", "json", "queue", "remove", "bench", &entry])
        .await
        .json();
    assert_eq!(q["entries"], serde_json::json!([]));
    let busy = env.admin(&["queue", "delete", "bench", "--yes"]).await;
    busy.fails(4, "MCI-3016");

    let pretty = env.admin(&["-o", "pretty", "queue", "list"]).await.ok();
    assert!(
        pretty.contains("bench") && pretty.contains("1/1"),
        "{pretty}"
    );
    let listed = env
        .admin(&["-o", "raw", "job", "list", "--queue", "bench", "--all"])
        .await
        .ok();
    assert_eq!(listed.lines().count(), 3, "{listed}");

    runner.run(holder, "z", 0).await;
    env.admin(&["queue", "delete", "bench", "--yes"]).await.ok();
}

#[sqlx::test(migrations = false)]
async fn db_project_commands_and_the_project_chain(pool: PgPool) {
    let env = Env::new(pool).await;
    let created = env
        .admin(&[
            "project",
            "create",
            "fsw",
            "--description",
            "Flight software",
        ])
        .await;
    assert_eq!(created.code(), 0, "{}", created.stderr());
    let names = |out: Out| -> Vec<String> {
        out.json()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        names(env.admin(&["-o", "json", "project", "list"]).await),
        ["fsw", "default"]
    );

    // `--project` picks the project; without it, `default`.
    let q = env.admin(&["-p", "fsw", "queue", "create", "bench"]).await;
    assert_eq!(q.code(), 0, "{}", q.stderr());
    assert!(names(env.admin(&["-o", "json", "queue", "list"]).await).is_empty());
    assert_eq!(
        names(
            env.admin(&["-o", "json", "-p", "fsw", "queue", "list"])
                .await
        ),
        ["bench"]
    );

    // `$METOR_CI_PROJECT`, which every task has, does the same.
    let mut c = env.cmd(Some(&env.server.admin_token), &["queue", "get", "bench"]);
    c.env("METOR_CI_PROJECT", "fsw");
    assert_eq!(env.run_with(c).await.code(), 0);

    // The ID token subject template: set, checked, and reset (plan 23).
    let u = env
        .admin(&[
            "-o",
            "json",
            "project",
            "update",
            "fsw",
            "--id-token-sub",
            "project_id,run_args.branch",
        ])
        .await;
    assert_eq!(u.code(), 0, "{}", u.stderr());
    assert_eq!(
        u.json()["id_token_sub"],
        serde_json::json!(["project_id", "run_args.branch"])
    );
    let bad = env
        .admin(&["project", "update", "fsw", "--id-token-sub", "aud"])
        .await;
    assert!(bad.stderr().contains("MCI-1041"), "{}", bad.stderr());
    let u = env
        .admin(&["-o", "json", "project", "update", "fsw", "--default-sub"])
        .await;
    assert!(u.json().get("id_token_sub").is_none(), "{}", u.json());

    // A project holding objects can't be deleted.
    let d = env.admin(&["project", "delete", "fsw", "-y"]).await;
    assert_ne!(d.code(), 0);
    assert!(d.stderr().contains("MCI-3026"), "{}", d.stderr());
}

#[sqlx::test(migrations = false)]
async fn db_webhook_commands(pool: PgPool) {
    let env = Env::new(pool).await;
    let dir = env.home.path();
    let spec = metor_ci_types::api::CreateJobSpec {
        name: "build".into(),
        description: None,
        program: "def main(ref = string(None), sha = string(None)):\n    \
                  return job('build ' + ref, [task('build', ['git checkout ' + shell_quote(sha), \
                  'echo ' + shell_quote(ref)])])"
            .into(),
    };
    env.client()
        .project("default")
        .job_specs()
        .create(&spec)
        .await
        .unwrap();
    let hook = dir.join("gh.toml");
    std::fs::write(
        &hook,
        r#"
name = "gh"
spec = "build"
args = "{'ref': body.ref, 'sha': body.after}"
when = "headers['x-github-event'] == 'push'"
verify = { kind = "github" }
"#,
    )
    .unwrap();
    let hook = hook.to_str().unwrap();
    let created = env.admin(&["webhook", "create", "-f", hook]).await;
    assert_eq!(created.code(), 0, "{}", created.stderr());

    // A generated secret prints once, raw, on stdout.
    let secret = env
        .admin(&["webhook", "secret", "set", "gh", "--generate"])
        .await
        .ok();
    let secret = secret.trim().to_string();
    assert_eq!(secret.len(), 64);

    let payload = dir.join("push.json");
    std::fs::write(&payload, r#"{"ref": "main", "after": "abc"}"#).unwrap();
    let payload = payload.to_str().unwrap();
    let preview = env
        .admin(&[
            "-o",
            "json",
            "webhook",
            "test",
            "gh",
            "-f",
            payload,
            "--header",
            "X-GitHub-Event=push",
        ])
        .await
        .json();
    assert_eq!(preview["spec"], "build");
    let job = &preview["output"]["jobs"][0]["job"];
    assert_eq!(job["name"], "build main");
    assert_eq!(job["tasks"][0]["cmds"][0], "git checkout 'abc'");
    let skipped = env
        .admin(&[
            "-o",
            "raw",
            "webhook",
            "test",
            "gh",
            "-f",
            payload,
            "--header",
            "X-GitHub-Event=ping",
        ])
        .await
        .ok();
    assert_eq!(skipped.trim(), "skipped");

    let sent = env
        .admin(&[
            "-o",
            "json",
            "webhook",
            "test",
            "gh",
            "-f",
            payload,
            "--header",
            "X-GitHub-Event=push",
            "--send",
            "--secret",
            &secret,
        ])
        .await
        .json();
    let job_id = sent["job_id"].as_i64().expect("a job");
    let unsigned = env
        .admin(&[
            "webhook",
            "test",
            "gh",
            "-f",
            payload,
            "--header",
            "X-GitHub-Event=push",
            "--send",
        ])
        .await;
    unsigned.fails(5, "MCI-2009");

    let deliveries = env
        .admin(&["-o", "raw", "webhook", "deliveries", "gh"])
        .await
        .ok();
    let kinds: Vec<&str> = deliveries
        .lines()
        .map(|l| l.split('\t').nth(2).unwrap())
        .collect();
    assert_eq!(kinds, ["rejected", "created"], "{deliveries}");
    let id = deliveries
        .lines()
        .nth(1)
        .unwrap()
        .split('\t')
        .next()
        .unwrap();
    let body = env
        .admin(&["webhook", "delivery", "gh", id, "--body"])
        .await
        .ok();
    assert_eq!(body.trim(), r#"{"ref": "main", "after": "abc"}"#);

    let jobs = env
        .admin(&["-o", "raw", "job", "list", "--webhook", "gh"])
        .await
        .ok();
    assert!(jobs.starts_with(&job_id.to_string()), "{jobs}");

    let pretty = env
        .admin(&["-o", "pretty", "webhook", "get", "gh"])
        .await
        .ok();
    assert!(pretty.contains("/hooks/default/gh"), "{pretty}");
    env.admin(&["webhook", "delete", "gh", "--yes"]).await.ok();
}

#[tokio::test]
async fn auth_keygen_mint_inspect_roundtrip() {
    let home = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(cargo_bin!("metor-ci"))
            .args(args)
            .env("XDG_CONFIG_HOME", home.path())
            .env("XDG_STATE_HOME", home.path())
            .env_remove("METOR_CI_TOKEN")
            .env_remove("METOR_CI_OUTPUT")
            .env_remove("METOR_CI_API_URL")
            .env_remove("METOR_CI_CONFIG")
            .env_remove("METOR_CI_CONTEXT")
            .env_remove("METOR_CI_CA_CERT")
            .env_remove("METOR_CI_PROJECT")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Out(out)
    };
    let pubkey = run(&["auth", "keygen"]).ok();
    assert!(pubkey.starts_with("ed25519/"), "{pubkey}");
    let key = home.path().join("metor-ci/root.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    run(&["auth", "keygen"]).fails(2, "MCI-2008");
    run(&["auth", "mint", "--role", "admin", "--runner-name", "x"]).fails(2, "MCI-2007");
    run(&["auth", "mint", "--role", "runner", "--runner-name", "123"]).fails(2, "MCI-2007");
    run(&["auth", "mint", "--role", "runner"]).fails(2, "--runner-name");

    let token = run(&[
        "auth",
        "mint",
        "--role",
        "runner",
        "--runner-name",
        "gpu",
        "--ttl",
        "1h",
    ])
    .ok();
    let token = token.trim();
    let pubp = home.path().join("metor-ci/root.pub");
    let info = run(&[
        "-o",
        "json",
        "auth",
        "inspect",
        token,
        "--public-key",
        pubp.to_str().unwrap(),
    ])
    .json();
    assert_eq!(info["role"], "runner");
    assert_eq!(info["runner_name"], "gpu");
    assert_eq!(info["verified"], true);
    assert!(info["expires_at"].is_string());
    run(&["auth", "inspect", "garbage"]).fails(2, "MCI-2005");

    // save-token puts the token in a context named after the server (D197), and inspect reads
    // it from there.
    let mut c = Command::new(cargo_bin!("metor-ci"));
    c.args(["auth", "save-token", token])
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_STATE_HOME", home.path())
        .env_remove("METOR_CI_TOKEN")
        .env_remove("METOR_CI_API_URL")
        .env_remove("METOR_CI_CONFIG")
        .env_remove("METOR_CI_CONTEXT")
        .env_remove("METOR_CI_CA_CERT");
    let out = Out(c.output().unwrap());
    out.ok();
    let saved = home.path().join("metor-ci/config.toml");
    let text = std::fs::read_to_string(&saved).unwrap();
    assert!(text.contains("[cli.contexts.\"127.0.0.1:8420\"]"), "{text}");
    assert!(text.contains(token), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let raw = run(&["auth", "inspect"]).ok();
    assert!(raw.starts_with("runner\tgpu\t-\t"), "{raw}");

    // The delegated session key (D104): keygen --session, then a root-signed certificate.
    let session_pub = run(&["auth", "keygen", "--session"]).ok();
    assert!(session_pub.starts_with("ed25519/"), "{session_pub}");
    let spub = home.path().join("metor-ci/session.pub");
    let cert = run(&[
        "auth",
        "delegate",
        "--session-pub",
        spub.to_str().unwrap(),
        "--max-role",
        "user",
        "--ttl",
        "30d",
    ])
    .ok();
    let info = run(&[
        "-o",
        "json",
        "auth",
        "inspect",
        cert.trim(),
        "--public-key",
        pubp.to_str().unwrap(),
    ])
    .json();
    assert_eq!(info["delegation"][0], session_pub.trim());
    assert_eq!(info["delegation"][1], "user");
    assert_eq!(info["verified"], true);
    assert!(info["role"].is_null());

    // An ID token key exported as static files for a private server's public issuer (D248).
    let kid = run(&["auth", "keygen", "--oidc"]).ok();
    let oidc_key = home.path().join("metor-ci/oidc.key");
    let out = home.path().join("issuer");
    run(&[
        "oidc",
        "export",
        "--out",
        out.to_str().unwrap(),
        "--key",
        oidc_key.to_str().unwrap(),
    ])
    .fails(2, "");
    let files = run(&[
        "oidc",
        "export",
        "--out",
        out.to_str().unwrap(),
        "--issuer",
        "https://oidc.example.com/metor-ci/",
        "--key",
        oidc_key.to_str().unwrap(),
    ])
    .ok();
    assert_eq!(files.lines().count(), 2, "{files}");
    let read = |path: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(out.join(path)).unwrap()).unwrap()
    };
    let doc = read(".well-known/openid-configuration");
    assert_eq!(doc["issuer"], "https://oidc.example.com/metor-ci");
    assert_eq!(
        doc["jwks_uri"],
        "https://oidc.example.com/metor-ci/.well-known/jwks"
    );
    assert_eq!(read(".well-known/jwks")["keys"][0]["kid"], kid.trim());
}

#[tokio::test]
async fn config_lookup_and_precedence() {
    let home = TempDir::new().unwrap();
    let cfg = home.path().join("c.toml");
    std::fs::write(
        &cfg,
        "[server]\nwhatever = 1\n[cli]\napi_url = \"http://file:1\"\noutput = \"json\"\n",
    )
    .unwrap();
    let run = |args: &[&str], env: &[(&str, &str)]| {
        let mut c = Command::new(cargo_bin!("metor-ci"));
        c.args(args)
            .env("XDG_CONFIG_HOME", home.path())
            .env("XDG_STATE_HOME", home.path())
            .env_remove("METOR_CI_API_URL")
            .env_remove("METOR_CI_TOKEN")
            .env_remove("METOR_CI_OUTPUT")
            .env_remove("METOR_CI_CONFIG")
            .env_remove("METOR_CI_CONTEXT")
            .env_remove("METOR_CI_CA_CERT")
            .env_remove("METOR_CI_PROJECT");
        for (k, v) in env {
            c.env(k, v);
        }
        Out(c.output().unwrap())
    };
    let path = cfg.to_str().unwrap();
    // The old [cli] keys move into the `default` context (D198), keeping the other blocks.
    let out = run(&["--config", path, "config", "show"], &[]);
    let show = out.ok();
    assert!(
        out.stderr().contains("context `default`"),
        "{}",
        out.stderr()
    );
    assert!(show.contains("context\tdefault\tconfig file"), "{show}");
    assert!(show.contains("api_url\thttp://file:1/\tcontext"), "{show}");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        text.contains("[server]") && text.contains("[cli.contexts.default]"),
        "{text}"
    );
    assert!(show.contains("output\tjson"), "{show}");
    let show = run(
        &["config", "show"],
        &[
            ("METOR_CI_CONFIG", path),
            ("METOR_CI_API_URL", "http://env:2"),
        ],
    )
    .ok();
    assert!(show.contains("api_url\thttp://env:2/\tenv"), "{show}");
    let show = run(
        &["config", "show", "--api-url", "http://flag:3"],
        &[("METOR_CI_CONFIG", path)],
    )
    .ok();
    assert!(show.contains("api_url\thttp://flag:3/\tflag"), "{show}");
    // The flag wins even when the env var holds the same URL.
    let show = run(
        &["config", "show", "--api-url", "http://same:4"],
        &[("METOR_CI_API_URL", "http://same:4")],
    )
    .ok();
    assert!(show.contains("api_url\thttp://same:4/\tflag"), "{show}");
    let show = run(&["config", "show"], &[("METOR_CI_TOKEN", "abcdefghijkl")]).ok();
    assert!(show.contains("token\t…ghijkl\tenv"), "{show}");
    run(&["--config", "/nonexistent.toml", "version"], &[]).fails(2, "MCI-5201");
    std::fs::write(&cfg, "[cli]\nbogus = 1\n").unwrap();
    run(&["--config", path, "version"], &[]).fails(2, "MCI-5202");
    std::fs::write(&cfg, "[cli]\n").unwrap();
    run(&["--config", path, "serve"], &[]).fails(2, "MCI-5203");
    let mut c = Command::new(cargo_bin!("metor-ci"));
    c.args(["--token-file", "/nonexistent", "job", "list"]);
    Out(c.output().unwrap()).fails(5, "MCI-5204");
}

/// Plan 10: providers and bindings from files, `role-binding test`, and `auth login` through a
/// mock provider with the test acting as the browser.
#[sqlx::test]
async fn sign_in_end_to_end(pool: PgPool) {
    use std::io::{BufRead, BufReader};

    use metor_ci_server::testing::MockIdp;

    let env = Env::new(pool).await;
    let idp = MockIdp::start().await;
    let dir = env.home.path();
    let file = |name: &str, body: Value| {
        let p = dir.join(name);
        std::fs::write(&p, body.to_string()).unwrap();
        p.to_str().unwrap().to_string()
    };
    let provider = file(
        "corp.json",
        serde_json::json!({"name": "corp", "kind": "oidc", "issuer": idp.url,
                           "display_name": "Corp", "client_id": "metor", "groups_claim": "groups"}),
    );
    let out = env
        .admin(&["-o", "raw", "identity-provider", "create", "-f", &provider])
        .await
        .ok();
    assert!(out.contains("/auth/corp/callback"), "{out}");
    let mut c = env.cmd(
        Some(&env.server.admin_token),
        &["identity-provider", "secret", "set", "corp", "--stdin"],
    );
    c.stdin(Stdio::piped());
    let mut child = c.stdout(Stdio::null()).spawn().unwrap();
    {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(b"s3cret\n").unwrap();
    }
    assert!(
        tokio::task::spawn_blocking(move || child.wait().unwrap())
            .await
            .unwrap()
            .success()
    );
    let binding = file(
        "staff.json",
        serde_json::json!({"name": "staff", "provider": "corp",
                           "subject": {"kind": "group", "id": "staff"},
                           "grant": {"role": "user"}}),
    );
    env.admin(&["role-binding", "create", "-f", &binding])
        .await
        .ok();

    // `role-binding test` runs the server's resolution locally.
    let ada = file(
        "ada.json",
        serde_json::json!({"subject": "u-1", "name": "Ada", "groups": ["staff"]}),
    );
    let out = env
        .admin(&["-o", "raw", "role-binding", "test", "corp", "-f", &ada])
        .await
        .ok();
    assert_eq!(out.trim(), "user");
    let grace = file(
        "grace.json",
        serde_json::json!({"subject": "u-2", "name": "Grace"}),
    );
    let out = env
        .admin(&["-o", "raw", "role-binding", "test", "corp", "-f", &grace])
        .await;
    assert_eq!((out.code(), out.stdout().trim()), (1, "nothing"));

    // `auth login`: read the URL it prints, play the browser, post the fragment back.
    idp.set_claims(serde_json::json!({"sub": "u-1", "name": "Ada", "groups": ["staff"]}));
    let state = TempDir::new().unwrap();
    let mut c = env.cmd(None, &["auth", "login", "corp", "--no-browser"]);
    c.env("XDG_STATE_HOME", state.path()).stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (url, stderr) = tokio::task::spawn_blocking(move || {
        let mut lines = BufReader::new(stderr).lines();
        let url = lines
            .by_ref()
            .map_while(Result::ok)
            .find_map(|l| l.trim().starts_with("http").then(|| l.trim().to_string()))
            .expect("login prints a URL");
        (url, lines)
    })
    .await
    .unwrap();
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    // Carry the sign-in state cookie between hops, as a browser would.
    let mut at = url;
    let mut cookie = None;
    for _ in 0..3 {
        let mut req = http.get(&at);
        if let Some(c) = &cookie {
            req = req.header("cookie", c);
        }
        let r = req.send().await.unwrap();
        assert!(r.status().is_redirection(), "{at}: {}", r.status());
        if let Some(c) = r.headers().get("set-cookie") {
            let c = c.to_str().unwrap();
            cookie = Some(c.split(';').next().unwrap().to_string());
        }
        at = r.headers()["location"].to_str().unwrap().to_string();
    }
    let (done, fragment) = at.split_once('#').expect("the token comes in the fragment");
    assert!(done.starts_with("http://127.0.0.1:"), "{done}");
    let page = http.get(done).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("fetch(\"/result\""));
    // The page posts with the nonce the CLI embedded in it, as the browser's script would.
    let nonce = page
        .split_once("\"x-metor-nonce\": \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(nonce, _)| nonce)
        .expect("the page embeds a nonce");
    let origin = done.trim_end_matches("/done");
    let r = http
        .post(format!("{origin}/result"))
        .header("x-metor-nonce", nonce)
        .body(fragment.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::NO_CONTENT);
    let status = tokio::task::spawn_blocking(move || {
        drop(stderr);
        child.wait().unwrap()
    })
    .await
    .unwrap();
    assert!(status.success());
    // The session lands in a context for the server, made current (D197).
    let context = |env: &Env| {
        let mut c = env.cmd(None, &["-o", "json", "context", "show"]);
        c.env_remove("METOR_CI_API_URL");
        c
    };
    let shown = env.run_with(context(&env)).await.json();
    assert_eq!(
        shown["api_url"],
        format!("{}/", env.server.url.trim_end_matches('/'))
    );
    assert!(
        shown["token"]
            .as_str()
            .unwrap()
            .starts_with("session (corp)"),
        "{shown}"
    );

    // The CLI now uses the session.
    let mut c = env.cmd(None, &["-o", "json", "session", "list"]);
    c.env("XDG_STATE_HOME", state.path());
    let list = env.run_with(c).await.json();
    assert_eq!(list[0]["name"], "Ada");
    let mut c = env.cmd(None, &["-o", "json", "auth", "inspect"]);
    c.env("XDG_STATE_HOME", state.path());
    let info = env.run_with(c).await.json();
    assert_eq!(info["session"][1], "corp");

    // Logout revokes it and forgets the token.
    let mut c = env.cmd(None, &["auth", "logout"]);
    c.env("XDG_STATE_HOME", state.path());
    env.run_with(c).await.ok();
    assert!(env.run_with(context(&env)).await.json()["token"].is_null());
    let sessions = env
        .admin(&["-o", "json", "session", "list", "--all"])
        .await
        .json();
    assert!(sessions[0]["revoked_at"].is_string());
}

#[sqlx::test(migrations = false)]
async fn db_spec_commands(pool: PgPool) {
    let env = Env::new(pool).await;
    let dir = env.home.path();
    let file = dir.join("release.star");
    let program = |greeting: &str| {
        format!(
            r#"
def main(
        env = choice(["staging", "prod"], default = "staging", description = "Where to deploy"),
        shards = integer(2, min = 1, max = 4),
        ref = string(None),
        ctx = None):
    shards = [job("shard-%d" % i, [task("t", "echo {greeting} %d" % i)]) for i in range(shards)]
    return [job("deploy-" + env, [task("go", "echo " + shell_quote(ref))], children = shards)]
"#
        )
    };
    std::fs::write(&file, program("hello")).unwrap();
    let file = file.to_str().unwrap();

    let applied = env
        .admin(&["-o", "json", "spec", "apply", "-f", file])
        .await
        .json();
    assert_eq!(
        (applied["name"].as_str(), applied["revision"].as_i64()),
        (Some("release"), Some(1))
    );
    let got = env
        .admin(&["-o", "raw", "spec", "get", "release"])
        .await
        .ok();
    assert!(got.contains("env\tchoice\t\"staging\""), "{got}");
    assert!(got.contains("ref\tstring\trequired"), "{got}");

    // Without a terminal, a missing required input is an error, not a prompt.
    env.admin(&["spec", "run", "release"])
        .await
        .fails(7, "MCI-1032");
    let ran = env
        .admin(&[
            "-o", "json", "spec", "run", "release", "-a", "ref=main", "-a", "shards=3",
        ])
        .await
        .json();
    assert_eq!(ran["run"]["number"], 1);
    assert_eq!(ran["run"]["jobs"].as_array().unwrap().len(), 4);
    let runs = env
        .admin(&["-o", "raw", "spec", "runs", "release"])
        .await
        .ok();
    assert!(runs.starts_with("1\t1\t"), "{runs}");

    // A new revision; a rerun with --latest uses it, a plain one replays.
    std::fs::write(dir.join("release.star"), program("hi")).unwrap();
    let applied = env
        .admin(&["-o", "json", "spec", "apply", "-f", file])
        .await
        .json();
    assert_eq!(applied["revision"], 2);
    let again = env
        .admin(&["-o", "json", "spec", "rerun", "release", "1", "--latest"])
        .await
        .json();
    assert_eq!(
        (
            again["run"]["number"].as_i64(),
            again["run"]["revision"].as_i64()
        ),
        (Some(2), Some(2))
    );
    let old = env
        .admin(&["spec", "revisions", "release", "--show", "1"])
        .await
        .ok();
    assert!(old.contains("echo hello"), "{old}");

    // `check` evaluates locally and prints the tree as JSON in raw mode.
    let checked = env
        .admin(&[
            "-o", "raw", "spec", "check", "-f", file, "-a", "ref=x", "-a", "env=prod",
        ])
        .await
        .ok();
    let tree: serde_json::Value = serde_json::from_str(checked.trim()).unwrap();
    assert_eq!(tree["jobs"][0]["job"]["name"], "deploy-prod");
    env.admin(&["spec", "check", "-f", file, "-a", "shards=9", "-a", "ref=x"])
        .await
        .fails(7, "MCI-1032");

    let deleted = env.admin(&["spec", "delete", "release", "--yes"]).await;
    assert_eq!(deleted.code(), 0, "{}", deleted.stderr());
}

#[sqlx::test]
async fn db_gate_commands(pool: PgPool) {
    let env = Env::new(pool).await;
    let dir = env.home.path();
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let hil = write(
        "hil.star",
        r#"
def flash(bench = choice(["a", "b"]), ctx = None):
    return job("flash " + bench, [task("t", "echo " + ctx.values["sha"])])

def hil(plan = stages([block("Flash", flash)], presets = {"Smoke": [stage("Flash", bench = "a")]})):
    return plan.jobs()
"#,
    );
    let create = [
        "-o",
        "raw",
        "gate",
        "create",
        "--name",
        "HIL",
        "-f",
        &hil,
        "--entry",
        "hil",
        "--value",
        "sha=abc",
        "--timeout",
        "2h",
    ];
    let gate = env.admin(&create).await.ok().trim().to_owned();
    let listed = env.admin(&["-o", "raw", "gate", "list"]).await.ok();
    assert!(listed.starts_with(&format!("{gate}\t")), "{listed}");
    let shown = env.admin(&["-o", "pretty", "job", "get", &gate]).await.ok();
    for want in ["awaiting input", "required", "2h", "stages: Flash"] {
        assert!(shown.contains(want), "{want}: {shown}");
    }

    // The error says which argument is wrong.
    let bad = env
        .admin(&["gate", "submit", &gate, "-a", "plan=preset:Nope"])
        .await;
    bad.fails(7, "MCI-1032");
    assert!(
        bad.stderr().contains("plan has no preset \"Nope\""),
        "{}",
        bad.stderr()
    );
    let plan = write(
        "plan.json",
        r#"{"stages": [{"id": "x", "block": "Flash", "args": {"bench": "b"}}]}"#,
    );
    let plan = format!("plan=@{plan}");
    let submit = |extra: &[&str]| {
        let mut args = vec!["-o", "raw", "gate", "submit", &gate, "-a", &plan];
        args.extend(extra);
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let preview = submit(&["--preview"]);
    let preview: Vec<&str> = preview.iter().map(String::as_str).collect();
    let got = env.admin(&preview).await.ok();
    assert_eq!(got.trim(), "0\tflash b\tno online runner fits");
    let args = submit(&[]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let made = env.admin(&args).await.ok();
    let made = env
        .admin(&["-o", "json", "job", "get", made.trim()])
        .await
        .json();
    assert_eq!(made["parent"].as_i64().unwrap().to_string(), gate);
    env.admin(&args).await.fails(4, "MCI-3037");

    // Asked again, it starts from the old submission. Declining is cancelling.
    let rerun = ["-o", "raw", "gate", "rerun", &gate];
    let again = env.admin(&rerun).await.ok().trim().to_owned();
    let prefilled = [
        "-o",
        "raw",
        "gate",
        "submit",
        &again,
        "--prefilled",
        "--preview",
    ];
    let got = env.admin(&prefilled).await.ok();
    assert!(got.contains("flash b"), "{got}");
    assert_eq!(env.admin(&["job", "cancel", &again]).await.code(), 0);
    assert_eq!(env.admin(&["-o", "raw", "gate", "list"]).await.ok(), "");

    // A form's other inputs follow from the ones given (D300).
    let forms = write(
        "forms.star",
        "def ask(v):\n    \
         return {'bench': choice(['a', 'b'], default = 'a'), \
                 ('volts' if v.bench == 'a' else 'slot'): integer(3)}\n\
         def main(v = form(ask)):\n    \
         return job('%s%d' % (v.bench, v.volts if v.bench == 'a' else v.slot), [task('t', 'true')])\n",
    );
    let create = ["-o", "raw", "gate", "create", "--name", "F", "-f", &forms];
    let gate = env.admin(&create).await.ok().trim().to_owned();
    let submit = async |id: &str, extra: &[&str]| {
        let args = [&["-o", "raw", "gate", "submit", id], extra].concat();
        env.admin(&args).await
    };
    submit(&gate, &["-a", "bench=b", "-a", "volts=1"])
        .await
        .fails(7, "MCI-1032");
    submit(&gate, &["-a", "volts=5"]).await.ok();
    let again = env
        .admin(&["-o", "raw", "gate", "rerun", &gate])
        .await
        .ok()
        .trim()
        .to_owned();
    let got = submit(&again, &["--prefilled", "-a", "bench=b", "--preview"])
        .await
        .ok();
    assert!(got.contains("b3"), "the old volts don't apply: {got}");
    assert_eq!(env.admin(&["job", "cancel", &again]).await.code(), 0);
    env.admin(&[
        "spec", "check", "-f", &forms, "-a", "bench=b", "-a", "slot=2",
    ])
    .await
    .ok();

    // Waiting for a run doesn't wait for its optional gate, which nobody has submitted.
    let star = write(
        "offer.star",
        "def ship():\n    return []\n\ndef main():\n    \
         return [gate('now', ship), gate('Ship', ship, optional = True)]\n",
    );
    env.admin(&["spec", "apply", "-f", &star]).await.ok();
    let preview = env
        .admin(&["-o", "raw", "spec", "run", "offer", "--preview"])
        .await
        .ok();
    assert_eq!(preview, "0\tnow\t\n1\tShip\t\n");
    let wait = ["spec", "run", "offer", "--wait"];
    let (waited, ()) = tokio::join!(env.admin(&wait), async {
        let jobs = env.client().project("default").jobs();
        let filter = metor_ci_types::api::JobFilter {
            name: Some("now".into()),
            ..Default::default()
        };
        loop {
            let found = jobs.list(&filter, &Default::default()).await.unwrap().items;
            if let Some(gate) = found.first() {
                jobs.submit_gate(gate.id, Default::default()).await.unwrap();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    assert_eq!(waited.code(), 0, "{}", waited.stderr());
}
