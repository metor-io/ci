//! Plan 09 §2 and plan 14 §4: webhook CRUD, secrets, deliveries through `/hooks/default/{name}` that
//! run a spec (D132), and their history.

mod common;

use std::time::Duration;

use common::*;
use hmac::{Hmac, Mac};
use metor_ci_auth::Role;
use metor_ci_server::tasks::prune::prune_deliveries;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::PgPool;

const SECRET: &str = "It's a Secret to Everybody";

fn sign(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// POSTs `body` to `/hooks/default/{name}` with `headers`.
async fn hook(server: &TestServer, name: &str, body: &Value, headers: &[(&str, &str)]) -> Resp {
    let raw = serde_json::to_vec(body).unwrap();
    let http = reqwest::Client::new();
    let mut rb = http
        .post(format!("{}/hooks/default/{name}", server.url))
        .header("content-type", "application/json")
        .body(raw);
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let resp = rb.send().await.unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let text = resp.text().await.unwrap();
    Resp {
        status,
        headers,
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
    }
}

/// Creates spec `name` from `program`.
async fn spec(server: &TestServer, name: &str, program: &str) {
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        Some(&server.admin_token),
        Some(json!({"name": name, "program": program})),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
}

/// Builds a commit; `name` overrides the job's name.
const BUILD: &str = r#"
def main(ref = string(None), sha = string(None), name = string("")):
    return job(
        name or "build " + ref.removeprefix("refs/heads/"),
        [task("build", "git checkout " + shell_quote(sha), env = {"REF": ref})],
    )
"#;

/// A GitHub push webhook gated on pushes to main, running the `build` spec.
async fn github_hook(server: &TestServer, with_secret: bool) {
    let admin = &server.admin_token;
    spec(server, "build", BUILD).await;
    let body = json!({
        "name": "gh",
        "spec": "build",
        "args": "{'ref': body.ref, 'sha': body.after}",
        "when": "headers['x-github-event'] == 'push' and body.ref == 'refs/heads/main'",
        "verify": {"kind": "github"},
    });
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/webhooks",
        Some(admin),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.body["derived"]["secret_set"], false);
    if with_secret {
        let r = call(
            &server.url,
            Method::PUT,
            "/api/v1/projects/default/webhooks/gh/secret",
            Some(admin),
            Some(json!({"secret": SECRET})),
        )
        .await;
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["derived"]["secret_set"], true);
        assert!(r.body["secret_set_at"].is_string());
    }
}

async fn deliveries(server: &TestServer, name: &str) -> Vec<Value> {
    let r = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/webhooks/{name}/deliveries"),
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    r.body["items"].as_array().cloned().unwrap_or_default()
}

fn push(r#ref: &str) -> Value {
    json!({"ref": r#ref, "after": "abc123"})
}

#[sqlx::test(migrations = false)]
async fn db_github_push_creates_a_job(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    github_hook(&server, true).await;
    let body = push("refs/heads/main");
    let sig = sign(&serde_json::to_vec(&body).unwrap());
    let r = hook(
        &server,
        "gh",
        &body,
        &[("x-hub-signature-256", &sig), ("x-github-event", "push")],
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.body["run"], 1);
    let job_id = r.body["job_id"].as_i64().unwrap();
    let delivery = r.body["delivery_id"].as_i64().unwrap();

    let job = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs/{job_id}"),
        Some(&server.admin_token),
        None,
    )
    .await
    .body;
    assert_eq!(job["name"], "build main");
    assert_eq!(job["tasks"][0]["cmds"][0], "git checkout 'abc123'");
    assert_eq!(job["tasks"][0]["env_vars"]["REF"], "refs/heads/main");
    assert_eq!(job["parent"], Value::Null);
    let hook_id = job["trigger"]["webhook_id"].as_i64().unwrap();
    assert_eq!(
        job["trigger"],
        json!({"kind": "webhook", "webhook_id": hook_id, "delivery_id": delivery})
    );

    let listed = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs?webhook={hook_id}"),
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));

    let ds = deliveries(&server, "gh").await;
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0]["outcome"], json!({"kind": "created"}));
    assert_eq!(ds[0]["job_id"], job_id);
    assert_eq!(ds[0]["run"], 1);
    assert!(ds[0].get("body").is_none(), "lists leave bodies out");
    assert!(
        ds[0]["headers"].get("x-hub-signature-256").is_none(),
        "the verify header isn't stored"
    );
    let one = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/webhooks/gh/deliveries/{delivery}"),
        Some(&server.admin_token),
        None,
    )
    .await;
    let stored: Value = serde_json::from_str(one.body["body"].as_str().unwrap()).unwrap();
    assert_eq!(stored, body);
}

