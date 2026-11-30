//! Plan 10 §4: the sign-in flow end to end against [`MockIdp`], for generic OIDC, Entra (with
//! group overage) and GitHub.

mod common;

use std::collections::HashMap;

use common::*;
use metor_ci_server::testing::{MockIdp, TestServer, spawn_test_server};
use reqwest::Method;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use sqlx::PgPool;

const TENANT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .unwrap()
}

async fn location_with_cookie(url: &str, cookie: Option<&str>) -> (u16, String, Option<String>) {
    let mut req = http().get(url);
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    let r = req.send().await.unwrap();
    let loc = r
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let set_cookie = r
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::to_owned);
    (r.status().as_u16(), loc, set_cookie)
}

async fn location(url: &str) -> (u16, String) {
    let (status, loc, _) = location_with_cookie(url, None).await;
    (status, loc)
}

/// The fragment of `url` as pairs.
fn fragment(url: &str) -> HashMap<String, String> {
    let f = url.split_once('#').map(|(_, f)| f).unwrap_or_default();
    form_urlencoded::parse(f.as_bytes()).into_owned().collect()
}

/// Follows login → provider → callback and returns where the server finally sends the browser.
async fn sign_in(server: &TestServer, provider: &str, return_to: &str) -> String {
    let start = format!(
        "{}/auth/{provider}/login?return_to={}",
        server.url,
        form_urlencoded::byte_serialize(return_to.as_bytes()).collect::<String>()
    );
    let (status, to_idp, cookie) = location_with_cookie(&start, None).await;
    assert_eq!(status, 303, "{to_idp}");
    if to_idp.starts_with(return_to) {
        return to_idp;
    }
    let (_, callback) = location(&to_idp).await;
    assert!(callback.contains("/callback?"), "{callback}");
    let (status, done, _) = location_with_cookie(&callback, cookie.as_deref()).await;
    assert_eq!(status, 303, "{done}");
    done
}

async fn admin(server: &TestServer, method: Method, path: &str, body: Option<Value>) -> Resp {
    call(&server.url, method, path, Some(&server.admin_token), body).await
}

