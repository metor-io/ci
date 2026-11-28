//! Plan 09 §2: webhook CRUD, secrets, deliveries through `/hooks/{name}`, and their history.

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

/// POSTs `body` to `/hooks/{name}` with `headers`.
async fn hook(server: &TestServer, name: &str, body: &Value, headers: &[(&str, &str)]) -> Resp {
    let raw = serde_json::to_vec(body).unwrap();
    let http = reqwest::Client::new();
    let mut rb = http
        .post(format!("{}/hooks/{name}", server.url))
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

/// A GitHub push webhook gated on pushes to main.
async fn github_hook(server: &TestServer, with_secret: bool) {
    let admin = &server.admin_token;
    let body = json!({
        "name": "gh",
        "job": {
            "name": "build {{ body.ref | replace('refs/heads/', '') }}",
            "tasks": [{"id": "build", "cmds": ["git checkout {{ body.after | sh }}"],
                       "env_vars": {"REF": "{{ body.ref }}"}}]
        },
        "when": "headers['x-github-event'] == 'push' and body.ref == 'refs/heads/main'",
        "verify": {"kind": "github"},
    });
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/webhooks",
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
            "/api/v1/webhooks/gh/secret",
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
        &format!("/api/v1/webhooks/{name}/deliveries"),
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
    let job_id = r.body["job_id"].as_i64().unwrap();
    let delivery = r.body["delivery_id"].as_i64().unwrap();

    let job = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/jobs/{job_id}"),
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
        &format!("/api/v1/jobs?webhook={hook_id}"),
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));

    let ds = deliveries(&server, "gh").await;
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0]["outcome"], json!({"kind": "created"}));
    assert_eq!(ds[0]["job_id"], job_id);
    assert!(ds[0].get("body").is_none(), "lists leave bodies out");
    assert!(
        ds[0]["headers"].get("x-hub-signature-256").is_none(),
        "the verify header isn't stored"
    );
    let one = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/webhooks/gh/deliveries/{delivery}"),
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
        "/api/v1/webhooks/gh/secret",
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
        &format!("/api/v1/webhooks/gh/deliveries/{id}"),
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

    // `when` passes but `body.after` is missing: strict undefined fails the render.
    let r = send(json!({"ref": "refs/heads/main"}), "push").await;
    assert_eq!((r.status, r.code()), (422, "MCI-3017"), "{:?}", r.body);

    // A rendered job that fails validation: a name past 256 characters.
    let long = "x".repeat(300);
    let r = send(
        json!({"ref": "refs/heads/main", "after": "a", "name": long}),
        "push",
    )
    .await;
    assert_eq!(
        r.status, 201,
        "the template doesn't use `name`: {:?}",
        r.body
    );

    let admin = &server.admin_token;
    let put = call(
        &server.url,
        Method::GET,
        "/api/v1/webhooks/gh",
        Some(admin),
        None,
    )
    .await
    .body;
    let mut put = put;
    put["job"]["name"] = json!("{{ body.name }}");
    let r = call(
        &server.url,
        Method::PUT,
        "/api/v1/webhooks/gh",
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
        "/api/v1/queues",
        Some(admin),
        Some(json!({"name": "deploy"})),
    )
    .await;
    let body = json!({
        "name": "gl",
        "job": {"tasks": [{"id": "a", "cmds": ["./deploy.sh {{ body.ref | sh }}"]}], "queue": "deploy"},
        "verify": {"kind": "token", "header": "X-Gitlab-Token"},
        "body_format": "json",
    });
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/webhooks",
        Some(admin),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    call(
        &server.url,
        Method::PUT,
        "/api/v1/webhooks/gl/secret",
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
    let entry = second.body["entry_id"]
        .as_i64()
        .expect("enqueued behind the first");

    // The entry carries the trigger, so the job it pops into will too.
    let q = call(
        &server.url,
        Method::GET,
        "/api/v1/queues/deploy",
        Some(admin),
        None,
    )
    .await
    .body;
    assert_eq!(q["entries"][0]["id"], entry);
    assert_eq!(q["entries"][0]["trigger"]["kind"], "webhook");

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
    assert_eq!(ds[1]["outcome"], json!({"kind": "enqueued"}));
    assert_eq!(ds[1]["entry_id"], entry);
}

#[sqlx::test(migrations = false)]
async fn db_secrets_stay_secret_and_admin_only(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    github_hook(&server, true).await;
    let user = server.mint(Role::User, None);

    let r = call(
        &server.url,
        Method::GET,
        "/api/v1/webhooks/gh",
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
            "/api/v1/webhooks/gh/secret",
            Some(json!({"secret": "x"})),
        ),
        (Method::DELETE, "/api/v1/webhooks/gh/secret", None),
        (Method::DELETE, "/api/v1/webhooks/gh", None),
        (
            Method::POST,
            "/api/v1/webhooks",
            Some(json!({"name": "x", "job": {"tasks": [{"id": "a", "cmds": ["true"]}]}})),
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
        "/api/v1/webhooks/gh/secret",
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
    let bad = json!({"name": "bad", "job": {"tasks": [{"id": "a", "cmds": ["{{ oops"]}]}});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/webhooks",
        Some(admin),
        Some(bad),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1024"), "{:?}", r.body);
    let parent =
        json!({"name": "bad", "job": {"tasks": [{"id": "a", "cmds": ["true"]}], "parent": 1}});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/webhooks",
        Some(admin),
        Some(parent),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1025"), "{:?}", r.body);

    let open =
        json!({"name": "open", "job": {"tasks": [{"id": "a", "cmds": ["echo {{ body }}"]}]}});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/webhooks",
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
        "/api/v1/webhooks/open",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}
