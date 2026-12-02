//! Plan 10 §3–§5: identity providers, role bindings, sessions, rights and `created_by`.

mod common;

use common::*;
use metor_ci_auth::Role;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::{
    Grant, GrantRole, Identity, IdentityProvider, Object, Operation, ResourceKind, Right,
};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

async fn github(server: &TestServer) -> Object<IdentityProvider> {
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/identity_providers",
        Some(&server.admin_token),
        Some(json!({
            "name": "github",
            "kind": "github",
            "display_name": "GitHub",
            "client_id": "Ov23li",
        })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    serde_json::from_value(r.body).unwrap()
}

fn ada() -> Identity {
    Identity {
        subject: "583231".into(),
        email: Some("ada@example.com".into()),
        name: "Ada".into(),
        groups: vec!["metor-io".into()],
        claims: Value::Null,
    }
}

fn user() -> Grant {
    Grant {
        role: Some(GrantRole::User),
        rights: vec![],
    }
}

#[sqlx::test]
async fn providers_crud_secret_and_sign_in_page(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let user_token = server.mint(Role::User, None);

    // The sign-in page sees nothing yet, without a token.
    let r = call(url, Method::GET, "/api/v1/auth/providers", None, None).await;
    assert_eq!(r.body, json!({"sign_in": true, "providers": []}));

    let p = github(&server).await;
    assert_eq!(p.spec.secret_set_at, None);
    let r = call(
        url,
        Method::GET,
        "/api/v1/identity_providers/github",
        admin,
        None,
    )
    .await;
    assert_eq!(r.body["kind"], "github");
    assert_eq!(r.body["derived"]["secret_set"], false);

    // Users read but don't write.
    let r = call(
        url,
        Method::GET,
        "/api/v1/identity_providers",
        Some(&user_token),
        None,
    )
    .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1);
    let r = call(
        url,
        Method::PUT,
        "/api/v1/identity_providers/github/secret",
        Some(&user_token),
        Some(json!({"secret": "s"})),
    )
    .await;
    assert_eq!(r.status, 403);

    // Validation and duplicates.
    let r = call(
        url,
        Method::POST,
        "/api/v1/identity_providers",
        admin,
        Some(
            json!({"name": "corp", "kind": "oidc", "issuer": "http://id.example.com",
                    "display_name": "Corp", "client_id": "c"}),
        ),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1029"));
    let r = call(
        url,
        Method::POST,
        "/api/v1/identity_providers",
        admin,
        Some(json!({"name": "github", "kind": "github", "display_name": "x", "client_id": "c"})),
    )
    .await;
    assert_eq!(r.status, 409);

    // The secret is write-only and stamps `secret_set_at`.
    let r = call(
        url,
        Method::PUT,
        "/api/v1/identity_providers/github/secret",
        admin,
        Some(json!({"secret": "gh-client-secret"})),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["derived"]["secret_set"], true);
    assert!(!r.body.to_string().contains("gh-client-secret"));

    // Only enabled providers get a button.
    let mut put = r.body.clone();
    put["enabled"] = json!(false);
    put["secret_set_at"] = r.body["secret_set_at"].clone();
    let r = call(url, Method::GET, "/api/v1/auth/providers", None, None).await;
    assert_eq!(
        r.body["providers"],
        json!([{"name": "github", "display_name": "GitHub", "kind": "github"}])
    );
    let r = call(
        url,
        Method::PUT,
        "/api/v1/identity_providers/github",
        admin,
        Some(put),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = call(url, Method::GET, "/api/v1/auth/providers", None, None).await;
    assert_eq!(r.body["providers"], json!([]));

    // Sign-in history is for admins.
    let path = "/api/v1/identity_providers/github/attempts";
    let r = call(url, Method::GET, path, Some(&user_token), None).await;
    assert_eq!(r.status, 403);
    let r = call(url, Method::GET, path, admin, None).await;
    assert_eq!(r.body["items"], json!([]));
}

#[sqlx::test]
async fn bindings_resolve_their_provider_and_pin_it(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let p = github(&server).await;
    let binding = |provider: &str| {
        json!({
            "name": "core",
            "provider": provider,
            "subject": {"kind": "group", "id": "metor-io/core"},
            "grant": {"role": "admin"},
        })
    };
    let r = call(
        url,
        Method::POST,
        "/api/v1/role_bindings",
        admin,
        Some(binding("nope")),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1029"));
    let r = call(
        url,
        Method::POST,
        "/api/v1/role_bindings",
        admin,
        Some(binding("github")),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["provider"], json!(p.id.0));

    // Bad grants and `when`s are refused.
    let mut bad = binding("github");
    bad["name"] = json!("bad");
    bad["grant"] = json!({"rights": [{"op": "update", "resource": "role_binding"}]});
    bad["when"] = json!("name ==");
    let r = call(url, Method::POST, "/api/v1/role_bindings", admin, Some(bad)).await;
    let codes: Vec<&str> = r.body["details"]["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["code"].as_str().unwrap())
        .collect();
    assert_eq!(r.status, 422);
    assert!(
        codes.contains(&"MCI-1027") && codes.contains(&"MCI-1024"),
        "{codes:?}"
    );

    // Filter by provider.
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/role_bindings?provider={}", p.id),
        admin,
        None,
    )
    .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1);

    // A provider with bindings can't be deleted.
    let r = call(
        url,
        Method::DELETE,
        "/api/v1/identity_providers/github",
        admin,
        None,
    )
    .await;
    assert_eq!((r.status, r.code()), (409, "MCI-3018"));
    let r = call(
        url,
        Method::DELETE,
        "/api/v1/role_bindings/core",
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    let r = call(
        url,
        Method::DELETE,
        "/api/v1/identity_providers/github",
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 204);
}

#[sqlx::test]
async fn sessions_identify_record_and_end(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let p = github(&server).await;
    let token = server.sign_in(&p, &ada(), &user()).await;
    let me = Some(token.as_str());

    let r = call(url, Method::GET, "/api/v1/info", me, None).await;
    assert_eq!(r.body["caller"]["role"], "session");
    assert_eq!(r.body["caller"]["name"], "Ada");
    assert_eq!(r.body["public_url"], json!(server.url));

    // Jobs record who created them.
    let job = json!({"tasks": [{"id": "a", "cmds": ["true"]}]});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        me,
        Some(job.clone()),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.body["created_by"],
        json!({"kind": "session", "provider": "github", "subject": "583231", "name": "Ada"})
    );
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(job),
    )
    .await;
    assert_eq!(
        r.body["created_by"],
        json!({"kind": "token", "role": "admin"})
    );

    // A user session can't do admin things.
    let r = call(
        url,
        Method::DELETE,
        &format!("/api/v1/projects/default/jobs/{}", r.body["id"]),
        me,
        None,
    )
    .await;
    assert_eq!(r.status, 403);

    // Sessions are listed: everything for admins, their own for others.
    let other = server
        .sign_in(
            &p,
            &Identity {
                subject: "9".into(),
                ..ada()
            },
            &user(),
        )
        .await;
    let r = call(url, Method::GET, "/api/v1/sessions", admin, None).await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 2);
    let r = call(url, Method::GET, "/api/v1/sessions", me, None).await;
    let mine = r.body["items"].as_array().unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0]["subject"], "583231");
    let other_id = call(url, Method::GET, "/api/v1/sessions", Some(&other), None)
        .await
        .body["items"][0]["id"]
        .clone();

    // Ada can't revoke someone else's session; an admin can.
    let path = format!("/api/v1/sessions/{other_id}");
    let r = call(url, Method::DELETE, &path, me, None).await;
    assert_eq!(r.status, 403);
    let r = call(url, Method::DELETE, &path, admin, None).await;
    assert_eq!(r.status, 204);
    let r = call(url, Method::GET, "/api/v1/info", Some(&other), None).await;
    assert_eq!((r.status, r.code()), (401, "MCI-2013"));

    // Signing out ends the session at once.
    let r = call(url, Method::DELETE, "/api/v1/sessions/self", me, None).await;
    assert_eq!(r.status, 204);
    let r = call(url, Method::GET, "/api/v1/info", me, None).await;
    assert_eq!((r.status, r.code()), (401, "MCI-2013"));
    let r = call(url, Method::DELETE, "/api/v1/sessions/self", admin, None).await;
    assert_eq!(r.status, 400);
}

