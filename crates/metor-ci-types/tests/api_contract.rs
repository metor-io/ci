//! Wire-contract tests for `metor_ci_types::api`.

use metor_ci_types::api::headers::{
    WS_PROTOCOL, bearer_protocol, etag, parse_if_match, token_from_protocol,
};
use metor_ci_types::api::routes;
use metor_ci_types::api::*;
use metor_ci_types::validate::validate_job_spec;
use metor_ci_types::*;
use miette::Diagnostic;
use serde_json::json;

#[test]
fn unknown_server_code_keeps_raw_code() {
    let e: ApiError = serde_json::from_value(
        json!({"code": "MCI-3999", "name": "some_new_error", "message": "new"}),
    )
    .unwrap();
    assert_eq!(e.code, Code::Unknown);
    assert_eq!(e.raw_code, "MCI-3999");
    assert_eq!(Diagnostic::code(&e).unwrap().to_string(), "MCI-3999");
    assert!(
        Diagnostic::help(&e)
            .unwrap()
            .to_string()
            .contains("upgrade")
    );
    assert_eq!(e.http_status(), 500);
    assert_eq!(serde_json::to_value(&e).unwrap()["code"], "MCI-3999");
}

#[test]
fn known_code_roundtrip() {
    let e = ApiError::new(Code::VersionConflict, "job 42 is at version 1040")
        .with_details(json!({"expected": 1031}));
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(
        v,
        json!({"code": "MCI-3005", "name": "version_conflict", "message": "job 42 is at version 1040", "details": {"expected": 1031}})
    );
    let back: ApiError = serde_json::from_value(v).unwrap();
    assert_eq!(back, e);
    assert_eq!(back.http_status(), 409);
}

/// The same failure renders the same code and help locally and from the server (plan 02 §12).
#[test]
fn validation_error_renders_identically_local_and_remote() {
    let (name, job) = serde_json::from_value::<CreateJob>(json!({
        "tasks": [{"id": "a", "cmds": ["x"], "depends_on": ["a"]}]
    }))
    .unwrap()
    .into_parts();
    let local = validate_job_spec(&name, &job).unwrap_err();
    let wire = serde_json::to_value(ApiError::from(&local)).unwrap();
    assert_eq!(wire["code"], "MCI-1004");
    assert_eq!(
        wire["details"]["violations"][0],
        json!({
            "path": "/tasks/0/depends_on/0", "code": "MCI-1004", "name": "task_cycle", "message": "task \"a\" depends on itself"
        })
    );
    let remote: ApiError = serde_json::from_value(wire).unwrap();
    assert_eq!(
        Diagnostic::code(&remote).unwrap().to_string(),
        Diagnostic::code(&local).unwrap().to_string()
    );
    assert_eq!(
        Diagnostic::help(&remote).unwrap().to_string(),
        Diagnostic::help(&local).unwrap().to_string()
    );
    assert_eq!(remote.http_status(), 422);
}

#[test]
fn create_job_defaults_and_strictness() {
    let c: CreateJob =
        serde_json::from_value(json!({"tasks": [{"id": "t", "cmds": ["true"]}]})).unwrap();
    let (name, job) = c.into_parts();
    assert_eq!(name, "job");
    assert_eq!(job.state, JobState::Pending);
    assert_eq!(job.runner_selector, RunnerSelector::default());
    let typo = serde_json::from_value::<CreateJob>(
        json!({"tasks": [{"id": "t", "cmds": ["x"], "env": {}}]}),
    );
    assert!(typo.is_err(), "unknown fields are rejected on create");
}

#[test]
fn put_accepts_full_object_and_minimal_body() {
    let full = json!({
        "id": 42, "name": "ci", "version": 7, "created_at": "2026-11-26T10:00:00Z", "updated_at": "2026-11-26T10:00:00Z",
        "derived": {"task_counts": {"pending": 1, "running": 0, "succeeded": 0, "failed": 0, "cancelled": 0, "skipped": 0, "allowed": 0}},
        "tasks": [{"id": "t", "cmds": ["true"]}], "state": {"state": "claimed", "runner_id": 7}
    });
    let p: Put<Job> = serde_json::from_value(full).unwrap();
    assert_eq!(p.version, Some(7));
    assert_eq!(p.spec.state.owner(), Some(RunnerId(7)));
    let minimal: Put<Job> =
        serde_json::from_value(json!({"tasks": [{"id": "t", "cmds": ["true"]}]})).unwrap();
    assert_eq!(minimal.version, None);
}

