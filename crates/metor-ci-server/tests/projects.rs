//! Plan 17: projects, their routes, and the rule that references stay inside one.

mod common;

use common::*;
use metor_ci_server::testing::spawn_test_server;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

fn code(r: &Resp) -> &str {
    r.body["code"].as_str().unwrap_or_default()
}

fn violation(r: &Resp) -> &Value {
    &r.body["details"]["violations"][0]
}

const PROGRAM: &str = "def main():\n    return job('build', [task('make', 'true')])\n";

#[sqlx::test]
async fn db_projects_namespace_names_and_routes(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let user = server.mint(metor_ci_auth::Role::User, None);
    let post = |path: &'static str, body: Value| async move {
        call(url, Method::POST, path, admin, Some(body)).await
    };

    // The migration's default project exists; only admins add more.
    let r = call(url, Method::GET, "/api/v1/projects", Some(&user), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["items"][0]["name"], "default");
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects",
        Some(&user),
        Some(json!({"name": "fsw"})),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = post(
        "/api/v1/projects",
        json!({"name": "fsw", "description": "Flight software",
               "metadata": {"git.repo": "https://github.com/metor-io/fsw"}}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let fsw = r.body["id"].as_i64().unwrap();
    assert_eq!(
        post("/api/v1/projects", json!({"name": "fsw"}))
            .await
            .status,
        409
    );
    let r = post("/api/v1/projects", json!({"name": "Bad Name"})).await;
    assert_eq!(r.status, 422, "{}", r.body);

    // The same name lives in two projects, each object carrying its project.
    let spec = json!({"name": "release", "program": PROGRAM});
    let d = post("/api/v1/projects/default/job_specs", spec.clone()).await;
    assert_eq!(d.status, 201, "{}", d.body);
    let f = post("/api/v1/projects/fsw/job_specs", spec).await;
    assert_eq!(f.status, 201, "{}", f.body);
    assert_eq!(f.body["project"], fsw);
    assert_ne!(d.body["id"], f.body["id"]);

    // A name needs the project; an id doesn't, but must belong to the one named.
    let r = call(url, Method::GET, "/api/v1/job_specs/release", admin, None).await;
    assert_eq!((r.status, code(&r)), (400, "MCI-3027"), "{}", r.body);
    let r = post(
        "/api/v1/jobs",
        json!({"tasks": [{"id": "t", "cmds": ["true"]}]}),
    )
    .await;
    assert_eq!((r.status, code(&r)), (400, "MCI-3027"), "{}", r.body);
    let fsw_spec = f.body["id"].as_i64().unwrap();
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/job_specs/{fsw_spec}"),
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let path = format!("/api/v1/projects/default/job_specs/{fsw_spec}");
    assert_eq!(call(url, Method::GET, &path, admin, None).await.status, 404);
    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/nope/job_specs",
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Runs create jobs in the spec's project; lists narrow to a project or span them all.
    let r = post("/api/v1/projects/fsw/job_specs/release/runs", json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let job = r.body["run"]["jobs"][0].as_i64().unwrap();
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/jobs/{job}"),
        admin,
        None,
    )
    .await;
    assert_eq!(r.body["project"], fsw, "{}", r.body);
    let count = |path: String| async move {
        let r = call(url, Method::GET, &path, admin, None).await;
        r.body["items"].as_array().unwrap().len()
    };
    assert_eq!(count("/api/v1/projects/fsw/jobs".into()).await, 1);
    assert_eq!(count("/api/v1/projects/default/jobs".into()).await, 0);
    assert_eq!(count(format!("/api/v1/jobs?project={fsw}")).await, 1);
    assert_eq!(count("/api/v1/job_specs".into()).await, 2);

    // Children, dependencies and queues stay in the job's project (D162).
    let child = |parent: i64| json!({"parent": parent, "tasks": [{"id": "t", "cmds": ["true"]}]});
    let r = post("/api/v1/projects/default/jobs", child(job)).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(violation(&r)["code"], "MCI-1036", "{}", r.body);
    assert_eq!(violation(&r)["path"], "/parent", "{}", r.body);
    let r = post(
        "/api/v1/projects/default/jobs",
        json!({"depends_on": [job], "tasks": [{"id": "t", "cmds": ["true"]}]}),
    )
    .await;
    assert_eq!(violation(&r)["path"], "/depends_on/0", "{}", r.body);
    let q = post("/api/v1/projects/fsw/queues", json!({"name": "bench"})).await;
    assert_eq!(q.status, 201, "{}", q.body);
    let queue = q.body["id"].as_i64().unwrap();
    let r = post(
        "/api/v1/projects/default/jobs",
        json!({"queue": queue, "tasks": [{"id": "t", "cmds": ["true"]}]}),
    )
    .await;
    assert_eq!(violation(&r)["path"], "/queue", "{}", r.body);
    let r = post(
        "/api/v1/projects/default/jobs",
        json!({"queue": "bench", "tasks": [{"id": "t", "cmds": ["true"]}]}),
    )
    .await;
    assert_eq!(violation(&r)["code"], "MCI-1021", "{}", r.body);
    let r = post(
        "/api/v1/projects/default/webhooks",
        json!({"name": "gh", "spec": fsw_spec, "verify": {"kind": "none"}}),
    )
    .await;
    assert_eq!(violation(&r)["code"], "MCI-1036", "{}", r.body);

    // Webhooks take deliveries at /hooks/{project}/{name}.
    let r = post(
        "/api/v1/projects/fsw/webhooks",
        json!({"name": "gh", "spec": "release", "verify": {"kind": "none"}}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let hook = |path: &'static str| async move {
        reqwest::Client::new()
            .post(format!("{url}{path}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(hook("/hooks/fsw/gh").await, 201);
    assert_eq!(hook("/hooks/default/gh").await, 404);

    // Only an empty project can go, and never the default one.
    let r = call(url, Method::DELETE, "/api/v1/projects/fsw", admin, None).await;
    assert_eq!((r.status, code(&r)), (409, "MCI-3026"), "{}", r.body);
    let r = call(url, Method::DELETE, "/api/v1/projects/default", admin, None).await;
    assert_eq!((r.status, code(&r)), (409, "MCI-3028"), "{}", r.body);
    assert_eq!(
        post("/api/v1/projects", json!({"name": "empty"}))
            .await
            .status,
        201
    );
    let r = call(url, Method::DELETE, "/api/v1/projects/empty", admin, None).await;
    assert_eq!(r.status, 204, "{}", r.body);

    // Projects can't be renamed; their description and metadata can change.
    let mut p = call(url, Method::GET, "/api/v1/projects/fsw", admin, None)
        .await
        .body;
    p["description"] = json!("Flight software and its tests");
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/fsw",
        admin,
        Some(p.clone()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    p["name"] = json!("renamed");
    p["version"] = r.body["version"].clone();
    let r = call(url, Method::PUT, "/api/v1/projects/fsw", admin, Some(p)).await;
    assert_eq!(violation(&r)["path"], "/name", "{}", r.body);
}