#[sqlx::test]
async fn deleting_a_provider_ends_its_sessions(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let p = github(&server).await;
    let token = server.sign_in(&p, &ada(), &user()).await;
    let r = call(&server.url, Method::GET, "/api/v1/info", Some(&token), None).await;
    assert_eq!(r.status, 200);
    let r = call(
        &server.url,
        Method::DELETE,
        "/api/v1/identity_providers/github",
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    let r = call(&server.url, Method::GET, "/api/v1/info", Some(&token), None).await;
    assert_eq!((r.status, r.code()), (401, "MCI-2013"));
}

#[sqlx::test]
async fn rights_reach_only_matching_objects(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    for name in ["bench-1", "prod"] {
        let r = call(
            url,
            Method::POST,
            "/api/v1/projects/default/queues",
            admin,
            Some(json!({"name": name})),
        )
        .await;
        assert_eq!(r.status, 201);
    }
    let p = github(&server).await;
    let grant = Grant {
        role: None,
        rights: vec![
            Right {
                op: Operation::Update,
                resource: ResourceKind::Queue,
                name: Some("bench-*".into()),
            },
            Right {
                op: Operation::Read,
                resource: ResourceKind::Queue,
                name: None,
            },
        ],
    };
    let token = server.sign_in(&p, &ada(), &grant).await;
    let me = Some(token.as_str());

    // The right covers bench-1's config, as an admin's would.
    let mut q = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues/bench-1",
        me,
        None,
    )
    .await
    .body;
    q["concurrency"] = json!(3);
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/default/queues/bench-1",
        me,
        Some(q),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["concurrency"], 3);

    // Not prod, and nothing it doesn't name.
    let mut q = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues/prod",
        me,
        None,
    )
    .await
    .body;
    q["concurrency"] = json!(3);
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/default/queues/prod",
        me,
        Some(q),
    )
    .await;
    assert_eq!(r.status, 403);
    let r = call(url, Method::GET, "/api/v1/projects/default/jobs", me, None).await;
    assert_eq!(r.status, 403);
    let r = call(
        url,
        Method::DELETE,
        "/api/v1/projects/default/queues/bench-1",
        me,
        None,
    )
    .await;
    assert_eq!(r.status, 403);
}

