//! Golden fixture checks (plan 02 §10): every fixture round-trips through its typed value, every
//! object fixture is a valid PUT body, and every wire code is registered with its status.

use std::fs;
use std::path::Path;

use chrono::TimeDelta;
use metor_ci_types::api::*;
use metor_ci_types::spec::JobSpec;
use metor_ci_types::validate::validate_job_spec;
use metor_ci_types::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/api");
const TYPED_DIRS: &[&str] = &[
    "objects", "write", "errors", "list", "watch", "logs", "info",
];

/// Minimal bodies that rely on lenient decoding: re-serializing fills in defaults, so they are
/// checked as a subset of the re-serialized value instead of for equality.
const LENIENT: &[&str] = &[
    "write/create_job_min.json",
    "write/put_job_claim_minimal.json",
    "write/create_queue_min.json",
    "write/create_webhook_min.json",
];

/// §4: (code, name, HTTP status).
const SERVER_CODES: &[(&str, &str, u16)] = &[
    ("MCI-2001", "unauthenticated", 401),
    ("MCI-2002", "token_expired", 401),
    ("MCI-2003", "token_scope_invalid", 401),
    ("MCI-2004", "forbidden", 403),
    ("MCI-3001", "bad_request", 400),
    ("MCI-3002", "if_match_mismatch", 400),
    ("MCI-3003", "filter_not_watchable", 400),
    ("MCI-3004", "not_found", 404),
    ("MCI-3005", "version_conflict", 409),
    ("MCI-3006", "already_exists", 409),
    ("MCI-3007", "job_not_terminal", 409),
    ("MCI-3008", "job_has_dependents", 409),
    ("MCI-3009", "runner_busy", 409),
    ("MCI-3010", "log_seq_conflict", 409),
    ("MCI-3011", "log_seq_not_increasing", 400),
    ("MCI-3012", "task_terminal", 409),
    ("MCI-3013", "resync_required", 410),
    ("MCI-3014", "payload_too_large", 413),
    ("MCI-3015", "precondition_required", 428),
    ("MCI-3090", "internal", 500),
    ("MCI-3091", "unavailable", 503),
];

/// §9: client-side codes, never sent over HTTP.
const CLIENT_CODES: &[(&str, &str)] = &[
    ("MCI-5001", "client_connect"),
    ("MCI-5002", "client_timeout"),
    ("MCI-5003", "client_http"),
    ("MCI-5004", "client_ws_closed"),
    ("MCI-5005", "client_unexpected_response"),
    ("MCI-5006", "client_decode"),
    ("MCI-5007", "client_invalid_url"),
    ("MCI-5008", "client_missing_env"),
    ("MCI-5009", "client_aborted"),
    ("MCI-5010", "client_unknown_code"),
];

/// Every typed fixture as `("dir/file.json", parsed)`, sorted.
fn fixtures() -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for dir in TYPED_DIRS {
        for entry in fs::read_dir(Path::new(ROOT).join(dir)).unwrap() {
            let path = entry.unwrap().path();
            assert_eq!(path.extension().unwrap(), "json", "{path:?}");
            let rel = format!("{dir}/{}", path.file_name().unwrap().to_str().unwrap());
            let v = serde_json::from_str(&fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|e| panic!("{rel}: {e}"));
            out.push((rel, v));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn fixture(rel: &str) -> Value {
    fixtures()
        .into_iter()
        .find(|(r, _)| r == rel)
        .unwrap_or_else(|| panic!("no fixture {rel}"))
        .1
}

/// `expected`'s keys all appear in `actual` with equal values; arrays match item by item.
fn is_subset(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|w| is_subset(v, w))),
        (Value::Array(e), Value::Array(a)) => {
            e.len() == a.len() && e.iter().zip(a).all(|(x, y)| is_subset(x, y))
        }
        _ => expected == actual,
    }
}

