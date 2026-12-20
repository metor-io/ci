//! Golden tests pinning the wire format.

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_types::object::ENVELOPE_FIELDS;
use metor_ci_types::*;
use serde_json::{Value, json};

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn sample_job() -> Object<Job> {
    Object {
        project: None,
        id: JobId(42),
        name: "ci".into(),
        version: 1031,
        created_at: t("2026-11-26T10:00:00Z"),
        updated_at: t("2026-11-26T10:05:00Z"),
        derived: JobDerived::default(),
        spec: Job {
            gate: None,
            metadata: Default::default(),
            subtree: None,
            tasks: vec![Task {
                metadata: Default::default(),
                id: TaskKey::new("build").unwrap(),
                name: None,
                env_vars: [("RUST_LOG".to_string(), "info".to_string())].into(),
                cmds: vec!["cargo build".into()],
                depends_on: vec![],
                timeout_secs: Some(600),
                allow_failure: false,
                artifacts: Vec::new(),
                junit: Vec::new(),
                state: TaskState::Running {
                    started_at: t("2026-11-26T10:01:00Z"),
                },
            }],
            state: JobState::Running {
                runner_id: RunnerId(3),
                started_at: t("2026-11-26T10:00:30Z"),
            },
            depends_on: vec![JobId(7)],
            parent: None,
            queue: None,
            queue_entry: None,
            enqueued_at: None,
            trigger: None,
            created_by: None,
            spec_run: None,
            runner_selector: RunnerSelector::contains("tags", "gpu"),
            allow_failure: false,
        },
    }
}

#[test]
fn job_object_golden() {
    let want = json!({
        "id": 42, "name": "ci", "version": 1031,
        "created_at": "2026-11-26T10:00:00Z", "updated_at": "2026-11-26T10:05:00Z",
        "derived": {"task_counts": {"pending": 0, "running": 0, "succeeded": 0, "failed": 0, "cancelled": 0, "skipped": 0, "allowed": 0}},
        "tasks": [{
            "id": "build", "name": null, "env_vars": {"RUST_LOG": "info"}, "cmds": ["cargo build"],
            "depends_on": [], "timeout_secs": 600, "allow_failure": false,
            "state": {"state": "running", "started_at": "2026-11-26T10:01:00Z"}
        }],
        "state": {"state": "running", "runner_id": 3, "started_at": "2026-11-26T10:00:30Z"},
        "depends_on": [7], "parent": null, "queue": null,
        "queue_entry": null, "enqueued_at": null, "trigger": null, "created_by": null,
        "runner_selector": {"kind": "contains", "key": "tags", "value": "gpu"},
        "allow_failure": false
    });
    let job = sample_job();
    assert_eq!(serde_json::to_value(&job).unwrap(), want);
    assert_eq!(serde_json::from_value::<Object<Job>>(want).unwrap(), job);
}

#[test]
fn every_state_variant_golden() {
    let at = t("2026-01-01T00:00:00Z");
    let cases = [
        (JobState::Blocked, json!({"state": "blocked"})),
        (JobState::Pending, json!({"state": "pending"})),
        (
            JobState::AwaitingInput { since: at },
            json!({"state": "awaiting_input", "since": "2026-01-01T00:00:00Z"}),
        ),
        (
            JobState::Claimed {
                runner_id: RunnerId(1),
                claimed_at: at,
            },
            json!({"state": "claimed", "runner_id": 1, "claimed_at": "2026-01-01T00:00:00Z"}),
        ),
        (
            JobState::Cancelling {
                started_at: None,
                runner_id: RunnerId(1),
                requested_at: at,
            },
            json!({"state": "cancelling", "runner_id": 1, "started_at": null,
                   "requested_at": "2026-01-01T00:00:00Z"}),
        ),
        (
            JobState::Failed {
                runner_id: Some(RunnerId(1)),
                started_at: Some(at),
                reason: JobFailure::RunnerLost,
                finished_at: at,
            },
            json!({"state": "failed", "reason": {"kind": "runner_lost"}, "runner_id": 1,
                   "started_at": "2026-01-01T00:00:00Z", "finished_at": "2026-01-01T00:00:00Z"}),
        ),
        (
            JobState::Waiting {
                runner_id: Some(RunnerId(1)),
                started_at: Some(at),
                tasks_finished_at: at,
                failure: None,
            },
            json!({"state": "waiting", "runner_id": 1, "started_at": "2026-01-01T00:00:00Z",
                   "tasks_finished_at": "2026-01-01T00:00:00Z", "failure": null}),
        ),
        (
            JobState::Failed {
                runner_id: Some(RunnerId(1)),
                started_at: Some(at),
                reason: JobFailure::ChildFailed,
                finished_at: at,
            },
            json!({"state": "failed", "reason": {"kind": "child_failed"}, "runner_id": 1,
                   "started_at": "2026-01-01T00:00:00Z", "finished_at": "2026-01-01T00:00:00Z"}),
        ),
        (
            JobState::Skipped {
                runner_id: None,
                started_at: None,
                finished_at: at,
            },
            json!({"state": "skipped", "runner_id": null, "started_at": null,
                   "finished_at": "2026-01-01T00:00:00Z"}),
        ),
    ];
    for (state, want) in cases {
        assert_eq!(serde_json::to_value(&state).unwrap(), want);
    }
    // Rows written before D78 have no run history.
    let old_row = json!({"state": "succeeded", "finished_at": "2026-01-01T00:00:00Z"});
    assert_eq!(
        serde_json::from_value::<JobState>(old_row).unwrap(),
        JobState::Succeeded {
            runner_id: None,
            started_at: None,
            finished_at: at,
        }
    );
    let failed = TaskState::Failed {
        started_at: None,
        reason: TaskFailure::RunnerError {
            code: "MCI-4002".into(),
            message: "spawn".into(),
        },
        finished_at: at,
    };
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        json!({"state": "failed", "reason": {"kind": "runner_error", "code": "MCI-4002", "message": "spawn"}, "started_at": null,
               "finished_at": "2026-01-01T00:00:00Z"})
    );
    assert_eq!(
        serde_json::to_value(TaskFailure::ExitCode { code: 2 }).unwrap(),
        json!({"kind": "exit_code", "code": 2})
    );
}

