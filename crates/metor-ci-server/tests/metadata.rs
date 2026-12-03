//! Plan 16: metadata on jobs, tasks, specs and spec runs, over HTTP.

mod common;

use common::*;
use metor_ci_auth::Role;
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::*;
use reqwest::Method;
use serde_json::json;
use sqlx::PgPool;

fn ids(r: &Resp) -> Vec<i64> {
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_i64().unwrap())
        .collect()
}

#[sqlx::test]
async fn db_jobs_and_tasks_carry_merge_and_filter_by_metadata(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let job = |metadata: serde_json::Value| {
        json!({"tasks": [{"id": "t", "cmds": ["true"], "metadata": {"step": "build"}}],
               "metadata": metadata})
    };

    // Bad keys are refused with their own code.
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(job(json!({"Bad": 1}))),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.body["details"]["violations"][0]["code"], "MCI-1035",
        "{}",
        r.body
    );

    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(job(json!({"team": "ci", "github.pr": 42}))),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_i64().unwrap();
    let created = r.body["version"].as_i64().unwrap();
    assert_eq!(r.body["tasks"][0]["metadata"], json!({"step": "build"}));
    let other = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(job(json!({"team": "fsw"}))),
    )
    .await;
    assert_eq!(other.status, 201);

    // Filters match strings exactly and numbers by their text (D156).
    let list = |q: &'static str| async move {
        ids(&call(
            url,
            Method::GET,
            &format!("/api/v1/projects/default/jobs?{q}"),
            admin,
            None,
        )
        .await)
    };
    assert_eq!(list("meta.team=ci").await, [id]);
    assert_eq!(list("meta.github.pr=42").await, [id]);
    assert_eq!(
        list("meta.team=ci&meta.github.pr=7").await,
        Vec::<i64>::new()
    );

    // A merge replaces keys and `null` removes them (D155); it bumps the version.
    let r = call(
        url,
        Method::PATCH,
        &format!("/api/v1/projects/default/jobs/{id}/metadata"),
        admin,
        Some(json!({"team": null, "git.commit": "53ccffd"})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body["metadata"],
        json!({"github.pr": 42, "git.commit": "53ccffd"})
    );
    assert!(r.body["version"].as_i64().unwrap() > created, "{}", r.body);
    let r = call(
        url,
        Method::PATCH,
        &format!("/api/v1/projects/default/jobs/{id}/tasks/t/metadata"),
        admin,
        Some(json!({"report": {"url": "https://ci.example/r", "label": "report"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["tasks"][0]["metadata"]["step"], "build");
    assert_eq!(r.body["tasks"][0]["metadata"]["report"]["label"], "report");
    let r = call(
        url,
        Method::PATCH,
        &format!("/api/v1/projects/default/jobs/{id}/tasks/nope/metadata"),
        admin,
        Some(json!({"a": 1})),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // A PUT can't change metadata; merges do.
    let mut current = call(
        url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs/{id}"),
        admin,
        None,
    )
    .await
    .body;
    current["metadata"]["team"] = json!("sneaky");
    let r = call(
        url,
        Method::PUT,
        &format!("/api/v1/projects/default/jobs/{id}"),
        admin,
        Some(current),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.body["details"]["violations"][0]["path"], "/metadata",
        "{}",
        r.body
    );
}

const PROGRAM: &str = r#"
METADATA = {"git.repo": "https://github.com/metor-io/ci"}

def main(ref = string("main")):
    build = job("build", [task("make", "true")], metadata = {"git.branch": ref})
    return run([build], metadata = {"git.branch": ref})
"#;

#[sqlx::test]
#[ignore]
async fn db_spec_runs_carry_metadata_and_their_jobs_merge_into_them(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(json!({"name": "release", "program": PROGRAM})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.body["metadata"],
        json!({"git.repo": "https://github.com/metor-io/ci"})
    );

    let run = |branch: &'static str| async move {
        call(
            url,
            Method::POST,
            "/api/v1/projects/default/job_specs/release/runs",
            admin,
            Some(json!({"args": {"ref": branch}})),
        )
        .await
    };
    let first = run("main").await;
    assert_eq!(first.status, 201, "{}", first.body);
    assert_eq!(first.body["run"]["metadata"], json!({"git.branch": "main"}));
    let job_id = JobId(first.body["run"]["jobs"][0].as_i64().unwrap());
    assert_eq!(run("dev").await.status, 201);

    let runs = |q: &'static str| async move {
        let r = call(
            url,
            Method::GET,
            &format!("/api/v1/projects/default/job_specs/release/runs?{q}"),
            admin,
            None,
        )
        .await;
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["number"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(runs("meta.git.branch=main").await, [1]);
    assert_eq!(runs("").await, [2, 1]);

    // The run's job, running, records what it found on its run; it can't touch another run.
    let runner_token = server.mint(Role::Runner, Some("r"));
    let runner = client(&server, &runner_token);
    let me = runner
        .runners()
        .create(&metor_ci_types::api::CreateRunner {
            name: "r".into(),
            metadata: Default::default(),
        })
        .await
        .unwrap();
    http_claim_running(&runner, job_id, me.id).await;
    let token =
        metor_ci_auth::attenuate_for_job(&runner_token, job_id.0, std::time::SystemTime::now())
            .unwrap();
    let merge = |n: u64| {
        let token = token.clone();
        async move {
            call(
                url,
                Method::PATCH,
                &format!("/api/v1/projects/default/job_specs/release/runs/{n}/metadata"),
                Some(&token),
                Some(json!({"git.commit": "53ccffd"})),
            )
            .await
        }
    };
    let r = merge(1).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body["metadata"],
        json!({"git.branch": "main", "git.commit": "53ccffd"})
    );
    assert_eq!(merge(2).await.status, 403);
    let r = call(
        url,
        Method::PATCH,
        &format!("/api/v1/projects/default/jobs/{}/metadata", job_id.0),
        Some(&token),
        Some(json!({"coverage": {"value": 87.2, "unit": "%"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // A job the run's job creates joins the run, so the run lists everything below it.
    let r = call(
        url,
        Method::POST,
        "/api/v1/jobs",
        Some(&token),
        Some(json!({"name": "child", "tasks": [{"id": "t", "cmds": ["true"]}]})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["parent"], job_id.0, "{}", r.body);
    assert_eq!(r.body["spec_run"]["number"], 1, "{}", r.body);

    // A replay keeps main's metadata, not later merges (D135).
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/release/runs/1/rerun",
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["run"]["metadata"], json!({"git.branch": "main"}));
}