async fn provider(server: &TestServer, body: Value) {
    let r = admin(
        server,
        Method::POST,
        "/api/v1/identity_providers",
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let path = format!(
        "/api/v1/identity_providers/{}/secret",
        body["name"].as_str().unwrap()
    );
    let r = admin(
        server,
        Method::PUT,
        &path,
        Some(json!({"secret": "client-secret"})),
    )
    .await;
    assert_eq!(r.status, 200);
}

async fn binding(server: &TestServer, name: &str, provider: &str, subject: Value, grant: Value) {
    let r = admin(
        server,
        Method::POST,
        "/api/v1/role_bindings",
        Some(json!({"name": name, "provider": provider, "subject": subject, "grant": grant})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
}

async fn caller(server: &TestServer, token: &str) -> Value {
    call(&server.url, Method::GET, "/api/v1/info", Some(token), None)
        .await
        .body["caller"]
        .clone()
}

#[sqlx::test]
async fn oidc_sign_in_maps_groups_to_a_session(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let idp = MockIdp::start().await;
    provider(
        &server,
        json!({"name": "corp", "kind": "oidc", "issuer": idp.url, "display_name": "Corp",
               "client_id": "metor", "groups_claim": "groups"}),
    )
    .await;
    idp.set_claims(
        json!({"sub": "u-1", "name": "Ada", "email": "ada@example.com",
                          "email_verified": true, "groups": ["ci-admins", "staff"]}),
    );

    // Nobody is bound yet: refused, and the attempt is kept for an admin.
    let done = sign_in(&server, "corp", "/login").await;
    assert!(done.starts_with("/login#"), "{done}");
    assert_eq!(fragment(&done)["error"], "MCI-2015");
    let r = admin(
        &server,
        Method::GET,
        "/api/v1/identity_providers/corp/attempts",
        None,
    )
    .await;
    let a = &r.body["items"][0];
    assert_eq!(a["outcome"]["kind"], "no_access");
    assert_eq!(a["subject"], "u-1");
    assert_eq!(a["groups"], json!(["ci-admins", "staff"]));

    // A group binding grants admin.
    binding(
        &server,
        "admins",
        "corp",
        json!({"kind": "group", "id": "ci-admins"}),
        json!({"role": "admin"}),
    )
    .await;
    let done = sign_in(&server, "corp", "/login").await;
    let token = fragment(&done)["token"].clone();
    let me = caller(&server, &token).await;
    assert_eq!(me["role"], "session");
    assert_eq!(me["subject"], "u-1");
    assert_eq!(me["grant"]["role"], "admin");
    let r = admin(
        &server,
        Method::GET,
        "/api/v1/identity_providers/corp/attempts",
        None,
    )
    .await;
    assert_eq!(r.body["items"][0]["outcome"]["kind"], "signed_in");
    assert!(r.body["items"][0]["session_id"].is_i64());

    // The CLI's loopback return_to gets the token too.
    let done = sign_in(&server, "corp", "http://127.0.0.1:55555/done").await;
    assert!(
        done.starts_with("http://127.0.0.1:55555/done#token="),
        "{done}"
    );
}

#[sqlx::test]
async fn emails_count_only_when_verified(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let idp = MockIdp::start().await;
    provider(
        &server,
        json!({"name": "corp", "kind": "oidc", "issuer": idp.url, "display_name": "Corp",
               "client_id": "metor"}),
    )
    .await;
    binding(
        &server,
        "ada",
        "corp",
        json!({"kind": "email", "email": "ada@example.com"}),
        json!({"role": "user"}),
    )
    .await;
    idp.set_claims(json!({"sub": "u-1", "email": "ada@example.com", "email_verified": false}));
    let done = sign_in(&server, "corp", "/login").await;
    assert_eq!(fragment(&done)["error"], "MCI-2015");
    idp.set_claims(json!({"sub": "u-1", "email": "Ada@Example.com", "email_verified": true}));
    let done = sign_in(&server, "corp", "/login").await;
    assert!(fragment(&done).contains_key("token"), "{done}");
}

#[sqlx::test]
async fn entra_checks_the_tenant_and_reads_overage_from_graph(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let idp = MockIdp::start().await;
    provider(
        &server,
        json!({"name": "entra", "kind": "entra", "tenant": TENANT, "authority": idp.url,
               "graph_url": idp.url, "display_name": "Entra", "client_id": "metor"}),
    )
    .await;
    binding(
        &server,
        "platform",
        "entra",
        json!({"kind": "group", "id": "g-platform"}),
        json!({"role": "user"}),
    )
    .await;

    // Another tenant's token is refused.
    idp.set_claims(
        json!({"sub": "pairwise", "oid": "o-1", "tid": "other", "groups": ["g-platform"]}),
    );
    let done = sign_in(&server, "entra", "/login").await;
    assert_eq!(fragment(&done)["error"], "MCI-2014");

    // Overage: the groups come from Graph, and the subject is `oid`.
    idp.set_claims(
        json!({"sub": "pairwise", "oid": "o-1", "tid": TENANT, "name": "Ada",
                          "_claim_names": {"groups": "src1"}}),
    );
    idp.set_graph_groups(&["g-platform"]);
    let done = sign_in(&server, "entra", "/login").await;
    let token = fragment(&done)["token"].clone();
    let me = caller(&server, &token).await;
    assert_eq!(
        (me["subject"].as_str(), me["name"].as_str()),
        (Some("o-1"), Some("Ada"))
    );
}

#[sqlx::test]
async fn github_teams_and_default_grants(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let idp = MockIdp::start().await;
    provider(
        &server,
        json!({"name": "github", "kind": "github", "api_url": format!("{}/api/v3", idp.url),
               "display_name": "GitHub", "client_id": "Ov23li",
               "default_grant": {"rights": [{"op": "read", "resource": "job"}]}}),
    )
    .await;
    binding(
        &server,
        "core",
        "github",
        json!({"kind": "group", "id": "metor-io/core"}),
        json!({"rights": [{"op": "update", "resource": "queue", "name": "bench-*"}]}),
    )
    .await;

    let done = sign_in(&server, "github", "/login").await;
    let token = fragment(&done)["token"].clone();
    let me = caller(&server, &token).await;
    assert_eq!(me["subject"], "583231");
    assert_eq!(me["grant"]["role"], Value::Null);
    let rights = me["grant"]["rights"].as_array().unwrap();
    assert_eq!(rights.len(), 2, "{rights:?}");

    // Someone outside the team gets only the default grant.
    idp.set_github(json!({"id": 7, "login": "grace"}), json!([]), json!([]));
    let done = sign_in(&server, "github", "/login").await;
    let me = caller(&server, &fragment(&done)["token"]).await;
    assert_eq!(me["name"], "grace");
    assert_eq!(
        me["grant"]["rights"],
        json!([{"op": "read", "resource": "job", "name": null}])
    );
}

#[sqlx::test]
async fn bad_starts_and_replays_are_refused(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let idp = MockIdp::start().await;
    provider(
        &server,
        json!({"name": "corp", "kind": "oidc", "issuer": idp.url, "display_name": "Corp",
               "client_id": "metor"}),
    )
    .await;

    // An open redirect is refused outright.
    let (status, _) = location(&format!(
        "{}/auth/corp/login?return_to=https://evil.example.com/",
        server.url
    ))
    .await;
    assert_eq!(status, 400);

    // A missing secret goes back to the sign-in page with the reason.
    let r = admin(
        &server,
        Method::DELETE,
        "/api/v1/identity_providers/corp/secret",
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    let done = sign_in(&server, "corp", "/login").await;
    assert_eq!(fragment(&done)["error"], "MCI-3019");
    let r = admin(
        &server,
        Method::PUT,
        "/api/v1/identity_providers/corp/secret",
        Some(json!({"secret": "s"})),
    )
    .await;
    assert_eq!(r.status, 200);

    // A callback can't be replayed.
    binding(
        &server,
        "all",
        "corp",
        json!({"kind": "user", "id": "user-1"}),
        json!({"role": "user"}),
    )
    .await;
    let start = format!("{}/auth/corp/login", server.url);
    let (_, to_idp, cookie) = location_with_cookie(&start, None).await;
    let (_, callback) = location(&to_idp).await;
    let (status, done, _) = location_with_cookie(&callback, cookie.as_deref()).await;
    assert_eq!(status, 303);
    assert!(fragment(&done).contains_key("token"));
    let (status, _, _) = location_with_cookie(&callback, cookie.as_deref()).await;
    assert_eq!(status, 400);

    // A provider that declines is reported.
    let state = callback.split("state=").nth(1).unwrap().to_string();
    let (_, to_idp, cookie2) = location_with_cookie(&start, None).await;
    let state2: String = url::Url::parse(&to_idp)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    assert_ne!(state, state2);
    let (status, done, _) = location_with_cookie(
        &format!(
            "{}/auth/corp/callback?state={state2}&error=access_denied&error_description=nope",
            server.url
        ),
        cookie2.as_deref(),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(fragment(&done)["error"], "MCI-2014");
}
