//! Task logs: append, read, tail (plan 03 §8, §12 "logs").

mod common;

use std::time::Duration;

use common::*;
use futures_util::StreamExt;
use metor_ci_auth::Role;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::api::LogChunk;
use metor_ci_types::*;
use sea_orm::{DatabaseConnection, SqlxPostgresConnector};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::time::timeout;

struct Fx {
    server: TestServer,
    db: DatabaseConnection,
    pool: PgPool,
    job: Object<Job>,
    runner: Object<Runner>,
    token: String,
}

/// A server, runner `a` and a job it runs with task `a` started.
async fn fx(pool: PgPool) -> Fx {
    let server = spawn_test_server(pool.clone()).await;
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    let runner = new_runner(&db, "a").await;
    let r = runner.id;
    let job = new_job(&db, &[]).await;
    let job = update_job(&db, Actor::Runner(r), &job, |j| {
        j.state = JobState::Running {
            runner_id: r,
            started_at: Default::default(),
        };
        j.task_mut("a").unwrap().state = TaskState::Running {
            started_at: Default::default(),
        };
    })
    .await
    .unwrap();
    let token = server.mint(Role::Runner, Some("a"));
    Fx {
        server,
        db,
        pool,
        job,
        runner,
        token,
    }
}

impl Fx {
    fn url(&self, task: &str) -> String {
        format!(
            "{}/api/v1/jobs/{}/tasks/{task}/logs",
            self.server.url, self.job.id
        )
    }

    async fn post(&self, token: &str, task: &str, body: Value) -> (u16, Value) {
        let resp = reqwest::Client::new()
            .post(self.url(task))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        (resp.status().as_u16(), resp.json().await.unwrap())
    }

    async fn append(&self, seqs: std::ops::Range<i32>) -> (u16, Value) {
        let chunks: Vec<Value> = seqs
            .map(|s| json!({"seq": s, "stream": "stdout", "data": format!("line {s}\n")}))
            .collect();
        self.post(&self.token, "a", json!({ "chunks": chunks }))
            .await
    }

    async fn finish_task(&mut self, key: &str) {
        let r = self.runner.id;
        self.job = update_job(&self.db, Actor::Runner(r), &self.job, |j| {
            j.task_mut(key).unwrap().state = succeeded()
        })
        .await
        .unwrap();
    }

    fn client(&self) -> metor_ci_client::Client {
        metor_ci_client::Client::new(&self.server.url, &self.server.admin_token).unwrap()
    }

