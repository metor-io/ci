//! Plan 14 §2–§3: JobSpecs, their runs and re-runs, over HTTP.

mod common;

use common::*;
use metor_ci_auth::Role;
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::*;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

const PROGRAM: &str = r#"
def main(
    platforms = choices(["linux", "macos"], default = ["linux"]),
    shards = integer(2, min = 1, max = 4),
    ref = string(None, description = "Branch"),
    ctx = None,
):
    builds = [job("build-" + p, [task("make", "make " + p)]) for p in platforms]
    shards = [job("shard-%d" % i, [task("run", "echo %d" % i)]) for i in range(shards)]
    test = job("test", [task("spawn", "true")], depends_on = builds, children = shards)
    note = "run %d of %s at %s" % (ctx.run.number, ctx.spec.name, ref)
    return builds + [test, job("report", [task("say", "echo " + note)], depends_on = [test])]
"#;

fn codes(r: &Resp) -> Vec<String> {
    r.body["details"]["violations"]
        .as_array()
        .map(|v| {
            v.iter()
                .map(|v| {
                    format!(
                        "{} {}",
                        v["path"].as_str().unwrap(),
                        v["code"].as_str().unwrap()
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[sqlx::test]
async fn db_specs_run_into_numbered_trees_of_jobs(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let user = server.mint(Role::User, None);
    let spec = json!({"name": "release", "description": "Builds and reports", "program": PROGRAM});

    // Only admins create specs, and a program must be a spec.
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        Some(&user),
        Some(spec.clone()),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let bad = json!({"name": "bad", "program": "def main(ref = 'main'):\n    return []"});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(bad),
    )
    .await;
    assert_eq!(codes(&r), ["/program MCI-1031"], "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(spec),
    )
    .await;
    let spec_id = r.body["id"].as_i64().unwrap();
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["revision"], 1);
    let inputs: Vec<&str> = r.body["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(inputs, ["platforms", "shards", "ref"]);
    assert_eq!(r.body["inputs"][2]["description"], "Branch");

    // A user runs it: every job lands, children under their parent, labelled with the run.
    let run = |args: Value| {
        let user = user.clone();
        async move {
            call(
                url,
                Method::POST,
                "/api/v1/projects/default/job_specs/release/runs",
                Some(&user),
                Some(json!({"args": args})),
            )
            .await
        }
    };
    let r = run(json!({"ref": "main", "platforms": ["linux", "macos"]})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["run"]["number"], 1);
    assert_eq!(r.body["run"]["args"]["shards"], 2);
    let jobs: Vec<i64> = r.body["run"]["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j.as_i64().unwrap())
        .collect();
    assert_eq!(jobs.len(), 6, "2 builds, test, 2 shards, report");
    let get = |id: i64| async move {
        call(
            url,
            Method::GET,
            &format!("/api/v1/projects/default/jobs/{id}"),
            admin,
            None,
        )
        .await
        .body
    };
    let test = get(jobs[2]).await;
    assert_eq!(test["name"], "test");
    assert_eq!(test["depends_on"], json!([jobs[0], jobs[1]]));
    assert_eq!(test["spec_run"]["number"], 1);
    let shard = get(jobs[3]).await;
    assert_eq!(shard["parent"], json!(jobs[2]));
    let report = get(jobs[5]).await;
    assert_eq!(report["depends_on"], json!([jobs[2]]));
    assert_eq!(
        report["tasks"][0]["cmds"][0],
        "echo run 1 of release at main"
    );
    assert_eq!(report["created_by"]["kind"], "token");

    // Bad arguments, failures and bad output are reported, and take no number.
    let r = run(json!({"shards": 9, "nope": 1})).await;
    assert_eq!(
        codes(&r),
        [
            "/args/shards MCI-1032",
            "/args/ref MCI-1032",
            "/args/nope MCI-1032"
        ],
        "{}",
        r.body
    );
    let r = run(json!({"ref": "main"})).await;
    assert_eq!(r.body["run"]["number"], 2);
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs?spec={spec_id}&spec_run=2"),
        admin,
        None,
    )
    .await;
    assert_eq!(
        r.body["items"].as_array().unwrap().len(),
        5,
        "1 build, test, 2 shards, report"
    );

    // Re-run replays exactly; with latest it evaluates the newest revision.
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/release/runs/1/rerun",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        (
            r.body["run"]["number"].clone(),
            r.body["run"]["rerun_of"].clone()
        ),
        (json!(3), json!(1))
    );
    assert_eq!(r.body["run"]["jobs"].as_array().unwrap().len(), 6);
    let current = call(
        url,
        Method::GET,
        "/api/v1/projects/default/job_specs/release",
        admin,
        None,
    )
    .await
    .body;
    let mut put = current.clone();
    put["program"] = json!(PROGRAM.replace("echo \" + note", "echo v2 \" + note"));
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/default/job_specs/release",
        admin,
        Some(put),
    )
    .await;
    assert_eq!(
        (r.status, r.body["revision"].clone()),
        (200, json!(2)),
        "{}",
        r.body
    );
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/release/runs/1/rerun?latest=true",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.body["run"]["revision"], 2);
    let last = r.body["run"]["jobs"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        get(last.as_i64().unwrap()).await["tasks"][0]["cmds"][0]
            .as_str()
            .unwrap()
            .starts_with("echo v2 run 4")
    );
    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/job_specs/release/revisions",
        admin,
        None,
    )
    .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 2);
    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/job_specs/release/runs?limit=2",
        admin,
        None,
    )
    .await;
    let numbers: Vec<i64> = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["number"].as_i64().unwrap())
        .collect();
    assert_eq!(
        (numbers, r.body["next_before"].clone()),
        (vec![4, 3], json!(3))
    );

    // A failing program, and the check endpoint, which creates nothing.
    let failing = json!({"name": "broken", "program": "def main():\n    fail('no')"});
    assert_eq!(
        call(
            url,
            Method::POST,
            "/api/v1/projects/default/job_specs",
            admin,
            Some(failing)
        )
        .await
        .status,
        201
    );
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/broken/runs",
        Some(&user),
        Some(json!({})),
    )
    .await;
    assert_eq!((r.status, r.code()), (422, "MCI-3023"), "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/check",
        Some(&user),
        Some(json!({"program": PROGRAM, "args": {"ref": "x"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["output"]["jobs"].as_array().unwrap().len(), 3);
}

#[sqlx::test]
async fn db_job_tokens_run_specs_under_their_job(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let spec = json!({"name": "child", "program":
        "def main(n = integer(1)):\n    return [job('c%d' % i, [task('t', 'true')]) for i in range(n)]"});
    assert_eq!(
        call(
            url,
            Method::POST,
            "/api/v1/projects/default/job_specs",
            admin,
            Some(spec)
        )
        .await
        .status,
        201
    );
    let parent = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(json!({"tasks": [{"id": "t", "cmds": ["true"]}]})),
    )
    .await;
    let parent_id = JobId(parent.body["id"].as_i64().unwrap());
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
    http_claim_running(&runner, parent_id, me.id).await;
    let token =
        metor_ci_auth::attenuate_for_job(&runner_token, parent_id.0, std::time::SystemTime::now())
            .unwrap();
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/child/runs",
        Some(&token),
        Some(json!({"args": {"n": 2}})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.body["run"]["trigger"],
        json!({"kind": "job", "job_id": parent_id.0})
    );
    for id in r.body["run"]["jobs"].as_array().unwrap() {
        let job = call(
            url,
            Method::GET,
            &format!("/api/v1/projects/default/jobs/{id}"),
            admin,
            None,
        )
        .await;
        assert_eq!(job.body["parent"], json!(parent_id.0));
    }
}

#[sqlx::test]
async fn db_cancelling_a_run_cancels_its_unfinished_jobs(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let program = "def main():\n    \
        return [job('a', [task('t', 'true')]), \
        job('b', [task('t', 'true')], children = [job('c', [task('t', 'true')])])]";
    let spec = json!({"name": "pair", "program": program});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(spec),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/pair/runs",
        admin,
        Some(json!({"args": {}})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let state = |id: i64| async move {
        call(url, Method::GET, &format!("/api/v1/jobs/{id}"), admin, None)
            .await
            .body["state"]["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let list = call(url, Method::GET, "/api/v1/jobs?spec_run=1", admin, None).await;
    let named = |name: &str| {
        list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["name"] == name)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let (a, b, c) = (named("a"), named("b"), named("c"));

    // A runs on a runner; an unrelated job runs there too.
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
    http_claim_running(&runner, JobId(a), me.id).await;
    let other = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        admin,
        Some(json!({"tasks": [{"id": "t", "cmds": ["true"]}]})),
    )
    .await;
    let other = JobId(other.body["id"].as_i64().unwrap());
    http_claim_running(&runner, other, me.id).await;
    let token = |job: i64| {
        metor_ci_auth::attenuate_for_job(&runner_token, job, std::time::SystemTime::now()).unwrap()
    };
    let cancel = |who: Option<String>, n: u64| async move {
        call(
            url,
            Method::POST,
            &format!("/api/v1/projects/default/job_specs/pair/runs/{n}/cancel"),
            who.as_deref(),
            None,
        )
        .await
    };

    // Neither a runner's own token nor a job outside the run may cancel it.
    assert_eq!(cancel(Some(runner_token.clone()), 1).await.status, 403);
    assert_eq!(cancel(Some(token(other.0)), 1).await.status, 403);
    assert_eq!(cancel(admin.map(str::to_owned), 9).await.status, 404);

    // A job of the run may: the running job starts cancelling, and the others, child included,
    // are cancelled.
    let r = cancel(Some(token(a)), 1).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body, json!({"jobs": 3, "entries": 0}));
    assert_eq!(state(a).await, "cancelling");
    assert_eq!(state(b).await, "cancelled");
    assert_eq!(state(c).await, "cancelled");
    assert_eq!(state(other.0).await, "running");

    // Again: nothing left to cancel.
    let r = cancel(admin.map(str::to_owned), 1).await;
    assert_eq!(r.body, json!({"jobs": 0, "entries": 0}));

    // A run whose job waits in a paused queue loses its entry.
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/queues",
        admin,
        Some(json!({"name": "q", "paused": true})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let queued = json!({"name": "queued", "program":
        "def main():\n    return [job('q1', [task('t', 'true')], queue = 'q')]"});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(queued),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/queued/runs",
        admin,
        Some(json!({"args": {}})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/queued/runs/1/cancel",
        admin,
        None,
    )
    .await;
    assert_eq!(r.body, json!({"jobs": 0, "entries": 1}));
    let q = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues/q",
        admin,
        None,
    )
    .await;
    assert_eq!(q.body["entries"], json!([]));
}

#[sqlx::test]
async fn db_specs_carry_their_last_run(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let program = "def main():\n    \
        return [job('a', [task('t', 'true')]), job('b', [task('t', 'true')])]";
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs",
        admin,
        Some(json!({"name": "pair", "program": program})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert!(r.body.get("last_run").is_none(), "{}", r.body);
    let spec = || async {
        call(
            url,
            Method::GET,
            "/api/v1/projects/default/job_specs/pair",
            admin,
            None,
        )
        .await
        .body
    };
    let run = || async {
        let r = call(
            url,
            Method::POST,
            "/api/v1/projects/default/job_specs/pair/runs",
            admin,
            Some(json!({"args": {}})),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.body);
    };

    // A run shows as soon as it is made, waiting on its jobs.
    run().await;
    let last = spec().await["last_run"].clone();
    assert_eq!(
        (last["number"].as_i64(), last["state"].as_str()),
        (Some(1), Some("pending"))
    );

    // A newer run takes over, and its state follows its jobs.
    run().await;
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/job_specs/pair/runs/2/cancel",
        admin,
        None,
    )
    .await;
    assert!(r.status < 300, "{}", r.body);
    let last = spec().await["last_run"].clone();
    assert_eq!(
        (last["number"].as_i64(), last["state"].as_str()),
        (Some(2), Some("cancelled"))
    );

    // Saving the program again keeps it.
    let mut body = spec().await;
    body["description"] = json!("two jobs");
    body.as_object_mut().unwrap().remove("last_run");
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/default/job_specs/pair",
        admin,
        Some(body),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["last_run"]["number"].as_i64(), Some(2), "{}", r.body);
}
