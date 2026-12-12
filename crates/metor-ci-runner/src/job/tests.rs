use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use metor_ci_auth::{MintSpec, Role};
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Actor, JobFailure, JobStateKind, TaskFailure, TaskStateKind};
use tokio::task::JoinHandle;

use super::*;
use crate::executor::StopSignal;
use crate::fake::{Behavior, FakeCp, FakeExecutor, api_err, job_spec, net_err, task};

const ME: RunnerId = RunnerId(1000);

struct H {
    cp: FakeCp,
    exec: FakeExecutor,
    abort: CancellationToken,
}

fn harness() -> H {
    let cp = FakeCp::default();
    cp.set_me(ME);
    H {
        cp,
        exec: FakeExecutor::default(),
        abort: CancellationToken::new(),
    }
}

fn runner_token() -> String {
    let root = metor_ci_auth::KeyPair::new();
    let spec = MintSpec {
        role: Role::Runner,
        runner_name: Some("r".into()),
        ttl: None,
    };
    spec.mint(&root, SystemTime::now()).unwrap()
}

impl H {
    fn claim(&self, spec: Job) -> Object<Job> {
        let mut j = self.cp.insert_job(spec);
        j.spec.state = JobState::Claimed {
            runner_id: ME,
            claimed_at: Default::default(),
        };
        self.cp.write(Actor::Runner(ME), &j).unwrap()
    }

    fn ctx(&self) -> JobCtx<FakeExecutor, FakeCp> {
        let mut cfg = RunnerConfig::new("http://127.0.0.1:1", "r", "/tmp/unused");
        cfg.kill_grace_secs = 1;
        cfg.log_flush_ms = 10;
        JobCtx {
            cp: self.cp.clone(),
            executor: Arc::new(self.exec.clone()),
            me: ME,
            runner_name: "r".into(),
            runner_token: runner_token().into(),
            task_api_url: Url::parse("http://127.0.0.1:1").unwrap(),
            cfg: Arc::new(cfg),
            abort: self.abort.clone(),
        }
    }

    /// Runs the actor with the own-jobs watch piped into its event channel.
    fn start(&self, job: Object<Job>) -> JoinHandle<()> {
        let (tx, rx) = watch::channel(job.clone());
        let mut w = self.cp.watch_jobs(
            JobFilter {
                runner_id: Some(ME),
                ..Default::default()
            },
            Some(job.version),
        );
        let id = job.id;
        tokio::spawn(async move {
            while let Some(Ok(ev)) = w.next().await {
                if let Some(o) = ev.object().filter(|o| o.id == id) {
                    tx.send_replace(o.clone());
                }
            }
        });
        tokio::spawn(run_job(self.ctx(), job, rx))
    }

    async fn run(&self, job: Object<Job>) -> Object<Job> {
        let id = job.id;
        tokio::time::timeout(Duration::from_secs(30), self.start(job))
            .await
            .unwrap()
            .unwrap();
        self.cp.get(id)
    }

    async fn until(&self, f: impl Fn(&H) -> bool) {
        for _ in 0..2000 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("condition not reached");
    }

    fn spawned(&self) -> Vec<String> {
        self.exec
            .lock()
            .spawned
            .iter()
            .map(|(k, _)| k.clone())
            .collect()
    }
}

fn kind(j: &Object<Job>, k: &str) -> TaskStateKind {
    j.spec.task(k).unwrap().state.kind()
}

fn hang(ignore_term: bool) -> Behavior {
    Behavior::Hang { ignore_term }
}

fn exit(code: i32) -> Behavior {
    Behavior::Exit {
        code,
        delay: Duration::ZERO,
        output: String::new(),
    }
}

#[tokio::test]
async fn batches_ready_tasks_into_one_put() {
    let h = harness();
    let j = h.claim(job_spec(vec![
        task("a", &[]),
        task("b", &[]),
        task("c", &["a", "b"]),
    ]));
    let done = h.run(j).await;
    assert_eq!(done.spec.state.kind(), JobStateKind::Succeeded);
    let puts = h.cp.lock().puts.clone();
    let starts: Vec<_> = puts
        .iter()
        .find(|p| {
            p.spec
                .tasks
                .iter()
                .any(|t| t.state.kind() == TaskStateKind::Running)
        })
        .map(|p| {
            p.spec
                .tasks
                .iter()
                .filter(|t| t.state.kind() == TaskStateKind::Running)
                .count()
        })
        .into_iter()
        .collect();
    assert_eq!(starts, vec![2], "a and b start in one PUT");
    assert!(
        done.spec
            .tasks
            .iter()
            .all(|t| t.state.started_at().is_some())
    );
}

