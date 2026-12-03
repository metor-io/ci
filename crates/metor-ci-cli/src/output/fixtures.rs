//! Fixed objects for rendering snapshots.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_types::*;
use serde_json::json;

use super::*;

pub fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_795_000_000, 0).unwrap_or_default()
}

fn ago(s: i64) -> DateTime<Utc> {
    now() - TimeDelta::seconds(s)
}

fn task(id: &str, state: TaskState, deps: &[&str]) -> Task {
    Task {
        metadata: Default::default(),
        id: TaskKey::new(id).unwrap(),
        name: None,
        env_vars: BTreeMap::new(),
        cmds: vec![format!("./{id}.sh")],
        depends_on: deps.iter().map(|d| TaskKey::new(*d).unwrap()).collect(),
        timeout_secs: None,
        allow_failure: false,
        state,
    }
}

fn job(id: i64, name: &str, state: JobState, tasks: Vec<Task>) -> Object<Job> {
    let spec = Job {
        metadata: Default::default(),
        subtree: None,
        tasks,
        state,
        depends_on: vec![],
        parent: None,
        queue: None,
        queue_entry: None,
        enqueued_at: None,
        trigger: None,
        created_by: None,
        spec_run: None,
        runner_selector: RunnerSelector::default(),
        allow_failure: false,
    };
    Object {
        project: None,
        id: JobId(id),
        name: name.into(),
        version: id * 10,
        created_at: ago(id * 60),
        updated_at: ago(id * 30),
        derived: JobDerived {
            task_counts: spec.task_counts(),
        },
        spec,
    }
}

pub fn one_task_job() -> Object<Job> {
    job(
        7,
        "solo",
        JobState::Pending,
        vec![task("build", TaskState::Pending, &[])],
    )
}

/// One job per state, with every failure reason somewhere.
pub fn jobs() -> Vec<Object<Job>> {
    let r1 = RunnerId(1);
    let mut blocked = job(
        9,
        "deploy",
        JobState::Blocked,
        vec![task("ship", TaskState::Pending, &[])],
    );
    blocked.spec.depends_on = vec![JobId(8)];
    let mut allowed = job(
        2,
        "flaky",
        JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::TaskFailed,
            finished_at: ago(30),
        },
        vec![task(
            "t",
            TaskState::Failed {
                started_at: Some(ago(95)),
                reason: TaskFailure::Signal { signal: 9 },
                finished_at: ago(30),
                artifacts: vec![],
            },
            &[],
        )],
    );
    allowed.spec.allow_failure = true;
    vec![
        blocked,
        job(
            8,
            "",
            JobState::Pending,
            vec![task("a", TaskState::Pending, &[])],
        ),
        job(
            7,
            "test",
            JobState::Running {
                runner_id: r1,
                started_at: ago(200),
            },
            vec![
                task(
                    "build",
                    TaskState::Succeeded {
                        started_at: Some(ago(165)),
                        finished_at: ago(100),
                        artifacts: vec![],
                    },
                    &[],
                ),
                task(
                    "test",
                    TaskState::Running {
                        started_at: ago(95),
                    },
                    &["build"],
                ),
                task("lint", TaskState::Pending, &["build"]),
            ],
        ),
        job(
            6,
            "claimed",
            JobState::Claimed {
                runner_id: RunnerId(99),
                claimed_at: ago(5),
            },
            vec![task("a", TaskState::Pending, &[])],
        ),
        job(
            5,
            "stopping",
            JobState::Cancelling {
                started_at: Some(ago(55)),
                runner_id: r1,
                requested_at: ago(3),
            },
            vec![task(
                "a",
                TaskState::Running {
                    started_at: ago(50),
                },
                &[],
            )],
        ),
        job(
            4,
            "a-very-long-job-name-that-goes-on-and-on-and-on",
            JobState::Succeeded {
                runner_id: Some(r1),
                started_at: Some(ago(4260)),
                finished_at: ago(4000),
            },
            vec![task(
                "a",
                TaskState::Succeeded {
                    started_at: Some(ago(4250)),
                    finished_at: ago(4000),
                    artifacts: vec![],
                },
                &[],
            )],
        ),
        job(
            3,
            "bench",
            JobState::Failed {
                runner_id: None,
                started_at: None,
                reason: JobFailure::RunnerLost,
                finished_at: ago(3600),
            },
            vec![
                task(
                    "exit",
                    TaskState::Failed {
                        started_at: Some(ago(3790)),
                        reason: TaskFailure::ExitCode { code: 101 },
                        finished_at: ago(3700),
                        artifacts: vec![],
                    },
                    &[],
                ),
                task(
                    "slow",
                    TaskState::Failed {
                        started_at: Some(ago(4300)),
                        reason: TaskFailure::Timeout,
                        finished_at: ago(3700),
                        artifacts: vec![],
                    },
                    &[],
                ),
                task(
                    "lost",
                    TaskState::Failed {
                        started_at: Some(ago(3720)),
                        reason: TaskFailure::RunnerLost,
                        finished_at: ago(3600),
                        artifacts: vec![],
                    },
                    &[],
                ),
                task(
                    "err",
                    TaskState::Failed {
                        started_at: None,
                        reason: TaskFailure::RunnerError {
                            code: "MCI-4002".into(),
                            message: "spawn failed".into(),
                        },
                        finished_at: ago(3600),
                        artifacts: vec![],
                    },
                    &[],
                ),
                task(
                    "skip",
                    TaskState::Skipped {
                        started_at: None,
                        finished_at: ago(3600),
                    },
                    &["exit"],
                ),
                task(
                    "stop",
                    TaskState::Cancelled {
                        started_at: None,
                        finished_at: ago(3600),
                    },
                    &[],
                ),
            ],
        ),
        allowed,
        job(
            1,
            "nope",
            JobState::Failed {
                runner_id: None,
                started_at: None,
                reason: JobFailure::RunnerError,
                finished_at: ago(90000),
            },
            vec![task(
                "a",
                TaskState::Skipped {
                    started_at: None,
                    finished_at: ago(90000),
                },
                &[],
            )],
        ),
        job(
            10,
            "gone",
            JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: ago(10),
            },
            vec![task(
                "a",
                TaskState::Cancelled {
                    started_at: None,
                    finished_at: ago(10),
                },
                &[],
            )],
        ),
        job(
            12,
            "fan-out",
            JobState::Waiting {
                runner_id: Some(r1),
                started_at: Some(ago(300)),
                tasks_finished_at: ago(240),
                failure: None,
            },
            vec![task(
                "spawn",
                TaskState::Succeeded {
                    started_at: Some(ago(290)),
                    finished_at: ago(240),
                    artifacts: vec![],
                },
                &[],
            )],
        ),
        job(
            13,
            "fan-in",
            JobState::Failed {
                runner_id: Some(r1),
                started_at: Some(ago(600)),
                reason: JobFailure::ChildFailed,
                finished_at: ago(20),
            },
            vec![task(
                "spawn",
                TaskState::Succeeded {
                    started_at: Some(ago(590)),
                    finished_at: ago(560),
                    artifacts: vec![],
                },
                &[],
            )],
        ),
        job(
            11,
            "skipped",
            JobState::Skipped {
                runner_id: None,
                started_at: None,
                finished_at: ago(10),
            },
            vec![task(
                "a",
                TaskState::Skipped {
                    started_at: None,
                    finished_at: ago(10),
                },
                &[],
            )],
        ),
    ]
}