fn roundtrip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(rel: &str, v: &Value) {
    let typed: T = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{rel}: {e}"));
    let back = serde_json::to_value(&typed).unwrap();
    if LENIENT.contains(&rel) {
        assert!(is_subset(v, &back), "{rel}: not a subset of {back:#}");
        assert_eq!(serde_json::from_value::<T>(back).unwrap(), typed, "{rel}");
    } else {
        assert_eq!(&back, v, "{rel}: re-serialized value differs");
    }
}

fn check_typed(rel: &str, v: &Value) {
    let (dir, file) = rel.split_once('/').unwrap();
    let stem = file.trim_end_matches(".json");
    match (dir, stem) {
        ("objects", "runner") => roundtrip::<Object<Runner>>(rel, v),
        ("objects", "queue") => roundtrip::<Object<Queue>>(rel, v),
        ("objects", "webhook") => roundtrip::<Object<Webhook>>(rel, v),
        ("objects", "identity_provider") => roundtrip::<Object<IdentityProvider>>(rel, v),
        ("objects", "role_binding") => roundtrip::<Object<RoleBinding>>(rel, v),
        ("objects", "spec") => roundtrip::<Object<JobSpec>>(rel, v),
        ("objects", "project") => roundtrip::<Object<Project>>(rel, v),
        ("write", "create_id_token") => roundtrip::<CreateIdToken>(rel, v),
        ("write", "issued_id_token") => roundtrip::<IssuedIdToken>(rel, v),
        ("list", "id_tokens") => roundtrip::<IdTokenList>(rel, v),
        ("info", "openid_configuration") => {
            roundtrip::<metor_ci_types::id_token::OidcDiscovery>(rel, v);
            let want = serde_json::to_value(metor_ci_types::id_token::OidcDiscovery::new(
                "https://ci.example.com",
            ));
            assert_eq!(&want.unwrap(), v, "{rel}: OidcDiscovery::new drifted");
        }
        ("info", "jwks") => roundtrip::<metor_ci_types::id_token::Jwks>(rel, v),
        ("info", "id_token_claims") => roundtrip::<metor_ci_types::id_token::IdTokenClaims>(rel, v),
        ("objects", s) if s.starts_with("artifact_") => roundtrip::<Object<Artifact>>(rel, v),
        ("write", s) if s.starts_with("create_artifact_") => roundtrip::<CreateArtifact>(rel, v),
        ("write", "run_action") => roundtrip::<RunAction>(rel, v),
        ("write", "answer_gate") => roundtrip::<AnswerGate>(rel, v),
        ("write", "gate_answered") => roundtrip::<GateAnswered>(rel, v),
        ("write", "preview") => roundtrip::<Preview>(rel, v),
        ("write", "action_run") => roundtrip::<ActionRun>(rel, v),
        ("write", "upload_url") => roundtrip::<UploadUrl>(rel, v),
        ("write", "download_link") => roundtrip::<DownloadLink>(rel, v),
        ("list", "artifacts_page") => roundtrip::<ListResponse<Object<Artifact>>>(rel, v),
        ("write", "create_identity_provider") => roundtrip::<CreateIdentityProvider>(rel, v),
        ("write", "create_role_binding") => roundtrip::<CreateRoleBinding>(rel, v),
        ("list", "sessions_page") => roundtrip::<SessionList>(rel, v),
        ("list", "login_attempts_page") => roundtrip::<LoginAttemptList>(rel, v),
        ("info", "auth_providers") => roundtrip::<AuthProviders>(rel, v),
        ("info", "caller_session") => roundtrip::<CallerInfo>(rel, v),
        ("objects", s) if s.starts_with("job_") => roundtrip::<Object<Job>>(rel, v),
        ("write", s) if s.starts_with("create_job_") => roundtrip::<CreateJob>(rel, v),
        ("write", "create_runner") => roundtrip::<CreateRunner>(rel, v),
        ("write", s) if s.starts_with("create_queue") => roundtrip::<CreateQueue>(rel, v),
        ("write", "enqueued") => roundtrip::<Enqueued>(rel, v),
        ("write", s) if s.starts_with("create_webhook") => roundtrip::<CreateWebhook>(rel, v),
        ("write", "set_secret") => roundtrip::<SetSecret>(rel, v),
        ("write", s) if s.starts_with("hook_response") => roundtrip::<HookResponse>(rel, v),
        ("list", "deliveries_page") => roundtrip::<DeliveryList>(rel, v),
        ("list", "delivery") => roundtrip::<Delivery>(rel, v),
        ("write", s) if s.starts_with("put_job_") => roundtrip::<Put<Job>>(rel, v),
        ("errors", _) => roundtrip::<ApiError>(rel, v),
        ("list", "jobs_page") => roundtrip::<ListResponse<Object<Job>>>(rel, v),
        ("list", "job_family") => roundtrip::<JobFamily>(rel, v),
        ("watch", s) if s.ends_with("_runner") => roundtrip::<WatchFrame<Runner>>(rel, v),
        ("watch", _) => roundtrip::<WatchFrame<Job>>(rel, v),
        ("info", "server_info") => roundtrip::<ServerInfo>(rel, v),
        ("logs", "append_request") => roundtrip::<AppendLogs>(rel, v),
        ("logs", "append_response") => roundtrip::<AppendLogsResponse>(rel, v),
        ("logs", "page") => roundtrip::<LogPage>(rel, v),
        ("logs", s) if s.starts_with("frame_") => roundtrip::<LogFrame>(rel, v),
        _ => panic!("{rel}: no type mapped; add it to check_typed"),
    }
}