#[tokio::test]
async fn does_not_spawn_task_skipped_by_server() {
    let h = harness();
    h.exec.set("a", exit(1));
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    let done = h.run(j).await;
    assert_eq!(h.spawned(), ["a"]);
    assert_eq!(kind(&done, "b"), TaskStateKind::Skipped);
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        }
    ));
}

#[tokio::test]
async fn spawns_only_after_put_success() {
    let h = harness();
    h.cp.lock()
        .update_errors
        .extend([None, Some(net_err()), Some(net_err())]);
    let (cp, seen) = (h.cp.clone(), Arc::new(std::sync::Mutex::new(Vec::new())));
    let s = seen.clone();
    h.exec.lock().on_spawn = Some(Arc::new(move |k: &str| {
        let running = cp.lock().jobs.values().any(|j| {
            j.spec
                .task(k)
                .is_some_and(|t| t.state.kind() == TaskStateKind::Running)
        });
        s.lock().unwrap().push(running);
    }));
    let j = h.claim(job_spec(vec![task("a", &[])]));
    let done = h.run(j).await;
    assert_eq!(done.spec.state.kind(), JobStateKind::Succeeded);
    assert_eq!(*seen.lock().unwrap(), [true]);
    assert_eq!(h.spawned(), ["a"]);
}

#[tokio::test]
async fn spawn_error_marks_runner_error() {
    let h = harness();
    h.exec.lock().spawn_errors.insert("a".into());
    let j = h.claim(job_spec(vec![task("a", &[])]));
    let done = h.run(j).await;
    match &done.spec.task("a").unwrap().state {
        TaskState::Failed {
            reason: TaskFailure::RunnerError { code, .. },
            ..
        } => assert_eq!(code, "MCI-4002"),
        s => panic!("{s:?}"),
    }
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        }
    ));
}

/// A 422 the server has no reason to send: the PUT is rejected and the object re-read unchanged.
fn rejection() -> ClientError {
    api_err(Code::IllegalTransition, "nope", serde_json::Value::Null)
}

#[tokio::test]
async fn rejected_start_is_rescheduled() {
    let h = harness();
    // The `claimed → running` PUT succeeds; the first `Start` is rejected.
    h.cp.lock().update_errors.extend([None, Some(rejection())]);
    let j = h.claim(job_spec(vec![task("a", &[])]));
    let done = h.run(j).await;
    assert_eq!(done.spec.state.kind(), JobStateKind::Succeeded);
    assert_eq!(h.spawned(), ["a"]);
    assert_eq!(
        h.cp.lock().puts.len(),
        4,
        "run, rejected start, start, finish"
    );
}

#[tokio::test]
async fn repeated_rejections_fail_tasks() {
    let h = harness();
    h.cp.lock()
        .update_errors
        .extend(std::iter::once(None).chain((0..MAX_REJECTIONS).map(|_| Some(rejection()))));
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    let id = j.id;
    let done = h.run(j).await;
    match &done.spec.task("a").unwrap().state {
        TaskState::Failed {
            reason: TaskFailure::RunnerError { code, message },
            ..
        } => {
            assert_eq!(code, "MCI-4006");
            assert!(message.contains("nope"), "{message}");
        }
        s => panic!("{s:?}"),
    }
    assert_eq!(kind(&done, "b"), TaskStateKind::Skipped);
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        }
    ));
    assert!(h.spawned().is_empty());
    assert!(h.cp.log_text(id, "a").contains("MCI-4006"));
    let starts = h.cp.lock().puts.len() - 2;
    assert_eq!(starts, MAX_REJECTIONS as usize, "one start per rejection");
}