    async fn stored(&self) -> Vec<i32> {
        sqlx::query_scalar("SELECT seq FROM log_chunks WHERE job_id = $1 ORDER BY seq")
            .bind(self.job.id.0)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test(migrations = false)]
async fn db_append_owner_ok(pool: PgPool) {
    let f = fx(pool).await;
    let (status, body) = f.append(0..3).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted_through"], 2);
    let page = f
        .client()
        .logs(f.job.id, TaskKey::new("a").unwrap())
        .read(&Default::default())
        .await
        .unwrap();
    let seqs: Vec<i32> = page.chunks.iter().map(|c| c.seq).collect();
    assert_eq!(seqs, [0, 1, 2]);
    assert_eq!(page.chunks[1].data, "line 1\n");
    assert_eq!((page.next_after, page.complete), (Some(2), false));
}

#[sqlx::test(migrations = false)]
async fn db_append_other_403(pool: PgPool) {
    let f = fx(pool).await;
    new_runner(&f.db, "b").await;
    let other = f.server.mint(Role::Runner, Some("b"));
    let body = json!({"chunks": [{"seq": 0, "stream": "stdout", "data": "x"}]});
    let (status, err) = f.post(&other, "a", body.clone()).await;
    assert_eq!((status, err["name"].as_str()), (403, Some("forbidden")));
    let (status, _) = f.post(&f.server.admin_token, "a", body).await;
    assert_eq!(status, 403);
    assert!(f.stored().await.is_empty());
}

#[sqlx::test(migrations = false)]
async fn db_append_after_task_terminal_409(pool: PgPool) {
    let mut f = fx(pool).await;
    assert_eq!(f.append(0..1).await.0, 200);
    f.finish_task("a").await;
    let (status, err) = f.append(1..2).await;
    assert_eq!(status, 409);
    assert_eq!(err["name"], "task_terminal");
    assert_eq!(err["details"]["state"], "succeeded");
}

#[sqlx::test(migrations = false)]
async fn db_retry_idempotent(pool: PgPool) {
    let f = fx(pool).await;
    assert_eq!(f.append(0..2).await, (200, json!({"accepted_through": 1})));
    assert_eq!(f.append(0..2).await, (200, json!({"accepted_through": 1})));
    // A retry that overlaps and extends.
    assert_eq!(f.append(1..4).await, (200, json!({"accepted_through": 3})));
    assert_eq!(f.stored().await, [0, 1, 2, 3]);
}

#[sqlx::test(migrations = false)]
async fn db_conflicting_retry_409(pool: PgPool) {
    let f = fx(pool).await;
    assert_eq!(f.append(0..2).await.0, 200);
    let body = json!({"chunks": [{"seq": 1, "stream": "stderr", "data": "line 1\n"}]});
    let (status, err) = f.post(&f.token, "a", body).await;
    assert_eq!(
        (status, err["name"].as_str()),
        (409, Some("log_seq_conflict"))
    );
    assert_eq!(err["details"]["seq"], 1);
    // A seq below the max that was never written is a conflict too, not a late insert.
    assert_eq!(f.append(5..6).await.0, 200);
    let (status, _) = f.append(3..4).await;
    assert_eq!(status, 409);
}

async fn collect_tail(
    client: metor_ci_client::Client,
    job: JobId,
    after: Option<i32>,
) -> Vec<LogChunk> {
    let tail = client.logs(job, TaskKey::new("a").unwrap()).tail(after);
    timeout(Duration::from_secs(60), tail.map(|c| c.unwrap()).collect())
        .await
        .expect("tail ended with eof")
}

#[sqlx::test(migrations = false)]
async fn db_tail_streams_then_eof(pool: PgPool) {
    let mut f = fx(pool).await;
    assert_eq!(f.append(0..2).await.0, 200);
    let tail = tokio::spawn(collect_tail(f.client(), f.job.id, None));
    let late = tokio::spawn(collect_tail(f.client(), f.job.id, Some(2)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(f.append(2..5).await.0, 200);
    tokio::time::sleep(Duration::from_millis(200)).await;
    f.finish_task("a").await;
    let got: Vec<i32> = tail.await.unwrap().iter().map(|c| c.seq).collect();
    assert_eq!(got, [0, 1, 2, 3, 4]);
    let got: Vec<i32> = late.await.unwrap().iter().map(|c| c.seq).collect();
    assert_eq!(got, [3, 4]);
    // An already terminal task: backlog then eof at once.
    let again: Vec<i32> = collect_tail(f.client(), f.job.id, None)
        .await
        .iter()
        .map(|c| c.seq)
        .collect();
    assert_eq!(again, [0, 1, 2, 3, 4]);
}

#[sqlx::test(migrations = false)]
async fn db_tail_no_gap_concurrent_appends(pool: PgPool) {
    let mut f = fx(pool).await;
    let mut tails = vec![tokio::spawn(collect_tail(f.client(), f.job.id, None))];
    let mut next = 0;
    for round in 0..200 {
        let n = 1 + round % 5;
        assert_eq!(f.append(next..next + n).await.0, 200);
        next += n;
        if round % 50 == 25 {
            tails.push(tokio::spawn(collect_tail(f.client(), f.job.id, None)));
        }
    }
    f.finish_task("a").await;
    let all = f.stored().await;
    assert_eq!(all, (0..next).collect::<Vec<_>>());
    for t in tails {
        let got: Vec<i32> = t.await.unwrap().iter().map(|c| c.seq).collect();
        assert_eq!(got, all);
    }
}

#[sqlx::test(migrations = false)]
async fn db_job_delete_removes_logs(pool: PgPool) {
    let mut f = fx(pool).await;
    assert_eq!(f.append(0..3).await.0, 200);
    f.finish_task("a").await;
    let r = f.runner.id;
    f.job = update_job(&f.db, Actor::Runner(r), &f.job, |j| {
        j.task_mut("b").unwrap().state = TaskState::Running {
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    f.finish_task("b").await;
    assert!(f.job.spec.state.is_terminal());
    f.client().jobs().delete(f.job.id).await.unwrap();
    assert!(f.stored().await.is_empty());
    let resp = reqwest::Client::new()
        .get(f.url("a"))
        .bearer_auth(&f.server.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[sqlx::test(migrations = false)]
async fn db_oversized_413(pool: PgPool) {
    let f = fx(pool).await;
    let big = "x".repeat(api::logs::MAX_CHUNK_BYTES + 1);
    let (status, err) = f
        .post(
            &f.token,
            "a",
            json!({"chunks": [{"seq": 0, "stream": "stdout", "data": big}]}),
        )
        .await;
    assert_eq!(
        (status, err["name"].as_str()),
        (413, Some("payload_too_large"))
    );
    assert_eq!(err["details"]["limit_bytes"], api::logs::MAX_CHUNK_BYTES);
    let (status, _) = f.append(0..257).await;
    assert_eq!(status, 413);
    let (status, err) = f
        .post(
            &f.token,
            "a",
            json!({"chunks": [{"seq": 0, "stream": "stdout", "data": "a\u{0}b"}]}),
        )
        .await;
    assert_eq!((status, err["name"].as_str()), (400, Some("bad_request")));
    assert!(f.stored().await.is_empty());
}

#[sqlx::test(migrations = false)]
async fn db_job_token_cannot_append(pool: PgPool) {
    let f = fx(pool).await;
    let job_token =
        metor_ci_auth::attenuate_for_job(&f.token, f.job.id.0, std::time::SystemTime::now())
            .unwrap();
    let (status, err) = f.append(0..0).await;
    assert_eq!(status, 400, "{err}");
    let body = json!({"chunks": [{"seq": 0, "stream": "stdout", "data": "x"}]});
    let (status, err) = f.post(&job_token, "a", body).await;
    assert_eq!((status, err["name"].as_str()), (403, Some("forbidden")));
    assert!(f.stored().await.is_empty());
    // It may still read.
    let resp = reqwest::Client::new()
        .get(f.url("a"))
        .bearer_auth(&job_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}
