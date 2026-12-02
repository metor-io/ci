//! Plan 03 §11–§12: the CRUD surface over real HTTP.

mod common;

use common::*;
use metor_ci_auth::{Role, attenuate_for_job};
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::api::{CallerInfo, Ref};
use metor_ci_types::*;
use reqwest::Method;
use serde_json::json;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn db_runner_by_name_and_id(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let tok = server.mint(Role::Runner, Some("box-1"));
    let c = client(&server, &tok);
    let created = c
        .runners()
        .register("box-1", [("arch".to_string(), json!("x86_64"))].into())
        .await
        .unwrap();
    let by_name = c.runners().get(Ref::Name("box-1".into())).await.unwrap();
    let by_id = c.runners().get(created.id).await.unwrap();
    assert_eq!(by_name, by_id);
    assert_eq!(by_id.spec.metadata["arch"], "x86_64");
    assert!(by_id.derived.online);
    let r = call(
        &server.url,
        Method::GET,
        "/api/v1/runners/nope",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!((r.status, r.code()), (404, "MCI-3004"));
    let r = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/runners/{}", created.id),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(
        r.headers["etag"].to_str().unwrap(),
        format!("\"{}\"", created.version)
    );
}

#[sqlx::test(migrations = false)]
async fn db_list_order_filters_pagination(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = client(&server, &server.admin_token);
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(
            admin
                .project("default")
                .jobs()
                .create(&create_job(&[("a", &[])], &[]))
                .await
                .unwrap()
                .id,
        );
    }
    let get = |q: &'static str| {
        let url = server.url.clone();
        let tok = server.admin_token.clone();
        async move {
            call(
                &url,
                Method::GET,
                &format!("/api/v1/projects/default/jobs{q}"),
                Some(&tok),
                None,
            )
            .await
        }
    };
    let page_ids = |r: &Resp| -> Vec<i64> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_i64().unwrap())
            .collect()
    };

    let first = get("?limit=2").await;
    assert_eq!(first.status, 200);
    let seq: i64 = first.headers["x-metor-seq"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(first.body["as_of"].as_i64().unwrap(), seq);
    assert_eq!(page_ids(&first), vec![ids[4].0, ids[3].0], "newest first");
    let after = first.body["next_after"].as_i64().unwrap();
    let second = call(
        &server.url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs?limit=2&after={after}"),
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(page_ids(&second), vec![ids[2].0, ids[1].0]);

    let asc = get("?order=asc").await;
    assert_eq!(page_ids(&asc), ids.iter().map(|i| i.0).collect::<Vec<_>>());
    assert!(asc.body["next_after"].is_null());

    let running = get("?state=running,claimed").await;
    assert!(page_ids(&running).is_empty());
    let pending = get("?state=pending&limit=1000").await;
    assert_eq!(page_ids(&pending).len(), 5);

    let bad = get("?limit=lots").await;
    assert_eq!((bad.status, bad.code()), (400, "MCI-3001"));
}

#[sqlx::test(migrations = false)]
async fn db_derived_not_persisted(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    let tok = server.mint(Role::Runner, Some("box"));
    let c = client(&server, &tok);
    let me = c
        .runners()
        .register("box", Default::default())
        .await
        .unwrap();
    let path = format!("/api/v1/runners/{}", me.id);
    let body = json!({
        "id": me.id, "name": "box", "version": me.version,
        "metadata": {"k": "v"},
        "derived": {"online": false, "bogus": 1},
        "created_at": "1999-01-01T00:00:00Z",
    });
    let r = call(&server.url, Method::PUT, &path, Some(&tok), Some(body)).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["derived"], json!({"online": true}));
    assert_eq!(r.body["metadata"], json!({"k": "v"}));
    assert_ne!(r.body["created_at"], "1999-01-01T00:00:00Z");

    let admin = client(&server, &server.admin_token);
    let job = admin
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    let mut body = serde_json::to_value(&job).unwrap();
    body["derived"] = json!({"bogus": true});
    body["state"] = json!({"state": "cancelled"});
    let r = call(
        &server.url,
        Method::PUT,
        &format!("/api/v1/projects/default/jobs/{}", job.id),
        Some(&server.admin_token),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert!(r.body["derived"].get("bogus").is_none());

    let stored: Vec<(bool, bool)> = sqlx::query_as(
        "SELECT payload ? 'derived', payload ? 'created_at' FROM objects WHERE id = ANY($1)",
    )
    .bind(vec![me.id.0, job.id.0])
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, vec![(false, false); 2]);
    let in_events: (i64,) = sqlx::query_as("SELECT count(*) FROM events WHERE payload ? 'derived'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(in_events.0, 0, "events carry no derived block either");
}

#[sqlx::test(migrations = false)]
async fn db_runner_list_online_filter(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    let fresh = client(&server, &server.mint(Role::Runner, Some("fresh")))
        .runners()
        .register("fresh", Default::default())
        .await
        .unwrap();
    let stale = client(&server, &server.mint(Role::Runner, Some("stale")))
        .runners()
        .register("stale", Default::default())
        .await
        .unwrap();
    make_stale(&pool, stale.id).await;
    let user = client(&server, &server.mint(Role::User, None));
    let list = |online: Option<bool>| {
        let user = user.clone();
        async move {
            let filter = api::RunnerFilter {
                online,
                ..Default::default()
            };
            user.runners()
                .list(&filter, &Default::default())
                .await
                .unwrap()
                .items
        }
    };
    let on = list(Some(true)).await;
    assert_eq!(on.iter().map(|r| r.id).collect::<Vec<_>>(), vec![fresh.id]);
    assert!(on[0].derived.online);
    let off = list(Some(false)).await;
    assert_eq!(off.iter().map(|r| r.id).collect::<Vec<_>>(), vec![stale.id]);
    assert!(!off[0].derived.online);
    assert_eq!(list(None).await.len(), 2);
}

#[sqlx::test(migrations = false)]
async fn db_info_caller(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let runner_tok = server.mint(Role::Runner, Some("box"));
    let runner = client(&server, &runner_tok);
    let info = |tok: String| {
        let c = client(&server, &tok);
        async move { c.info().await.unwrap() }
    };

    let admin = info(server.admin_token.clone()).await;
    assert_eq!(admin.caller, CallerInfo::Admin);
    assert_eq!(admin.runner_stale_after_secs, 60);
    assert_eq!(admin.event_retention_hours, 72);
    assert!((admin.now - chrono::Utc::now()).num_seconds().abs() < 5);
    assert_eq!(admin.token_expires_at, None);
    let ttl = metor_ci_auth::MintSpec {
        role: Role::User,
        runner_name: None,
        ttl: Some(std::time::Duration::from_secs(3600)),
    }
    .mint(&server.root, std::time::SystemTime::now())
    .unwrap();
    let expires = info(ttl).await.token_expires_at.expect("ttl token");
    let left = (expires - chrono::Utc::now()).num_seconds();
    assert!((3590..=3600).contains(&left), "{left}");
    assert_eq!(
        info(server.mint(Role::User, None)).await.caller,
        CallerInfo::User
    );

    let unregistered = info(runner_tok.clone()).await.caller;
    assert_eq!(
        unregistered,
        CallerInfo::Runner {
            name: "box".into(),
            runner_id: None,
            job_scope: None
        }
    );
    let me = runner
        .runners()
        .register("box", Default::default())
        .await
        .unwrap();
    assert_eq!(
        info(runner_tok.clone()).await.caller,
        CallerInfo::Runner {
            name: "box".into(),
            runner_id: Some(me.id),
            job_scope: None
        }
    );

    let job = client(&server, &server.admin_token)
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    http_claim_running(&runner, job.id, me.id).await;
    let job_tok = attenuate_for_job(&runner_tok, job.id.0, std::time::SystemTime::now()).unwrap();
    assert_eq!(
        info(job_tok).await.caller,
        CallerInfo::Runner {
            name: "box".into(),
            runner_id: Some(me.id),
            job_scope: Some(job.id)
        }
    );
}

#[sqlx::test(migrations = false)]
async fn db_unknown_queue_422(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let body = json!({"tasks": [{"id": "a", "cmds": ["true"]}], "queue": 1});
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        Some(&server.admin_token),
        Some(body),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-1021"), "{:?}", r.body);
    assert_eq!(r.body["name"], "unknown_queue");
}

#[sqlx::test(migrations = false)]
async fn db_healthz_ok(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    // Unauthenticated; the listener may take a moment to connect.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let r = loop {
        let r = call(&server.url, Method::GET, "/healthz", None, None).await;
        if r.status == 200 || tokio::time::Instant::now() > deadline {
            break r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["db"], "ok");
    assert_eq!(r.body["listener"], "ok");
}

#[sqlx::test(migrations = false)]
async fn db_if_match_mismatch_400(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = client(&server, &server.admin_token);
    let job = admin
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    let mut body = serde_json::to_value(&job).unwrap();
    body["state"] = json!({"state": "cancelled"});
    let path = format!("/api/v1/projects/default/jobs/{}", job.id);
    let other = format!("\"{}\"", job.version + 1);
    let r = call_with(
        &server.url,
        Method::PUT,
        &path,
        Some(&server.admin_token),
        Some(body.clone()),
        &[("if-match", &other)],
    )
    .await;
    assert_eq!((r.status, r.code()), (400, "MCI-3002"), "{:?}", r.body);
    assert_eq!(r.body["name"], "if_match_mismatch");
    // Unchanged.
    assert_eq!(
        admin
            .project("default")
            .jobs()
            .get(job.id)
            .await
            .unwrap()
            .version,
        job.version
    );
    let r = call_with(
        &server.url,
        Method::DELETE,
        &format!("{path}?version={}", job.version),
        Some(&server.admin_token),
        None,
        &[("if-match", &other)],
    )
    .await;
    assert_eq!((r.status, r.code()), (400, "MCI-3002"));
    // A matching If-Match goes through.
    let same = format!("\"{}\"", job.version);
    let r = call_with(
        &server.url,
        Method::PUT,
        &path,
        Some(&server.admin_token),
        Some(body),
        &[("if-match", &same)],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
}

#[sqlx::test(migrations = false)]
async fn db_unknown_json_field_400(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    for (path, body) in [
        (
            "/api/v1/projects/default/jobs",
            json!({"tasks": [{"id": "a", "cmds": ["true"]}], "bogus": 1}),
        ),
        ("/api/v1/runners", json!({"name": "r", "bogus": 1})),
    ] {
        let r = call(
            &server.url,
            Method::POST,
            path,
            Some(&server.admin_token),
            Some(body),
        )
        .await;
        assert_eq!(
            (r.status, r.code()),
            (400, "MCI-3001"),
            "{path}: {:?}",
            r.body
        );
        assert!(r.body["message"].as_str().unwrap().contains("bogus"));
    }
    let r = call_with(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        Some(&server.admin_token),
        None,
        &[("content-type", "application/json")],
    )
    .await;
    assert_eq!((r.status, r.code()), (400, "MCI-3001"));
}

#[sqlx::test(migrations = false)]
async fn db_error_body_code_name_message(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = client(&server, &server.admin_token);
    let r = call(
        &server.url,
        Method::GET,
        "/api/v1/projects/default/jobs/999999",
        Some(&server.admin_token),
        None,
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.body["code"], "MCI-3004");
    assert_eq!(r.body["name"], "not_found");
    assert!(!r.body["message"].as_str().unwrap().is_empty());

    // A version conflict carries `{expected, current}` with `derived` filled in.
    let job = admin
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    let mut body = serde_json::to_value(&job).unwrap();
    body["version"] = json!(job.version - 1);
    body["state"] = json!({"state": "cancelled"});
    let r = call(
        &server.url,
        Method::PUT,
        &format!("/api/v1/projects/default/jobs/{}", job.id),
        Some(&server.admin_token),
        Some(body),
    )
    .await;
    assert_eq!((r.status, r.code()), (409, "MCI-3005"));
    assert_eq!(r.body["name"], "version_conflict");
    assert_eq!(r.body["details"]["expected"], job.version - 1);
    assert_eq!(r.body["details"]["current"]["version"], job.version);
    assert!(r.body["details"]["current"]["derived"].is_object());

    // Validation errors: 422 with violations in details.
    let r = call(
        &server.url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        Some(&server.admin_token),
        Some(json!({"tasks": []})),
    )
    .await;
    assert_eq!(r.status, 422, "{:?}", r.body);
    assert!(r.code().starts_with("MCI-10"), "{:?}", r.body);
    assert!(!r.body["name"].as_str().unwrap().is_empty());

    // The body is JSON for auth failures too.
    let r = call(
        &server.url,
        Method::GET,
        "/api/v1/projects/default/jobs",
        None,
        None,
    )
    .await;
    assert_eq!(r.body["code"], "MCI-2001");
    assert_eq!(r.body["name"], "unauthenticated");
}