#[sqlx::test]
async fn healthz_reports_the_delegation(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let r = call(&server.url, Method::GET, "/healthz", None, None).await;
    assert_eq!(r.body["delegation"], "ok");
}

#[sqlx::test]
async fn github_user_bindings_take_a_login(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let idp = metor_ci_server::testing::MockIdp::start().await;
    let create = |name: &str, provider: &str, subject: Value| {
        call(
            url,
            Method::POST,
            "/api/v1/role_bindings",
            admin,
            Some(
                json!({"name": name, "provider": provider, "subject": subject,
                        "grant": {"role": "admin"}}),
            ),
        )
    };
    let r = call(
        url,
        Method::POST,
        "/api/v1/identity_providers",
        admin,
        Some(
            json!({"name": "github", "kind": "github", "display_name": "GitHub",
                    "client_id": "c", "api_url": format!("{}/api/v3", idp.url)}),
        ),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);

    // The login is looked up and stored with GitHub's spelling, next to the id that matches.
    let r = create("ada", "github", json!({"kind": "user", "login": "ADA"})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.body["subject"],
        json!({"kind": "user", "id": "583231", "login": "ada"})
    );
    let b: Object<metor_ci_types::RoleBinding> = serde_json::from_value(r.body).unwrap();
    assert!(b.spec.subject.matches(&ada()));

    // An unknown or malformed login, or a login on a non-GitHub provider, is refused.
    let r = create("x", "github", json!({"kind": "user", "login": "grace"})).await;
    assert_eq!((r.status, r.code()), (422, "MCI-1028"), "{}", r.body);
    let r = create("x", "github", json!({"kind": "user", "login": "../user"})).await;
    assert_eq!((r.status, r.code()), (422, "MCI-1028"), "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/identity_providers",
        admin,
        Some(
            json!({"name": "corp", "kind": "oidc", "display_name": "Corp",
                    "client_id": "c", "issuer": idp.url}),
        ),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = create("x", "corp", json!({"kind": "user", "login": "ada"})).await;
    assert_eq!((r.status, r.code()), (422, "MCI-1028"), "{}", r.body);
}