#[sqlx::test(migrations = false)]
async fn db_rejections_are_recorded_without_bodies(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    github_hook(&server, false).await;
    let body = push("refs/heads/main");
    let sig = sign(&serde_json::to_vec(&body).unwrap());

    // A verify mode without a secret rejects everything.
    let r = hook(&server, "gh", &body, &[("x-hub-signature-256", &sig)]).await;
    assert_eq!((r.status, r.code()), (401, "MCI-2010"), "{:?}", r.body);

    call(
        &server.url,
        Method::PUT,
        "/api/v1/projects/default/webhooks/gh/secret",
        Some(&server.admin_token),
        Some(json!({"secret": SECRET})),
    )
    .await;
    let r = hook(
        &server,
        "gh",
        &body,
        &[("x-hub-signature-256", "sha256=00ff")],
    )
    .await;
    assert_eq!((r.status, r.code()), (401, "MCI-2009"));
    let r = hook(&server, "gh", &body, &[]).await;
    assert_eq!(
        (r.status, r.code()),
        (401, "MCI-2009"),
        "no signature at all"
    );

    let ds = deliveries(&server, "gh").await;
    let codes: Vec<&Value> = ds.iter().map(|d| &d["outcome"]["code"]).collect();
    assert_eq!(codes, ["MCI-2009", "MCI-2009", "MCI-2010"]);
    let id = ds[0]["id"].as_i64().unwrap();
    let one = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/webhooks/gh/deliveries/{id}"),
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(one.status, 200);
    assert!(
        one.body.get("body").is_none(),
        "rejected deliveries keep no body"
    );

    // Unknown names are 404 and leave no trace.
    let r = hook(&server, "nope", &body, &[]).await;
    assert_eq!((r.status, r.code()), (404, "MCI-3004"));
}