#[test]
fn every_fixture_roundtrips() {
    let all = fixtures();
    assert!(all.len() >= 40, "only {} fixtures", all.len());
    for (rel, v) in &all {
        check_typed(rel, v);
    }
}

fn put_matches_object<T: Spec>(rel: &str, v: &Value) {
    let obj: Object<T> = serde_json::from_value(v.clone()).unwrap();
    let put: Put<T> = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{rel}: {e}"));
    assert_eq!(put, Put::from(&obj), "{rel}");
}

#[test]
fn every_object_fixture_parses_as_put() {
    for (rel, v) in fixtures().iter().filter(|(r, _)| r.starts_with("objects/")) {
        if rel.ends_with("runner.json") {
            put_matches_object::<Runner>(rel, v);
        } else if rel.ends_with("queue.json") {
            put_matches_object::<Queue>(rel, v);
        } else if rel.ends_with("webhook.json") {
            put_matches_object::<Webhook>(rel, v);
        } else if rel.ends_with("identity_provider.json") {
            put_matches_object::<IdentityProvider>(rel, v);
        } else if rel.ends_with("role_binding.json") {
            put_matches_object::<RoleBinding>(rel, v);
        } else if rel.contains("/artifact_") {
            put_matches_object::<Artifact>(rel, v);
        } else if rel.ends_with("/spec.json") {
            put_matches_object::<JobSpec>(rel, v);
        } else if rel.ends_with("/project.json") {
            put_matches_object::<Project>(rel, v);
        } else {
            put_matches_object::<Job>(rel, v);
        }
    }
}

/// Every job fixture's `derived` is what the server would compute, and pages and conflicts are
/// internally consistent.
#[test]
fn job_fixtures_are_consistent() {
    let ctx = DeriveCtx {
        now: "2026-11-26T22:05:00Z".parse().unwrap(),
        runner_stale_after: TimeDelta::seconds(90),
    };
    let mut jobs: Vec<Object<Job>> = Vec::new();
    for (rel, v) in fixtures() {
        if rel.starts_with("objects/job_") {
            jobs.push(serde_json::from_value(v).unwrap());
        }
    }
    let page: ListResponse<Object<Job>> =
        serde_json::from_value(fixture("list/jobs_page.json")).unwrap();
    let conflict: ApiError =
        serde_json::from_value(fixture("errors/version_conflict.json")).unwrap();
    let current: Object<Job> =
        serde_json::from_value(conflict.details["current"].clone()).expect("current is a job");
    jobs.extend(page.items.iter().cloned());
    jobs.push(current.clone());
    for j in &jobs {
        assert_eq!(
            j.derived,
            j.spec.derive(&ctx),
            "job {} v{}",
            j.id,
            j.version
        );
        assert!(j.created_at <= j.updated_at, "job {}", j.id);
        assert!(j.version <= page.as_of || !page.items.contains(j));
    }
    assert_eq!(conflict.details["expected"], 1031);
    assert!(current.version > 1031);
    // Desc page: ids decrease and next_after is the last id.
    assert!(page.items.iter().all(|o| o.version <= page.as_of));
    let ids: Vec<i64> = page.items.iter().map(|o| o.id.0).collect();
    assert!(ids.windows(2).all(|w| w[0] > w[1]));
    assert_eq!(page.next_after, ids.last().copied());
}

