#![allow(dead_code)]

use metor_ci_server::db::Migrator;
use metor_ci_server::db::{Tx, with_retry};
use metor_ci_server::model;
use metor_ci_types::api::{CreateJob, CreateRunner, Put};
use metor_ci_types::*;
use sea_orm::{DatabaseConnection, SqlxPostgresConnector};
use sea_orm_migration::MigratorTrait;
use serde_json::json;
use sqlx::PgPool;

pub async fn db(pool: PgPool) -> DatabaseConnection {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool);
    Migrator::up(&db, None).await.unwrap();
    db
}

pub fn create_job(tasks: &[(&str, &[&str])], depends_on: &[JobId]) -> CreateJob {
    let tasks: Vec<_> = tasks
        .iter()
        .map(|(id, deps)| json!({"id": id, "cmds": ["true"], "depends_on": deps}))
        .collect();
    serde_json::from_value(json!({"name": "ci", "tasks": tasks, "depends_on": depends_on})).unwrap()
}

pub async fn new_job(db: &DatabaseConnection, depends_on: &[JobId]) -> Object<Job> {
    let req = create_job(&[("a", &[]), ("b", &["a"])], depends_on);
    model::job::create(Tx::begin(db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap()
}

pub async fn new_runner(db: &DatabaseConnection, name: &str) -> Object<Runner> {
    let req = CreateRunner {
        name: name.into(),
        metadata: Default::default(),
    };
    model::runner::create(Tx::begin(db).await.unwrap(), RunnerCreator::Admin, req)
        .await
        .unwrap()
}

pub fn put<T: Spec>(o: &Object<T>) -> Put<T> {
    Put::from(o)
}

pub async fn update_job(
    db: &DatabaseConnection,
    actor: Actor,
    job: &Object<Job>,
    f: impl Fn(&mut Job),
) -> Result<Object<Job>, metor_ci_server::ServerError> {
    let mut p = put(job);
    f(&mut p.spec);
    let id = job.id;
    with_retry(db, |tx| {
        let p = p.clone();
        async move { model::job::update(tx, &actor, id, p).await }
    })
    .await
}

/// Claims, starts and runs every task of `job` to completion with `outcome`.
pub async fn run_job(
    db: &DatabaseConnection,
    job: &Object<Job>,
    r: RunnerId,
    outcome: TaskState,
) -> Object<Job> {
    let mut job = update_job(db, Actor::Runner(r), job, |j| {
        j.state = JobState::Running {
            runner_id: r,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let keys: Vec<TaskKey> = job.spec.tasks.iter().map(|t| t.id.clone()).collect();
    for k in keys {
        if job.spec.task(k.as_str()).unwrap().state != TaskState::Pending {
            continue;
        }
        job = update_job(db, Actor::Runner(r), &job, |j| {
            j.task_mut(k.as_str()).unwrap().state = TaskState::Running {
                started_at: Default::default(),
            }
        })
        .await
        .unwrap();
        job = update_job(db, Actor::Runner(r), &job, |j| {
            j.task_mut(k.as_str()).unwrap().state = outcome.clone()
        })
        .await
        .unwrap();
    }
    job
}

pub fn succeeded() -> TaskState {
    TaskState::Succeeded {
        started_at: None,
        finished_at: Default::default(),
        artifacts: vec![],
    }
}

pub fn failed() -> TaskState {
    TaskState::Failed {
        started_at: None,
        reason: TaskFailure::ExitCode { code: 1 },
        finished_at: Default::default(),
        artifacts: vec![],
    }
}

pub async fn events_for(pool: &PgPool, id: i64) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT seq, op FROM events WHERE object_id = $1 ORDER BY seq")
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap()
}

// ---------- HTTP helpers (tests against `spawn_test_server`) ----------

/// A raw HTTP response: status, lowercase headers and the JSON body (`Null` if empty).
#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: serde_json::Value,
}

impl Resp {
    /// The registry id in an error body, such as `"MCI-2001"` (`""` for success bodies).
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
}

/// Sends one request. `token` is the bare token (no `Bearer `).
pub async fn call(
    base: &str,
    method: reqwest::Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> Resp {
    call_with(base, method, path, token, body, &[]).await
}

/// Like [`call`] with extra headers.
pub async fn call_with(
    base: &str,
    method: reqwest::Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
    headers: &[(&str, &str)],
) -> Resp {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let http = HTTP.get_or_init(reqwest::Client::new);
    let mut rb = http.request(method, format!("{base}{path}"));
    if let Some(t) = token {
        rb = rb.bearer_auth(t);
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    if let Some(b) = body {
        rb = rb.json(&b);
    }
    let resp = rb.send().await.expect("send");
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let text = resp.text().await.expect("body");
    let body = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    Resp {
        status,
        headers,
        body,
    }
}

/// Opens a WebSocket at `path` offering `protocols`, with `Authorization: Bearer` if `token` is
/// set, and closes it again. A successful upgrade has status 101.
pub async fn ws_upgrade(base: &str, path: &str, token: Option<&str>, protocols: &[&str]) -> Resp {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::{Error, http::HeaderValue};

    let url = format!("{}{path}", base.replace("http://", "ws://"));
    let mut req = url.into_client_request().unwrap();
    if let Some(t) = token {
        let v = HeaderValue::from_str(&format!("Bearer {t}")).unwrap();
        req.headers_mut().insert("authorization", v);
    }
    if !protocols.is_empty() {
        let v = HeaderValue::from_str(&protocols.join(", ")).unwrap();
        req.headers_mut().insert("sec-websocket-protocol", v);
    }
    let resp = match tokio_tungstenite::connect_async(req).await {
        Ok((mut sock, resp)) => {
            let _ = sock.close(None).await;
            resp
        }
        Err(Error::Http(resp)) => *resp,
        Err(e) => panic!("{path}: {e}"),
    };
    let body = resp.body().as_deref().map_or(serde_json::Value::Null, |b| {
        serde_json::from_slice(b).unwrap_or(serde_json::Value::Null)
    });
    Resp {
        status: resp.status().as_u16(),
        headers: resp.headers().clone(),
        body,
    }
}

/// A typed client for `server` with `token`.
pub fn client(
    server: &metor_ci_server::testing::TestServer,
    token: &str,
) -> metor_ci_client::Client {
    metor_ci_client::Client::new(&server.url, token).unwrap()
}

/// Claims `job` for runner `r` and moves it to `running`, through the runner's client.
pub async fn http_claim_running(
    runner: &metor_ci_client::Client,
    job: JobId,
    r: RunnerId,
) -> Object<Job> {
    let jobs = runner.jobs();
    let mut j = jobs.get(job).await.unwrap();
    j.spec.state = JobState::Claimed {
        runner_id: r,
        claimed_at: Default::default(),
    };
    let mut j = jobs.update(&j).await.unwrap();
    j.spec.state = JobState::Running {
        runner_id: r,
        started_at: Default::default(),
    };
    jobs.update(&j).await.unwrap()
}

/// Backdates a runner's `last_seen` so it is stale.
pub async fn make_stale(pool: &PgPool, runner: RunnerId) {
    sqlx::query("UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', '\"2000-01-01T00:00:00Z\"') WHERE id = $1")
        .bind(runner.0)
        .execute(pool)
        .await
        .unwrap();
}