#[sqlx::test(migrations = false)]
async fn db_when_render_and_validation_outcomes(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    github_hook(&server, true).await;
    let send = |body: Value, event: &'static str| {
        let server = &server;
        async move {
            let sig = sign(&serde_json::to_vec(&body).unwrap());
            hook(
                server,
                "gh",
                &body,
                &[("x-hub-signature-256", &sig), ("x-github-event", event)],
            )
            .await
        }
    };

    let r = send(json!({"zen": "hi"}), "ping").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["skipped"], true);
    assert!(r.body.get("job_id").is_none());

    // `when` passes but `body.after` is missing: a missing field fails `args`.
    let r = send(json!({"ref": "refs/heads/main"}), "push").await;
    assert_eq!((r.status, r.code()), (422, "MCI-3017"), "{:?}", r.body);

    // A job that fails validation: a name past 256 characters, once `args` passes it on.
    let long = "x".repeat(300);
    let r = send(
        json!({"ref": "refs/heads/main", "after": "a", "name": long}),
        "push",
    )
    .await;
    assert_eq!(r.status, 201, "`args` doesn't pass `name`: {:?}", r.body);

    let admin = &server.admin_token;
    let put = call(
        &server.url,
        Method::GET,
        "/api/v1/projects/default/webhooks/gh",
        Some(admin),
        None,
    )
    .await
    .body;
    let mut put = put;
    put["args"] = json!("{'ref': body.ref, 'sha': body.after, 'name': body.name}");
    let r = call(
        &server.url,
        Method::PUT,
        "/api/v1/projects/default/webhooks/gh",
        Some(admin),
        Some(put),
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    let r = send(
        json!({"ref": "refs/heads/main", "after": "a", "name": long}),
        "push",
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1010"), "{:?}", r.body);

    let kinds: Vec<String> = deliveries(&server, "gh")
        .await
        .iter()
        .map(|d| d["outcome"]["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["invalid", "created", "render_failed", "skipped"]);
}

#[sqlx::test(migrations = false)]
async fn db_gitlab_token_into_a_queue(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = &server.admin_token;
    call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/queues",
        Some(admin),
        Some(json!({"name": "deploy"})),
    )
    .await;
    spec(
        &server,
        "deploy",
        "def main(ref = string(None)):\n    \
         return job('deploy', [task('a', './deploy.sh ' + shell_quote(ref))], queue = 'deploy')",
    )
    .await;
    let body = json!({
        "name": "gl",
        "spec": "deploy",
        "args": "{'ref': body.ref}",
        "verify": {"kind": "token", "header": "X-Gitlab-Token"},
        "body_format": "json",
    });
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/webhooks",
        Some(admin),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    call(
        &server.url,
        Method::PUT,
        "/api/v1/projects/default/webhooks/gl/secret",
        Some(admin),
        Some(json!({"secret": "s3cret"})),
    )
    .await;

    let ok = [("x-gitlab-token", "s3cret")];
    let first = hook(&server, "gl", &json!({"ref": "v1"}), &ok).await;
    assert_eq!(first.status, 201, "{:?}", first.body);
    assert!(first.body["job_id"].is_i64());
    let second = hook(&server, "gl", &json!({"ref": "v2"}), &ok).await;
    assert_eq!(second.status, 201, "{:?}", second.body);
    assert_eq!(second.body["run"], 2);
    assert!(
        second.body.get("job_id").is_none(),
        "its job waits in the queue"
    );

    // The entry carries the trigger and the run, so the job it pops into will too.
    let q = call(
        &server.url,
        Method::GET,
        "/api/v1/projects/default/queues/deploy",
        Some(admin),
        None,
    )
    .await
    .body;
    assert_eq!(q["entries"][0]["trigger"]["kind"], "webhook");
    assert_eq!(q["entries"][0]["spec_run"]["number"], 2);

    let wrong = hook(
        &server,
        "gl",
        &json!({"ref": "v3"}),
        &[("x-gitlab-token", "nope")],
    )
    .await;
    assert_eq!((wrong.status, wrong.code()), (401, "MCI-2009"));
    let ds = deliveries(&server, "gl").await;
    assert!(
        ds.iter()
            .all(|d| d["headers"].get("x-gitlab-token").is_none())
    );
    assert_eq!(ds[1]["outcome"], json!({"kind": "created"}));
    assert_eq!(ds[1]["run"], 2);
}

#[sqlx::test(migrations = false)]
async fn db_secrets_stay_secret_and_admin_only(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    github_hook(&server, true).await;
    let user = server.mint(Role::User, None);

    let r = call(
        &server.url,
        Method::GET,
        "/api/v1/projects/default/webhooks/gh",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(!r.body.to_string().contains(SECRET));
    let leaked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE payload::text LIKE '%' || $1 || '%'")
            .bind(SECRET)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(leaked, 0, "the secret never reaches an event");

    for (method, path, body) in [
        (
            Method::PUT,
            "/api/v1/projects/default/webhooks/gh/secret",
            Some(json!({"secret": "x"})),
        ),
        (
            Method::DELETE,
            "/api/v1/projects/default/webhooks/gh/secret",
            None,
        ),
        (Method::DELETE, "/api/v1/projects/default/webhooks/gh", None),
        (
            Method::POST,
            "/api/v1/projects/default/webhooks",
            Some(json!({"name": "x", "spec": "build"})),
        ),
    ] {
        let r = call(&server.url, method, path, Some(&user), body).await;
        assert_eq!((r.status, r.code()), (403, "MCI-2004"), "{path}");
    }
    assert_eq!(
        deliveries(&server, "gh").await.len(),
        0,
        "users may read deliveries"
    );

    let cleared = call(
        &server.url,
        Method::DELETE,
        "/api/v1/projects/default/webhooks/gh/secret",
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(cleared.body["secret_set_at"], Value::Null);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_secrets")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[sqlx::test(migrations = false)]
async fn db_bad_templates_and_cleanup(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    let admin = &server.admin_token;
    spec(
        &server,
        "echo",
        "def main(msg = string('')):\n    return job('echo', [task('a', 'echo ' + shell_quote(msg))])",
    )
    .await;
    let bad = json!({"name": "bad", "spec": "echo", "when": "body.ref =="});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/webhooks",
        Some(admin),
        Some(bad),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1024"), "{:?}", r.body);
    let missing = json!({"name": "bad", "spec": "nope"});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/webhooks",
        Some(admin),
        Some(missing),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1034"), "{:?}", r.body);

    let open = json!({"name": "open", "spec": "echo", "args": "{'msg': str(body)}"});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/webhooks",
        Some(admin),
        Some(open),
    )
    .await;
    assert_eq!(r.status, 201);
    let r = hook(&server, "open", &json!("hi"), &[]).await;
    assert_eq!(r.status, 201, "verify none accepts anyone: {:?}", r.body);

    // Pruning removes old deliveries; deleting the webhook removes the rest.
    assert_eq!(
        prune_deliveries(&pool, Duration::from_secs(3600))
            .await
            .unwrap(),
        0
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        prune_deliveries(&pool, Duration::from_secs(1))
            .await
            .unwrap(),
        1
    );
    hook(&server, "open", &json!("again"), &[]).await;
    let r = call(
        &server.url,
        Method::DELETE,
        "/api/v1/projects/default/job_specs/echo",
        Some(admin),
        None,
    )
    .await;
    assert_eq!((r.status, r.code()), (409, "MCI-3025"), "{:?}", r.body);
    let r = call(
        &server.url,
        Method::DELETE,
        "/api/v1/projects/default/webhooks/open",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    // With no webhook running it any more, the spec can go.
    let r = call(
        &server.url,
        Method::DELETE,
        "/api/v1/projects/default/job_specs/echo",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{:?}", r.body);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}
