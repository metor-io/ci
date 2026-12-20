//! Plan 23: job identity tokens, their claims and subjects, the audit list and discovery.

mod common;

use std::path::PathBuf;
use std::time::SystemTime;

use common::*;
use metor_ci_auth::{OidcKey, Role, attenuate_for_job, verify_id_token};
use metor_ci_server::config::IdTokenConfig;
use metor_ci_server::testing::{TestServer, spawn_test_server, spawn_test_server_with};
use metor_ci_types::api::CreateIdToken;
use metor_ci_types::id_token::{IdTokenClaims, Jwks, RootTrigger, RunTriggerKind};
use metor_ci_types::*;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

const DEPLOY: &str = "def main(branch = string(\"main\")):\n    \
                      return job('deploy', [task('a', 'true')])";

/// A fresh signing key in a directory of its own.
fn key_file() -> (OidcKey, PathBuf) {
    let dir = std::env::temp_dir().join(format!("metor-ci-id-tokens-{}", uuid::Uuid::now_v7()));
    let key = OidcKey::generate().unwrap();
    let path = metor_ci_auth::write_oidc(&key, &dir, false).unwrap();
    (key, path)
}

async fn post(server: &TestServer, path: &str, token: &str, body: Value) -> Resp {
    call(&server.url, Method::POST, path, Some(token), Some(body)).await
}

fn mint_path(job: JobId) -> String {
    format!("/api/v1/jobs/{job}/id_tokens")
}

/// Registers runner `r` and claims `job` with it, returning the job's token.
async fn claim(server: &TestServer, runner_token: &str, job: JobId) -> String {
    let runner = client(server, runner_token);
    let me = match runner.runners().get(api::Ref::Name("r".into())).await {
        Ok(r) => r,
        Err(_) => runner
            .runners()
            .create(&api::CreateRunner {
                name: "r".into(),
                metadata: Default::default(),
            })
            .await
            .unwrap(),
    };
    http_claim_running(&runner, job, me.id).await;
    attenuate_for_job(runner_token, job.0, SystemTime::now()).unwrap()
}

async fn mint(server: &TestServer, token: &str, job: JobId, req: &CreateIdToken) -> String {
    client(server, token)
        .jobs()
        .id_token(job, req)
        .await
        .unwrap()
        .token
}