pub fn runner_names() -> HashMap<RunnerId, String> {
    HashMap::from([(RunnerId(1), "gpu-box-1".to_string())])
}

pub fn runners() -> Vec<Object<Runner>> {
    let r = |id: i64, name: &str, online: bool, seen: i64, meta: serde_json::Value| Object {
        project: None,
        id: RunnerId(id),
        name: name.into(),
        version: id,
        created_at: ago(86400 * 3),
        updated_at: ago(seen),
        derived: RunnerDerived { online },
        spec: Runner {
            metadata: serde_json::from_value(meta).unwrap(),
            last_seen: ago(seen),
        },
    };
    vec![
        r(
            1,
            "gpu-box-1",
            true,
            4,
            json!({"os":"linux","arch":"x86_64","core_count":32,"tags":["gpu","x86"],"memory":68719476736u64}),
        ),
        r(
            2,
            "mac-mini",
            false,
            7200,
            json!({"os":"macos","arch":"aarch64","core_count":8}),
        ),
        r(3, "bare", false, 600, json!({})),
    ]
}

pub fn queues() -> Vec<Object<Queue>> {
    let entry = |id: i64, name: &str, parent: Option<i64>, waited: i64| QueueEntry {
        id: QueueEntryId(id),
        job: serde_json::from_value(json!({
            "name": name,
            "tasks": [{"id": "a", "cmds": ["./a.sh"]}],
            "parent": parent,
            "queue": 1,
        }))
        .unwrap(),
        trigger: None,
        created_by: None,
        spec_run: None,
        enqueued_at: ago(waited),
    };
    let q = |id: i64, name: &str, spec: Queue| Object {
        project: None,
        id: QueueId(id),
        name: name.into(),
        version: id * 10,
        created_at: ago(86400),
        updated_at: ago(30),
        derived: QueueDerived {
            waiting: spec.entries.len() as u32,
        },
        spec,
    };
    vec![
        q(
            1,
            "hil-bench",
            Queue {
                concurrency: 1,
                paused: false,
                entries: vec![
                    entry(91, "flash", None, 300),
                    entry(95, "soak", Some(7), 45),
                ],
                active: vec![JobId(7)],
            },
        ),
        q(
            2,
            "deploy",
            Queue {
                concurrency: 2,
                paused: true,
                entries: vec![],
                active: vec![],
            },
        ),
    ]
}

/// Renders in every format; with `color`, pretty uses ANSI.
pub fn all_formats<R: Render>(v: &R, width: u16) -> String {
    let mut s = String::new();
    for (label, fmt, color) in [
        ("pretty", OutputFormat::Pretty, false),
        ("pretty+ansi", OutputFormat::Pretty, true),
        ("raw", OutputFormat::Raw, false),
        ("json", OutputFormat::Json, false),
    ] {
        let p = Printer::fixed(fmt, color, width, now());
        let mut out = Vec::new();
        p.render(v, &mut out).unwrap();
        s.push_str(&format!(
            "--- {label} ---\n{}",
            String::from_utf8(out).unwrap()
        ));
    }
    s
}