#[test]
fn selector_wire_shape_d45() {
    let s = RunnerSelector::all([
        RunnerSelector::exact("os", "linux"),
        RunnerSelector::any([]),
    ]);
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"kind": "all", "selectors": [
            {"kind": "exact", "key": "os", "value": "linux"},
            {"kind": "any", "selectors": []}
        ]})
    );
    assert_eq!(
        serde_json::to_value(RunnerSelector::default()).unwrap(),
        json!({"kind": "all", "selectors": []})
    );
}

#[test]
fn event_golden() {
    let ev: Event<Runner> = Event::Delete {
        seq: 9,
        id: RunnerId(4),
    };
    assert_eq!(
        serde_json::to_value(&ev).unwrap(),
        json!({"op": "delete", "seq": 9, "id": 4})
    );
    let job = sample_job();
    let ev = Event::Update {
        seq: 1031,
        object: job.clone(),
    };
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["op"], "update");
    assert_eq!(v["object"]["id"], 42);
    assert_eq!(serde_json::from_value::<Event<Job>>(v).unwrap(), ev);
}

#[test]
fn omitted_timestamps_default() {
    let job: Job = serde_json::from_value(json!({
        "tasks": [{"id": "a", "cmds": ["true"]}],
        "state": {"state": "claimed", "runner_id": 5}
    }))
    .unwrap();
    assert_eq!(
        job.state,
        JobState::Claimed {
            runner_id: RunnerId(5),
            claimed_at: DateTime::<Utc>::default()
        }
    );
    assert_eq!(job.tasks[0].state, TaskState::Pending);
    assert_eq!(job.runner_selector, RunnerSelector::default());
}

#[test]
fn derived_ignored_on_input_and_recomputed() {
    let mut v = serde_json::to_value(sample_job()).unwrap();
    v["derived"] = json!({"task_counts": {"pending": 99, "running": 0, "succeeded": 0, "failed": 0, "cancelled": 0, "skipped": 0, "allowed": 0}});
    let obj: Object<Job> = serde_json::from_value(v).unwrap();
    let ctx = DeriveCtx {
        now: t("2026-11-26T11:00:00Z"),
        runner_stale_after: TimeDelta::seconds(60),
    };
    assert_eq!(obj.with_derived(&ctx).derived.task_counts.running, 1);
}

#[test]
fn envelope_field_names_do_not_collide() {
    let job = serde_json::to_value(&sample_job().spec).unwrap();
    let runner = serde_json::to_value(Runner {
        metadata: Default::default(),
        last_seen: Default::default(),
    })
    .unwrap();
    for spec in [job, runner] {
        let Value::Object(map) = spec else { panic!() };
        for f in ENVELOPE_FIELDS {
            assert!(!map.contains_key(*f), "spec uses envelope field {f}");
        }
    }
}

#[test]
fn runner_online_threshold() {
    let now = t("2026-11-26T11:00:00Z");
    let r = Runner {
        metadata: Default::default(),
        last_seen: t("2026-11-26T10:59:30Z"),
    };
    assert!(r.is_online(now, TimeDelta::seconds(60)));
    assert!(!r.is_online(now, TimeDelta::seconds(30)));
}

#[test]
fn kinds_parse_their_wire_names() {
    for k in JobStateKind::ALL {
        assert_eq!(k.as_str().parse::<JobStateKind>().unwrap(), *k);
    }
    for k in TaskStateKind::ALL {
        assert_eq!(k.as_str().parse::<TaskStateKind>().unwrap(), *k);
    }
    for s in [LogStream::Stdout, LogStream::Stderr, LogStream::System] {
        assert_eq!(s.as_str().parse::<LogStream>().unwrap(), s);
    }
    assert_eq!(
        "bogus".parse::<JobStateKind>().unwrap_err(),
        UnknownJobState("bogus".into())
    );
    assert_eq!(
        "Running".parse::<TaskStateKind>().unwrap_err().to_string(),
        "unknown task state \"Running\""
    );
    assert_eq!(
        "out".parse::<LogStream>().unwrap_err().to_string(),
        "unknown log stream \"out\""
    );
}