#[tokio::test]
async fn prepare_failure_fails_root_tasks() {
    let h = harness();
    h.exec.lock().prepare_error = Some("disk full".into());
    let j = h.claim(job_spec(vec![
        task("a", &[]),
        task("b", &[]),
        task("c", &["a"]),
    ]));
    let id = j.id;
    let done = h.run(j).await;
    for k in ["a", "b"] {
        match &done.spec.task(k).unwrap().state {
            TaskState::Failed {
                reason: TaskFailure::RunnerError { code, message },
                started_at,
                ..
            } => {
                assert_eq!(code, "MCI-4001");
                assert!(message.contains("disk full"));
                assert_eq!(*started_at, None);
            }
            s => panic!("{s:?}"),
        }
        assert!(h.cp.log_text(id, k).contains("MCI-4001"));
    }
    assert_eq!(kind(&done, "c"), TaskStateKind::Skipped);
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        }
    ));
    assert!(h.spawned().is_empty());
}

#[tokio::test]
async fn cancel_marks_pending_and_kills_running() {
    let h = harness();
    h.exec.set("a", hang(false));
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    let id = j.id;
    let actor = h.start(j);
    h.until(|h| h.spawned() == ["a"]).await;
    h.cp.cancel(id);
    tokio::time::timeout(Duration::from_secs(10), actor)
        .await
        .unwrap()
        .unwrap();
    let done = h.cp.get(id);
    assert_eq!(kind(&done, "a"), TaskStateKind::Cancelled);
    assert_eq!(kind(&done, "b"), TaskStateKind::Cancelled);
    assert_eq!(done.spec.state.kind(), JobStateKind::Cancelled);
    assert_eq!(
        h.exec.lock().signals,
        [("a".to_string(), StopSignal::Terminate)]
    );
    assert_eq!(h.exec.lock().cleaned, [true]);
}

#[tokio::test]
async fn cancel_while_claimed_cancels_all() {
    let h = harness();
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    h.cp.cancel(j.id);
    let done = h.run(j).await;
    assert_eq!(done.spec.state.kind(), JobStateKind::Cancelled);
    assert!(
        done.spec
            .tasks
            .iter()
            .all(|t| t.state.kind() == TaskStateKind::Cancelled)
    );
    assert!(h.spawned().is_empty());
}

#[tokio::test(start_paused = true)]
async fn timeout_kills_and_marks_timeout() {
    let h = harness();
    h.exec.set("a", hang(true));
    let mut t = task("a", &[]);
    t.timeout_secs = Some(2);
    let j = h.claim(job_spec(vec![t]));
    let done = h.run(j).await;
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
    let sigs: Vec<StopSignal> = h.exec.lock().signals.iter().map(|(_, s)| *s).collect();
    assert_eq!(sigs, [StopSignal::Terminate, StopSignal::Kill]);
}

#[tokio::test]
async fn reaped_job_kills_local_tasks() {
    let h = harness();
    h.exec.set("a", hang(true));
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    let id = j.id;
    let actor = h.start(j);
    h.until(|h| h.spawned() == ["a"]).await;
    let mut reaped = h.cp.get(id);
    reaped.spec.state = JobState::Failed {
        runner_id: None,
        started_at: None,
        reason: JobFailure::RunnerLost,
        finished_at: Default::default(),
    };
    h.cp.write(Actor::Server, &reaped).unwrap();
    tokio::time::timeout(Duration::from_secs(10), actor)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.exec.lock().signals, [("a".to_string(), StopSignal::Kill)]);
    let done = h.cp.get(id);
    assert!(matches!(
        done.spec.task("a").unwrap().state,
        TaskState::Failed {
            reason: TaskFailure::RunnerLost,
            ..
        }
    ));
    assert_eq!(h.exec.lock().cleaned, [true]);
}

#[tokio::test]
async fn flush_logs_before_terminal_put() {
    let h = harness();
    h.exec.set(
        "a",
        Behavior::Exit {
            code: 0,
            delay: Duration::from_millis(20),
            output: "hello\nworld\n".into(),
        },
    );
    let j = h.claim(job_spec(vec![task("a", &[])]));
    let id = j.id;
    let done = h.run(j).await;
    assert_eq!(done.spec.state.kind(), JobStateKind::Succeeded);
    let log = h.cp.log_text(id, "a");
    assert!(log.contains("hello\nworld\n"), "{log}");
    assert!(log.contains("exited with code 0"), "{log}");
    assert_eq!(h.exec.lock().cleaned, [false]);
}

