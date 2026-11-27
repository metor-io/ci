#![allow(dead_code)]

use metor_ci_server::db::Migrator;
use metor_ci_server::db::tx::{MutationTx, with_retry};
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
    model::job::create(MutationTx::begin(db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
}

pub async fn new_runner(db: &DatabaseConnection, name: &str) -> Object<Runner> {
    let req = CreateRunner {
        name: name.into(),
        metadata: Default::default(),
    };
    model::runner::create(
        MutationTx::begin(db).await.unwrap(),
        RunnerCreator::Admin,
        req,
    )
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
        finished_at: Default::default(),
        artifacts: vec![],
    }
}

pub fn failed() -> TaskState {
    TaskState::Failed {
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