#[test]
fn wire_codes_are_registered_with_their_status() {
    for (id, name, status) in SERVER_CODES {
        let code = Code::parse(id).unwrap_or_else(|| panic!("{id} not registered"));
        assert_ne!(code, Code::Unknown);
        assert_eq!(code.name(), *name, "{id}");
        assert_eq!(code.http_status_opt(), Some(*status), "{id}");
    }
    for (id, name) in CLIENT_CODES {
        let code = Code::parse(id).unwrap_or_else(|| panic!("{id} not registered"));
        assert_eq!(code.name(), *name, "{id}");
        assert_eq!(code.http_status_opt(), None, "{id} is client-side");
    }
}

#[test]
fn error_fixtures_cover_section_4() {
    let errors: Vec<(String, Value)> = fixtures()
        .into_iter()
        .filter(|(r, _)| r.starts_with("errors/"))
        .collect();
    for (rel, v) in &errors {
        let e: ApiError = serde_json::from_value(v.clone()).unwrap();
        assert_ne!(e.code, Code::Unknown, "{rel}");
        assert_eq!(e.name, e.code.name(), "{rel}");
        if let Some(vs) = e.details.get("violations") {
            for viol in vs.as_array().unwrap() {
                let c = Code::parse(viol["code"].as_str().unwrap()).unwrap();
                assert_eq!(viol["name"], c.name(), "{rel}");
            }
        } else {
            assert_eq!(
                rel,
                &format!("errors/{}.json", e.name),
                "file named after the code"
            );
        }
    }
    for (id, name, _) in SERVER_CODES {
        let has = errors.iter().any(|(_, v)| v["code"] == *id);
        assert!(has, "no errors/ fixture for {id} {name}");
    }
}

/// The validation fixture is exactly what plan 01's validator + `from_validation` produce.
#[test]
fn validation_fixture_matches_validator_output() {
    let body: CreateJob = serde_json::from_value(serde_json::json!({
        "tasks": [
            {"id": "build", "cmds": ["make"], "depends_on": ["test"]},
            {"id": "test", "cmds": [], "depends_on": ["build"]}
        ]
    }))
    .unwrap();
    let (name, job) = body.into_parts();
    let err = validate_job_spec(&name, &job).unwrap_err();
    let wire = serde_json::to_value(ApiError::from(&err)).unwrap();
    assert_eq!(wire, fixture("errors/validation_two_violations.json"));
    assert_eq!(err.http_status(), 422);
}

#[cfg(feature = "fixtures")]
#[test]
fn fixtures_feature_exports_every_file() {
    use metor_ci_types::api::fixtures;
    let on_disk = fixtures();
    let exported: Vec<&str> = fixtures::ALL.iter().map(|(r, _)| *r).collect();
    for (rel, v) in &on_disk {
        let (_, src) = fixtures::ALL
            .iter()
            .find(|(r, _)| r == rel)
            .unwrap_or_else(|| panic!("{rel} missing from fixtures::ALL"));
        assert_eq!(&serde_json::from_str::<Value>(src).unwrap(), v);
    }
    assert_eq!(exported.len(), on_disk.len());

    let mut scenarios: Vec<String> = fs::read_dir(Path::new(ROOT).join("exchanges"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    scenarios.sort();
    let exported: Vec<&str> = fixtures::EXCHANGES.iter().map(|(r, _)| *r).collect();
    let want: Vec<String> = scenarios.iter().map(|n| format!("exchanges/{n}")).collect();
    assert_eq!(exported, want);
}