#[test]
fn frames_wire_shape() {
    let f: WatchFrame<Runner> = WatchFrame::Event {
        event: Event::Delete {
            seq: 3,
            id: RunnerId(1),
        },
    };
    assert_eq!(
        serde_json::to_value(&f).unwrap(),
        json!({"type": "event", "event": {"op": "delete", "seq": 3, "id": 1}})
    );
    assert_eq!(
        serde_json::to_value(WatchFrame::<Job>::CaughtUp { seq: 9 }).unwrap(),
        json!({"type": "caught_up", "seq": 9})
    );
    let chunk = LogFrame::Chunk(LogChunk {
        seq: 3,
        stream: LogStream::Stdout,
        data: "hi\n".into(),
        created_at: "2026-11-26T10:00:00Z".parse().unwrap(),
    });
    assert_eq!(
        serde_json::to_value(&chunk).unwrap(),
        json!({"type": "chunk", "seq": 3, "stream": "stdout", "data": "hi\n", "created_at": "2026-11-26T10:00:00Z"})
    );
    assert_eq!(
        serde_json::to_value(LogFrame::Eof { last_seq: None }).unwrap(),
        json!({"type": "eof", "last_seq": null})
    );
    assert_eq!(
        serde_json::to_value(LogFrame::Heartbeat).unwrap(),
        json!({"type": "heartbeat"})
    );
}

#[test]
fn refs_and_routes() {
    assert_eq!(
        Ref::<Runner>::from("gpu-box-1"),
        Ref::Name("gpu-box-1".into())
    );
    assert_eq!(Ref::<Runner>::from("17"), Ref::Id(RunnerId(17)));
    assert_eq!(Ref::<Runner>::Name("a b/c".into()).to_string(), "a%20b%2Fc");
    assert_eq!(routes::item_path::<Job>(&JobId(4).into()), "/jobs/4");
    assert_eq!(routes::item::<Runner>(), "/runners/{id}");
    assert_eq!(routes::collection_watch::<Job>(), "/jobs/watch");
    assert_eq!(
        routes::logs_path(JobId(4), &TaskKey::new("build").unwrap()),
        "/jobs/4/tasks/build/logs"
    );
}

#[test]
fn if_match_parsing() {
    assert_eq!(parse_if_match("\"12\""), Ok(12));
    assert_eq!(parse_if_match("12"), Ok(12));
    assert_eq!(parse_if_match(&etag(5)), Ok(5));
    for bad in ["*", "W/\"12\"", "abc"] {
        assert_eq!(parse_if_match(bad).unwrap_err().code, Code::IfMatchMismatch);
    }
}

#[test]
fn bearer_protocol_roundtrip() {
    for token in ["YWJj", "YWJjZA==", "YWJjZGU=", "a-b_c"] {
        let entry = bearer_protocol(token);
        assert!(
            entry.starts_with("bearer.") && !entry.contains('='),
            "{entry}"
        );
        let back = token_from_protocol(&entry).unwrap();
        assert_eq!(back.trim_end_matches('='), token.trim_end_matches('='));
        assert_eq!(back.len() % 4, 0, "{back}");
    }
    assert_eq!(token_from_protocol(WS_PROTOCOL), None);
}

#[test]
fn filters() {
    let f: JobFilter =
        serde_json::from_value(json!({"state": "pending,blocked", "parent": 3})).unwrap();
    assert_eq!(
        f.state,
        Some(vec![JobStateKind::Pending, JobStateKind::Blocked])
    );
    assert_eq!(
        serde_json::to_value(&f).unwrap(),
        json!({"state": "pending,blocked", "parent": 3})
    );
    assert_eq!(
        serde_json::to_value(JobFilter::default()).unwrap(),
        json!({})
    );
    let online = RunnerFilter {
        online: Some(true),
        ..Default::default()
    };
    assert_eq!(
        Runner::check_watch_filter(&online).unwrap_err().code,
        Code::FilterNotWatchable
    );
    assert!(Job::check_watch_filter(&JobFilter::default()).is_ok());
}

#[test]
fn page_defaults() {
    let p = PageParams::default();
    assert_eq!((p.limit(), p.order()), (100, Order::Desc));
    assert_eq!(
        PageParams {
            limit: Some(5000),
            ..Default::default()
        }
        .limit(),
        1000
    );
}