#[tokio::test]
async fn abort_abandons_job() {
    let h = harness();
    h.exec.set("a", hang(false));
    let j = h.claim(job_spec(vec![task("a", &[]), task("b", &["a"])]));
    let id = j.id;
    let actor = h.start(j);
    h.until(|h| h.spawned() == ["a"]).await;
    h.abort.cancel();
    tokio::time::timeout(Duration::from_secs(10), actor)
        .await
        .unwrap()
        .unwrap();
    let done = h.cp.get(id);
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerLost,
            ..
        }
    ));
    assert!(matches!(
        done.spec.task("a").unwrap().state,
        TaskState::Failed {
            reason: TaskFailure::RunnerLost,
            ..
        }
    ));
    assert_eq!(kind(&done, "b"), TaskStateKind::Skipped);
    assert_eq!(
        h.exec.lock().signals,
        [("a".to_string(), StopSignal::Terminate)]
    );
}

/// Declared outputs go up with the job token after the process exits, whatever its result,
/// and before the PUT that finishes the task. Failures are logged and change nothing.
#[tokio::test]
async fn uploads_outputs_before_the_terminal_put() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    std::fs::create_dir(w.join("dist")).unwrap();
    std::fs::write(w.join("dist/app.tar.gz"), b"bytes").unwrap();
    std::fs::write(w.join("dist/notes.txt"), b"n").unwrap();
    std::fs::write(
        w.join("junit.xml"),
        r#"<testsuites><testsuite name="s"><testcase name="a"/><testcase name="b"><failure message="no"/></testcase></testsuite></testsuites>"#,
    )
    .unwrap();
    std::fs::write(w.join("bad.xml"), "<html/>").unwrap();
    h.exec.lock().workdir = Some(w.display().to_string());
    h.exec.set("t", exit(3));
    h.cp.lock()
        .upload_errors
        .push_back(api_err(Code::ArtifactStoreFailed, "store down", serde_json::Value::Null));
    let mut t = task("t", &[]);
    t.artifacts = vec!["dist/*".into()];
    t.junit = vec!["junit.xml".into(), "bad.xml".into()];
    let job = h.run(h.claim(job_spec(vec![t]))).await;
    assert_eq!(kind(&job, "t"), TaskStateKind::Failed);

    let st = h.cp.lock();
    let paths: Vec<&str> = st.uploads.iter().map(|u| u.path.as_str()).collect();
    // The first file met the injected failure.
    assert_eq!(paths, ["dist/notes.txt", "junit.xml"]);
    assert_eq!(st.uploads[0].bytes.as_deref(), Some(&b"n"[..]));
    let counts = st.uploads[1].report.unwrap();
    assert_eq!((counts.passed, counts.failed), (1, 1));
    assert!(st.uploads.iter().all(|u| {
        let scope = metor_ci_auth::TokenInfo::inspect(&u.token).unwrap().job_scope;
        u.task.as_str() == "t" && scope == Some(job.id.0)
    }));
    let finished = st
        .puts
        .iter()
        .position(|p| p.spec.task("t").unwrap().state.is_terminal())
        .unwrap();
    assert!(st.uploads.iter().all(|u| u.puts_before <= finished));
    drop(st);

    let log = h.cp.log_text(job.id, "t");
    assert!(log.contains("MCI-4010: uploading dist/app.tar.gz failed: store down"), "{log}");
    assert!(log.contains("uploaded dist/notes.txt (1 B) as artifact #1\n"), "{log}");
    assert!(log.contains("uploaded junit.xml as test report #1: 1 passed, 1 failed"), "{log}");
    assert!(log.contains("MCI-4011: bad.xml isn't a JUnit report: the root element"), "{log}");
}

/// A server without a store answers `artifacts_disabled`; the runner says so once and stops.
#[tokio::test]
async fn stops_uploading_without_a_store() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"a").unwrap();
    std::fs::write(dir.path().join("b"), b"b").unwrap();
    h.exec.lock().workdir = Some(dir.path().display().to_string());
    h.cp.lock()
        .upload_errors
        .push_back(api_err(Code::ArtifactsDisabled, "no store", serde_json::Value::Null));
    let mut t = task("t", &[]);
    t.artifacts = vec!["*".into()];
    let job = h.run(h.claim(job_spec(vec![t]))).await;
    assert_eq!(kind(&job, "t"), TaskStateKind::Succeeded);
    assert!(h.cp.lock().uploads.is_empty());
    let log = h.cp.log_text(job.id, "t");
    assert_eq!(log.matches("no artifact store").count(), 1, "{log}");
}
