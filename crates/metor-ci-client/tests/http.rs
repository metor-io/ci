mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use common::{TOKEN, api_error, job, runner};
use futures_util::{StreamExt, TryStreamExt};
use metor_ci_client::{Client, Error, Mutate};
use metor_ci_types::api::{
    AppendLogsResponse, CallerInfo, CreateJob, CreateTask, JobFilter, ListResponse, LogChunk,
    LogChunkIn, LogPage, LogQuery, Order, PageParams, RunnerFilter, ServerInfo,
};
use metor_ci_types::{
    Code, Coded, JobId, JobState, JobStateKind, LogStream, RunnerId, RunnerSelector, TaskKey,
};
use miette::Diagnostic;
use serde_json::json;
use wiremock::matchers::{
    body_json, body_partial_json, header, method, path, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn setup() -> (MockServer, Client) {
    let server = MockServer::start().await;
    let client = Client::new(server.uri(), TOKEN).unwrap();
    (server, client)
}

fn diag_code(e: &Error) -> String {
    Diagnostic::code(e).unwrap().to_string()
}

fn ok(body: impl serde::Serialize) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn err(code: Code, details: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(code.http_status()).set_body_json(api_error(code, details))
}

#[tokio::test]
async fn info_and_auth_header() {
    let (server, client) = setup().await;
    let info = ServerInfo {
        api_version: 1,
        server_version: "0.1.0".into(),
        runner_stale_after_secs: 60,
        event_retention_hours: 24,
        now: "2026-11-27T00:00:00Z".parse().unwrap(),
        caller: CallerInfo::Runner {
            name: "r".into(),
            runner_id: Some(RunnerId(3)),
            job_scope: None,
        },
        token_expires_at: Some("2026-11-28T00:00:00Z".parse().unwrap()),
        public_url: None,
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/info"))
        .and(header("authorization", "Bearer tok"))
        .respond_with(ok(&info))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(client.info().await.unwrap(), info);
}

#[tokio::test]
async fn base_url_with_prefix_is_not_doubled() {
    let server = MockServer::start().await;
    let client = Client::new(format!("{}/api/v1/", server.uri()), TOKEN).unwrap();
    let j = job(42, 7, json!({"state": "pending"}));
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs/42"))
        .respond_with(ok(&j))
        .mount(&server)
        .await;
    assert_eq!(
        client
            .project("default")
            .jobs()
            .get(JobId(42))
            .await
            .unwrap(),
        j
    );
}

#[tokio::test]
async fn get_runner_by_name_percent_encodes() {
    let (server, client) = setup().await;
    let r = runner(3, 2, json!({}));
    Mock::given(method("GET"))
        .and(path("/api/v1/runners/a%20b"))
        .respond_with(ok(&r))
        .mount(&server)
        .await;
    assert_eq!(client.runners().get("a b").await.unwrap(), r);
}

#[tokio::test]
async fn list_sends_page_and_filter_query() {
    let (server, client) = setup().await;
    let resp = ListResponse {
        items: vec![job(1, 2, json!({"state": "pending"}))],
        next_after: None,
        as_of: 99,
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs"))
        .and(query_param("limit", "5"))
        .and(query_param("order", "asc"))
        .and(query_param("state", "pending,blocked"))
        .and(query_param("parent", "4"))
        .and(query_param_is_missing("after"))
        .respond_with(ok(&resp))
        .expect(1)
        .mount(&server)
        .await;
    let filter = JobFilter {
        state: Some(vec![JobStateKind::Pending, JobStateKind::Blocked]),
        parent: Some(JobId(4)),
        ..Default::default()
    };
    let page = PageParams {
        limit: Some(5),
        after: None,
        order: Some(Order::Asc),
    };
    assert_eq!(
        client
            .project("default")
            .jobs()
            .list(&filter, &page)
            .await
            .unwrap(),
        resp
    );
}

#[tokio::test]
async fn list_all_follows_next_after() {
    let (server, client) = setup().await;
    let page = |ids: &[i64], next: Option<i64>| ListResponse {
        items: ids
            .iter()
            .map(|&i| job(i, 1, json!({"state": "pending"})))
            .collect(),
        next_after: next,
        as_of: 50,
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs"))
        .and(query_param("after", "2"))
        .respond_with(ok(page(&[3], None)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs"))
        .and(query_param_is_missing("after"))
        .and(query_param("order", "asc"))
        .respond_with(ok(page(&[1, 2], Some(2))))
        .expect(1)
        .mount(&server)
        .await;
    let ids: Vec<i64> = client
        .project("default")
        .jobs()
        .list_all(JobFilter::default(), Order::Asc)
        .map_ok(|o| o.id.0)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(ids, [1, 2, 3]);
}

#[tokio::test]
async fn create_posts_body() {
    let (server, client) = setup().await;
    let body = CreateJob {
        gate: None,
        metadata: Default::default(),
        name: Some("ci".into()),
        tasks: vec![CreateTask {
            metadata: Default::default(),
            id: TaskKey::new("build").unwrap(),
            name: None,
            env_vars: BTreeMap::new(),
            cmds: vec!["make".into()],
            depends_on: vec![],
            timeout_secs: Some(60),
            allow_failure: false,
            artifacts: Vec::new(),
            junit: Vec::new(),
            state: None,
        }],
        depends_on: vec![],
        parent: None,
        runner_selector: RunnerSelector::default(),
        allow_failure: false,
        queue: None,
        state: None,
    };
    let created = job(42, 1, json!({"state": "pending"}));
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/default/jobs"))
        .and(body_json(&body))
        .respond_with(ResponseTemplate::new(201).set_body_json(&created))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        client
            .project("default")
            .jobs()
            .create(&body)
            .await
            .unwrap(),
        created
    );
}

#[tokio::test]
async fn update_sends_version_and_if_match() {
    let (server, client) = setup().await;
    let j = job(42, 7, json!({"state": "pending"}));
    let next = job(42, 8, json!({"state": "pending"}));
    Mock::given(method("PUT"))
        .and(path("/api/v1/projects/default/jobs/42"))
        .and(header("if-match", "\"7\""))
        .and(body_partial_json(
            json!({"id": 42, "version": 7, "name": "ci"}),
        ))
        .respond_with(ok(&next))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        client.project("default").jobs().update(&j).await.unwrap(),
        next
    );
}

#[tokio::test]
async fn delete_and_delete_if() {
    let (server, client) = setup().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/projects/default/jobs/42"))
        .and(query_param("version", "7"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/projects/default/jobs/43"))
        .and(query_param_is_missing("version"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let j = job(42, 7, json!({"state": "succeeded"}));
    client
        .project("default")
        .jobs()
        .delete_if(&j)
        .await
        .unwrap();
    client
        .project("default")
        .jobs()
        .delete(JobId(43))
        .await
        .unwrap();
}

#[tokio::test]
async fn api_error_maps_to_registry_diagnostic() {
    let (server, client) = setup().await;
    Mock::given(method("GET"))
        .respond_with(err(Code::NotFound, json!(null)))
        .mount(&server)
        .await;
    let e = client
        .project("default")
        .jobs()
        .get(JobId(1))
        .await
        .unwrap_err();
    assert!(e.is_not_found());
    assert!(!e.is_transient());
    assert!(matches!(e, Error::Api { status: 404, .. }));
    assert_eq!(diag_code(&e), "MCI-3004");
    assert_eq!(e.help().unwrap().to_string(), Code::NotFound.help());
}

#[tokio::test]
async fn unknown_code_keeps_raw_code() {
    let (server, client) = setup().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(418).set_body_json(json!({
            "code": "MCI-3999", "name": "some_new_error", "message": "from the future"
        })))
        .mount(&server)
        .await;
    let e = client
        .project("default")
        .jobs()
        .get(JobId(1))
        .await
        .unwrap_err();
    assert_eq!(Coded::code(&e), Code::Unknown);
    assert_eq!(Coded::http_status(&e), 418);
    assert_eq!(diag_code(&e), "MCI-3999");
    assert_eq!(
        e.help().unwrap().to_string(),
        Code::ClientUnknownCode.help()
    );
    assert_eq!(e.to_string(), "from the future");
    let Error::Api { error, .. } = e else {
        panic!("not an api error")
    };
    assert_eq!(error.name, "some_new_error");
}

#[tokio::test]
async fn non_json_error_is_unexpected() {
    let (server, client) = setup().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502).set_body_string("<html>bad gateway</html>"))
        .mount(&server)
        .await;
    let e = client
        .project("default")
        .jobs()
        .get(JobId(1))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Unexpected { status: 502, .. }));
    assert!(e.is_transient());
    assert_eq!(diag_code(&e), "MCI-5005");
}

#[tokio::test]
async fn bad_success_body_is_decode_error() {
    let (server, client) = setup().await;
    Mock::given(method("GET"))
        .respond_with(ok(json!({"nope": true})))
        .mount(&server)
        .await;
    let e = client
        .project("default")
        .jobs()
        .get(JobId(1))
        .await
        .unwrap_err();
    assert!(e.is(Code::ClientDecode));
}

#[tokio::test]
async fn connection_refused_is_connect_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let client = Client::new(format!("http://{addr}"), TOKEN).unwrap();
    let e = client.info().await.unwrap_err();
    assert!(matches!(e, Error::Connect(_)), "{e:?}");
    assert!(e.is_transient());
    assert_eq!(diag_code(&e), "MCI-5001");
    assert_eq!(e.help().unwrap().to_string(), Code::ClientConnect.help());
}

#[test]
fn invalid_url_and_missing_env() {
    let e = Client::new("not a url", TOKEN).unwrap_err();
    assert!(e.is(Code::ClientInvalidUrl));
    assert_eq!(diag_code(&Error::MissingEnv("METOR_CI_TOKEN")), "MCI-5008");
}

#[tokio::test]
async fn retry_on_conflict_uses_details_current() {
    let (server, client) = setup().await;
    let v1 = job(42, 1, json!({"state": "pending"}));
    let v2 = job(42, 2, json!({"state": "pending"}));
    let v3 = job(42, 3, json!({"state": "cancelled"}));
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs/42"))
        .respond_with(ok(&v1))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(header("if-match", "\"1\""))
        .respond_with(err(
            Code::VersionConflict,
            json!({"expected": 1, "current": &v2}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(header("if-match", "\"2\""))
        .and(body_partial_json(
            json!({"version": 2, "state": {"state": "cancelled"}}),
        ))
        .respond_with(ok(&v3))
        .expect(1)
        .mount(&server)
        .await;
    let calls = AtomicU32::new(0);
    let out = client
        .project("default")
        .jobs()
        .retry_on_conflict(JobId(42), |j| {
            calls.fetch_add(1, Ordering::Relaxed);
            j.spec.state = JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: Default::default(),
            };
            Ok(Mutate::Write)
        })
        .await
        .unwrap();
    assert_eq!(out, v3);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn retry_on_conflict_refetches_when_current_missing_and_gives_up() {
    let (server, client) = setup().await;
    let v1 = job(42, 1, json!({"state": "pending"}));
    Mock::given(method("GET"))
        .respond_with(ok(&v1))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(err(Code::VersionConflict, json!(null)))
        .expect(20)
        .mount(&server)
        .await;
    let e = client
        .project("default")
        .jobs()
        .retry_on_conflict_from(v1.clone(), |_| Ok(Mutate::Write))
        .await
        .unwrap_err();
    assert!(e.is_conflict());
}

#[tokio::test]
async fn retry_on_conflict_skip_and_abort() {
    let (_server, client) = setup().await;
    let v1 = job(42, 1, json!({"state": "pending"}));
    let out = client
        .project("default")
        .jobs()
        .retry_on_conflict_from(v1.clone(), |_| Ok(Mutate::Skip))
        .await
        .unwrap();
    assert_eq!(out, v1);
    let e = client
        .project("default")
        .jobs()
        .retry_on_conflict_from(v1, |_| Err(Error::Aborted("no".into())))
        .await
        .unwrap_err();
    assert_eq!(diag_code(&e), "MCI-5009");
}

async fn cancel_case(state: serde_json::Value, expect_put: Option<serde_json::Value>) {
    let (server, client) = setup().await;
    let cur = job(42, 5, state);
    Mock::given(method("GET"))
        .and(path("/api/v1/projects/default/jobs/42"))
        .respond_with(ok(&cur))
        .mount(&server)
        .await;
    let put = Mock::given(method("PUT")).and(path("/api/v1/projects/default/jobs/42"));
    match &expect_put {
        Some(s) => {
            put.and(body_partial_json(json!({"state": s})))
                .respond_with(ok(job(42, 6, s.clone())))
                .expect(1)
                .mount(&server)
                .await
        }
        None => put.respond_with(ok(&cur)).expect(0).mount(&server).await,
    }
    let out = client
        .project("default")
        .jobs()
        .cancel(JobId(42))
        .await
        .unwrap();
    assert_eq!(out.version, if expect_put.is_some() { 6 } else { 5 });
}

#[tokio::test]
async fn cancel_picks_form_by_state() {
    cancel_case(
        json!({"state": "pending"}),
        Some(json!({"state": "cancelled"})),
    )
    .await;
    cancel_case(
        json!({"state": "blocked"}),
        Some(json!({"state": "cancelled"})),
    )
    .await;
    cancel_case(
        json!({"state": "running", "runner_id": 7}),
        Some(json!({"state": "cancelling", "runner_id": 7})),
    )
    .await;
    cancel_case(
        json!({"state": "claimed", "runner_id": 9}),
        Some(json!({"state": "cancelling", "runner_id": 9})),
    )
    .await;
    cancel_case(json!({"state": "cancelling", "runner_id": 7}), None).await;
    cancel_case(json!({"state": "succeeded"}), None).await;
}

fn meta() -> BTreeMap<String, serde_json::Value> {
    BTreeMap::from([("os".to_string(), json!("linux"))])
}

#[tokio::test]
async fn register_creates_when_missing() {
    let (server, client) = setup().await;
    let created = runner(3, 1, json!({"os": "linux"}));
    Mock::given(method("GET"))
        .and(path("/api/v1/runners/gpu-box-1"))
        .respond_with(err(Code::NotFound, json!(null)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/runners"))
        .and(body_json(
            json!({"name": "gpu-box-1", "metadata": {"os": "linux"}}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(&created))
        .expect(1)
        .mount(&server)
        .await;
    let out = client
        .runners()
        .register("gpu-box-1", meta())
        .await
        .unwrap();
    assert_eq!(out, created);
}

#[tokio::test]
async fn register_race_refetches_and_replaces_metadata() {
    let (server, client) = setup().await;
    let existing = runner(3, 4, json!({"os": "plan9"}));
    let updated = runner(3, 5, json!({"os": "linux"}));
    Mock::given(method("GET"))
        .and(path("/api/v1/runners/gpu-box-1"))
        .respond_with(err(Code::NotFound, json!(null)))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(err(Code::AlreadyExists, json!({"id": 3})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/runners/gpu-box-1"))
        .respond_with(ok(&existing))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/runners/3"))
        .and(header("if-match", "\"4\""))
        .and(body_partial_json(
            json!({"version": 4, "metadata": {"os": "linux"}}),
        ))
        .respond_with(ok(&updated))
        .expect(1)
        .mount(&server)
        .await;
    let out = client
        .runners()
        .register("gpu-box-1", meta())
        .await
        .unwrap();
    assert_eq!(out, updated);
}

#[tokio::test]
async fn touch_keeps_version_and_adopts_current_once() {
    let (server, client) = setup().await;
    let cached = runner(3, 4, json!({}));
    let current = runner(3, 6, json!({"os": "linux"}));
    Mock::given(method("PUT"))
        .and(path("/api/v1/runners/3"))
        .and(header("if-match", "\"4\""))
        .respond_with(err(
            Code::VersionConflict,
            json!({"expected": 4, "current": &current}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/runners/3"))
        .and(header("if-match", "\"6\""))
        .and(body_partial_json(
            json!({"version": 6, "metadata": {"os": "linux"}}),
        ))
        .respond_with(ok(&current))
        .expect(2)
        .mount(&server)
        .await;
    let out = client.runners().touch(&cached).await.unwrap();
    assert_eq!(out.version, 6);
    let again = client.runners().touch(&out).await.unwrap();
    assert_eq!(again.version, 6);
}

#[tokio::test]
async fn logs_append_and_read() {
    let (server, client) = setup().await;
    let chunks = vec![
        LogChunkIn {
            seq: 0,
            stream: LogStream::System,
            data: "$ make\n".into(),
        },
        LogChunkIn {
            seq: 1,
            stream: LogStream::Stdout,
            data: "ok\n".into(),
        },
    ];
    Mock::given(method("POST"))
        .and(path("/api/v1/jobs/42/tasks/build/logs"))
        .and(body_json(json!({"chunks": &chunks})))
        .respond_with(ok(AppendLogsResponse {
            accepted_through: 1,
        }))
        .expect(1)
        .mount(&server)
        .await;
    let page = LogPage {
        chunks: vec![LogChunk {
            seq: 1,
            stream: LogStream::Stdout,
            data: "ok\n".into(),
            created_at: "2026-11-27T00:00:00Z".parse().unwrap(),
        }],
        next_after: None,
        complete: true,
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/jobs/42/tasks/build/logs"))
        .and(query_param("after", "0"))
        .and(query_param("limit", "10"))
        .respond_with(ok(&page))
        .expect(1)
        .mount(&server)
        .await;
    let logs = client.logs(JobId(42), TaskKey::new("build").unwrap());
    assert_eq!(logs.append(&chunks).await.unwrap().accepted_through, 1);
    let q = LogQuery {
        after: Some(0),
        limit: Some(10),
    };
    assert_eq!(logs.read(&q).await.unwrap(), page);
}

#[tokio::test]
async fn unwatchable_filter_fails_locally() {
    let client = Client::new("http://127.0.0.1:1", TOKEN).unwrap();
    let mut w = client.runners().watch(
        RunnerFilter {
            online: Some(true),
            ..Default::default()
        },
        None,
    );
    let e = w.next().await.unwrap().unwrap_err();
    assert!(e.is(Code::FilterNotWatchable));
    assert!(w.next().await.is_none());
}

#[tokio::test]
async fn submit_tells_created_from_enqueued() {
    use metor_ci_client::CreateJobOutcome;
    use metor_ci_types::api::Enqueued;
    use metor_ci_types::{QueueEntryId, QueueId};

    let (server, client) = setup().await;
    let body: CreateJob = serde_json::from_value(json!({
        "tasks": [{"id": "a", "cmds": ["true"]}],
        "queue": "bench",
    }))
    .unwrap();
    let created = job(42, 1, json!({"state": "pending"}));
    let enqueued = Enqueued {
        queue_id: QueueId(3),
        entry_id: QueueEntryId(90),
        position: 2,
    };
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/default/jobs"))
        .and(body_partial_json(json!({"queue": "bench"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(&created))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/projects/default/jobs"))
        .respond_with(ResponseTemplate::new(202).set_body_json(enqueued))
        .mount(&server)
        .await;
    let first = client
        .project("default")
        .jobs()
        .submit(&body)
        .await
        .unwrap();
    assert_eq!(first, CreateJobOutcome::Created(Box::new(created)));
    let second = client
        .project("default")
        .jobs()
        .submit(&body)
        .await
        .unwrap();
    assert_eq!(second, CreateJobOutcome::Enqueued(enqueued));
}