#[sqlx::test]
async fn db_jobs_get_verifiable_id_tokens_with_server_set_claims(pool: PgPool) {
    let (key, key_path) = key_file();
    let server = spawn_test_server_with(pool, |c| {
        c.oidc = Some(IdTokenConfig {
            max_lifetime_secs: 900,
            ..IdTokenConfig::new(key_path)
        });
    })
    .await;
    let url = server.url.clone();
    let admin = server.admin_token.clone();

    // Discovery: unauthenticated, cacheable, and the JWKS holds the key.
    let r = call(
        &url,
        Method::GET,
        "/.well-known/openid-configuration",
        None,
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["issuer"], url.as_str());
    assert_eq!(r.body["jwks_uri"], format!("{url}/.well-known/jwks"));
    assert_eq!(r.headers["cache-control"], "public, max-age=300");
    let jwks: Jwks = client(&server, &admin).jwks().await.unwrap();
    assert_eq!(jwks.keys.len(), 1);
    assert_eq!(jwks.keys[0].kid, key.kid());

    // A webhook runs the deploy spec, and a runner claims the run's job.
    let r = post(
        &server,
        "/api/v1/projects/default/job_specs",
        &admin,
        json!({"name": "deploy", "program": DEPLOY}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let spec_id = r.body["id"].as_i64().unwrap();
    let r = post(
        &server,
        "/api/v1/projects/default/webhooks",
        &admin,
        json!({"name": "push", "spec": "deploy", "args": "{'branch': body.ref}",
               "verify": {"kind": "none"}}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let webhook_id = r.body["id"].as_i64().unwrap();
    let r = call(
        &url,
        Method::POST,
        "/hooks/default/push",
        None,
        Some(json!({"ref": "release"})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let job = JobId(r.body["job_id"].as_i64().unwrap());
    let runner_token = server.mint(Role::Runner, Some("r"));
    let job_token = claim(&server, &runner_token, job).await;

    // Only the job's own token may mint.
    let user = server.mint(Role::User, None);
    for token in [&admin, &user, &runner_token] {
        let r = post(&server, &mint_path(job), token, json!({})).await;
        assert_eq!((r.status, r.code()), (403, "MCI-2016"), "{}", r.body);
    }
    let r = post(
        &server,
        &mint_path(job),
        &job_token,
        json!({"lifetime_secs": 901}),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["details"]["violations"][0]["code"], "MCI-1040");
    let r = post(
        &server,
        &mint_path(job),
        &job_token,
        json!({"audience": ""}),
    )
    .await;
    assert_eq!(r.body["details"]["violations"][0]["code"], "MCI-1039");

    // The default token.
    let token = mint(
        &server,
        &job_token,
        job,
        &CreateIdToken {
            task: Some(TaskKey::new("a").unwrap()),
            ..Default::default()
        },
    )
    .await;
    let c: IdTokenClaims = verify_id_token(&jwks, &token, SystemTime::now()).unwrap();
    assert_eq!(c.iss, url);
    assert_eq!(c.aud, format!("{url}/projects/default"));
    assert_eq!(c.sub, "project:default:spec:deploy:trigger:webhook:push");
    assert_eq!(c.exp - c.iat, 300);
    assert_eq!((c.job_id, c.root_job_id, c.parent_job_id), (job, job, None));
    assert_eq!(c.project, "default");
    assert_eq!(c.trigger, RootTrigger::Webhook);
    assert_eq!(c.trigger_name.as_deref(), Some("push"));
    assert_eq!(c.trigger_id, Some(webhook_id));
    assert_eq!(c.created_by, Some(format!("webhook:{webhook_id}")));
    let run = c.run.as_ref().expect("run claims");
    assert_eq!((run.spec.as_str(), run.spec_id.0), ("deploy", spec_id));
    assert_eq!((run.spec_revision, run.run_number), (1, 1));
    assert_eq!(run.run_trigger, RunTriggerKind::Webhook);
    assert_eq!(run.run_args["branch"], "release");
    assert_eq!(c.runner_name, "r");

    // A chosen audience and lifetime.
    let token = mint(
        &server,
        &job_token,
        job,
        &CreateIdToken {
            audience: Some("sts.amazonaws.com".into()),
            lifetime_secs: Some(900),
            task: None,
        },
    )
    .await;
    let c = verify_id_token(&jwks, &token, SystemTime::now()).unwrap();
    assert_eq!((c.aud.as_str(), c.exp - c.iat), ("sts.amazonaws.com", 900));

    // A child the job creates joins the run, and has its root's trigger.
    let r = post(
        &server,
        "/api/v1/projects/default/jobs",
        &job_token,
        json!({"tasks": [{"id": "b", "cmds": ["true"]}]}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let child = JobId(r.body["id"].as_i64().unwrap());
    let child_token = claim(&server, &runner_token, child).await;
    let c = verify_id_token(
        &jwks,
        &mint(&server, &child_token, child, &CreateIdToken::default()).await,
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(
        (c.job_id, c.parent_job_id, c.root_job_id),
        (child, Some(job), job)
    );
    assert_eq!(c.sub, "project:default:spec:deploy:trigger:webhook:push");
    assert_eq!(c.created_by, Some(format!("webhook:{webhook_id}")));

    // A project template changes the subject; a bad one is refused.
    let project = call(
        &url,
        Method::GET,
        "/api/v1/projects/default",
        Some(&admin),
        None,
    )
    .await;
    let project_id = project.body["id"].as_i64().unwrap();
    let mut body = project.body.clone();
    body["id_token_sub"] = json!(["project_id", "nope"]);
    let r = call(
        &url,
        Method::PUT,
        "/api/v1/projects/default",
        Some(&admin),
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["details"]["violations"][0]["code"], "MCI-1041");
    body["id_token_sub"] = json!(["project_id", "run_args.branch"]);
    let r = call(
        &url,
        Method::PUT,
        "/api/v1/projects/default",
        Some(&admin),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let c = verify_id_token(
        &jwks,
        &mint(&server, &job_token, job, &CreateIdToken::default()).await,
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(
        c.sub,
        format!("project_id:{project_id}:run_args.branch:release")
    );

    // The audit list: anyone who can read the job, oldest first, never the token.
    let r = call(&url, Method::GET, &mint_path(job), Some(&user), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{}", r.body);
    assert_eq!(items[0]["task"], "a");
    assert_eq!(
        items[0]["sub"],
        "project:default:spec:deploy:trigger:webhook:push"
    );
    assert_eq!(items[1]["audience"], "sts.amazonaws.com");
    assert_eq!(
        items[2]["sub"],
        format!("project_id:{project_id}:run_args.branch:release")
    );
    assert!(items.iter().all(|i| i.get("token").is_none()));
    let list = client(&server, &admin)
        .jobs()
        .id_tokens(child)
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
}

#[sqlx::test]
async fn db_plain_jobs_have_manual_roots(pool: PgPool) {
    let (_, key_path) = key_file();
    let server = spawn_test_server_with(pool, |c| {
        c.oidc = Some(IdTokenConfig::new(key_path));
    })
    .await;
    let admin = server.admin_token.clone();
    let r = post(
        &server,
        "/api/v1/projects/default/jobs",
        &admin,
        json!({"tasks": [{"id": "a", "cmds": ["true"]}]}),
    )
    .await;
    let job = JobId(r.body["id"].as_i64().unwrap());

    let runner_token = server.mint(Role::Runner, Some("r"));
    let job_token = claim(&server, &runner_token, job).await;
    let jwks = client(&server, &admin).jwks().await.unwrap();
    let c = verify_id_token(
        &jwks,
        &mint(&server, &job_token, job, &CreateIdToken::default()).await,
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(c.sub, "project:default:spec:none:trigger:manual");
    assert_eq!(c.trigger, RootTrigger::Manual);
    assert_eq!(c.created_by.as_deref(), Some("token:admin"));
    assert!(c.run.is_none());
}

#[sqlx::test]
async fn db_id_tokens_are_off_without_a_key(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = server.admin_token.clone();
    for path in ["/.well-known/openid-configuration", "/.well-known/jwks"] {
        let r = call(&server.url, Method::GET, path, None, None).await;
        assert_eq!(r.status, 404, "{path}");
    }
    let r = post(
        &server,
        "/api/v1/projects/default/jobs",
        &admin,
        json!({"tasks": [{"id": "a", "cmds": ["true"]}]}),
    )
    .await;
    let job = JobId(r.body["id"].as_i64().unwrap());
    let r = post(&server, &mint_path(job), &admin, json!({})).await;
    assert_eq!((r.status, r.code()), (501, "MCI-3035"), "{}", r.body);
}

/// An issuer override (D248) names the tokens and the discovery document, which points at the
/// JWKS beside the issuer rather than the server, and sets the default audience.
#[sqlx::test]
async fn db_an_issuer_override_names_the_tokens(pool: PgPool) {
    let (_, key_path) = key_file();
    let issuer = "https://oidc.example.com/metor-ci";
    let server = spawn_test_server_with(pool, |c| {
        c.oidc = Some(IdTokenConfig {
            issuer: Some(issuer.into()),
            ..IdTokenConfig::new(key_path)
        });
    })
    .await;
    let admin = server.admin_token.clone();
    let doc = client(&server, &admin)
        .openid_configuration()
        .await
        .unwrap();
    assert_eq!(doc.issuer, issuer);
    assert_eq!(doc.jwks_uri, format!("{issuer}/.well-known/jwks"));

    let r = post(
        &server,
        "/api/v1/projects/default/jobs",
        &admin,
        json!({"tasks": [{"id": "a", "cmds": ["true"]}]}),
    )
    .await;
    let job = JobId(r.body["id"].as_i64().unwrap());
    let runner_token = server.mint(Role::Runner, Some("r"));
    let job_token = claim(&server, &runner_token, job).await;
    let jwks = client(&server, &admin).jwks().await.unwrap();
    let c = verify_id_token(
        &jwks,
        &mint(&server, &job_token, job, &CreateIdToken::default()).await,
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(c.iss, issuer);
    assert_eq!(c.aud, format!("{issuer}/projects/default"));
}

/// An optional gate is its jobs' root: their tokens name the gate and who submitted it, while a
/// required gate's jobs keep the run's claims (D299).
#[sqlx::test]
async fn db_gates_name_themselves_and_who_submitted(pool: PgPool) {
    let (_, key_path) = key_file();
    let server = spawn_test_server_with(pool, |c| {
        c.oidc = Some(IdTokenConfig::new(key_path));
    })
    .await;
    let admin = server.admin_token.clone();
    let user = server.mint(Role::User, None);
    let program = "def ship():\n    return job('ship', [task('t', 'true')])\n\
                   def main():\n    return [gate('Check', ship), gate('Deploy', ship, optional = True)]";
    let r = post(
        &server,
        "/api/v1/projects/default/job_specs",
        &admin,
        json!({"name": "release", "program": program}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let run = post(
        &server,
        "/api/v1/projects/default/job_specs/release/runs",
        &admin,
        json!({"args": {}}),
    )
    .await;
    assert_eq!(run.status, 201, "{}", run.body);
    let gates: Vec<i64> = serde_json::from_value(run.body["run"]["jobs"].clone()).unwrap();
    let runner_token = server.mint(Role::Runner, Some("r"));
    let jwks = client(&server, &admin).jwks().await.unwrap();

    let mut claims = Vec::new();
    for gate in &gates {
        let made = client(&server, &user)
            .jobs()
            .submit_gate(JobId(*gate), Default::default())
            .await
            .unwrap();
        let token = claim(&server, &runner_token, made.jobs[0]).await;
        let jwt = mint(&server, &token, made.jobs[0], &CreateIdToken::default()).await;
        claims.push(verify_id_token(&jwks, &jwt, SystemTime::now()).unwrap());
    }
    let [check, deploy] = &claims[..] else {
        panic!("two gates")
    };
    assert_eq!(check.trigger, RootTrigger::Manual);
    assert_eq!(check.created_by.as_deref(), Some("token:admin"));
    assert_eq!(check.run.as_ref().unwrap().spec, "release");
    assert_eq!(check.sub, "project:default:spec:release:trigger:manual");

    assert_eq!(deploy.trigger, RootTrigger::Gate);
    assert_eq!(deploy.trigger_name.as_deref(), Some("Deploy"));
    assert_eq!(deploy.trigger_id, Some(gates[1]));
    assert_eq!(deploy.root_job_id, JobId(gates[1]));
    assert_eq!(deploy.created_by.as_deref(), Some("token:user"));
    assert_eq!(deploy.run, None);
    assert_eq!(deploy.sub, "project:default:spec:none:trigger:gate:Deploy");
}
