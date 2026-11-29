//! Plays plan 02's exchange scenarios against a real server, one fresh database each.

use std::collections::BTreeMap;

use metor_ci_auth::Role;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::api::fixtures::exchange::{Captures, load};
use metor_ci_types::api::fixtures::exchanges as ex;
use serde_json::Value;
use sqlx::PgPool;

async fn play(pool: PgPool, scenario: &str) {
    let server = spawn_test_server(pool).await;
    let http = reqwest::Client::new();
    let mut tokens: BTreeMap<String, String> = BTreeMap::new();
    let mut caps = Captures::new();
    for (i, step) in load(scenario).expect("scenario parses").iter().enumerate() {
        let note = step.note.clone().unwrap_or_default();
        let req = step
            .request
            .resolve(&caps, |spec| token(&server, &mut tokens, spec))
            .unwrap_or_else(|e| panic!("step {i} ({note}): {e}"));
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).expect("method");
        let mut rb = http.request(method, format!("{}{}", server.url, req.path));
        for (k, v) in &req.headers {
            rb = rb.header(k, v);
        }
        if let Some(body) = &req.body {
            rb = rb.json(body);
        }
        let resp = rb.send().await.expect("send");
        let status = resp.status().as_u16();
        let headers: BTreeMap<String, String> = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_lowercase(),
                    v.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        let text = resp.text().await.expect("body");
        let body: Value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).expect("json body")
        };
        step.response
            .check(status, &headers, &body, &mut caps)
            .unwrap_or_else(|e| panic!("step {i} ({note}): {e}"));
    }
}

fn token(server: &TestServer, cache: &mut BTreeMap<String, String>, spec: &str) -> String {
    cache
        .entry(spec.to_string())
        .or_insert_with(|| {
            let tok = match spec.split_once(':') {
                Some(("runner", name)) => server.mint(Role::Runner, Some(name)),
                _ if spec == "admin" => server.admin_token.clone(),
                _ if spec == "user" => server.mint(Role::User, None),
                _ => panic!("unknown token spec {spec}"),
            };
            format!("Bearer {tok}")
        })
        .clone()
}

macro_rules! scenarios {
    ($($name:ident => $konst:ident),* $(,)?) => {$(
        #[sqlx::test(migrations = false)]
        async fn $name(pool: PgPool) {
            play(pool, ex::$konst).await;
        }
    )*};
}

scenarios! {
    db_x01_create_get => CREATE_GET,
    db_x02_claim_race => CLAIM_RACE,
    db_x03_immutable_field => IMMUTABLE_FIELD,
    db_x04_illegal_task_transition => ILLEGAL_TASK_TRANSITION,
    db_x05_runner_error => RUNNER_ERROR,
    db_x06_abandon => ABANDON,
    db_x07_duplicate_runner => DUPLICATE_RUNNER,
    db_x08_touch => TOUCH,
    db_x09_delete_blocked => DELETE_BLOCKED,
    db_x10_logs => LOGS,
    db_x11_paging => PAGING,
    db_x12_put_without_version => PUT_WITHOUT_VERSION,
    db_x13_queue => QUEUE,
    db_x14_access => ACCESS,
}
