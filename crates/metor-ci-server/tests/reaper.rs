//! Plan 03 §10: the reaper and the event pruner.

mod common;

use std::time::Duration;

use chrono::TimeDelta;
use common::*;
use metor_ci_auth::Role;
use metor_ci_server::db::sql;
use metor_ci_server::db::{ObjectQueries, with_retry};
use metor_ci_server::model;
use metor_ci_server::tasks::prune::prune_once;
use metor_ci_server::tasks::reaper::reap_once;
use metor_ci_server::testing::spawn_test_server_with;
use metor_ci_types::*;
use sqlx::PgPool;

const STALE: TimeDelta = TimeDelta::seconds(60);

async fn running_job(db: &PgPool, r: RunnerId, deps: &[JobId]) -> Object<Job> {
    let job = new_job(db, deps).await;
    update_job(db, Actor::Runner(r), &job, |j| {
        j.state = JobState::Running {
            runner_id: r,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap()
}

fn is_runner_lost(s: &JobState) -> bool {
    matches!(
        s,
        JobState::Failed {
            reason: JobFailure::RunnerLost,
            ..
        }
    )
}

#[sqlx::test(migrations = false)]
async fn db_stale_runner_jobs_failed_runner_lost(pool: PgPool) {
    let server = spawn_test_server_with(pool.clone(), |c| {
        c.reaper_interval_secs = 1;
        c.runner_stale_after_secs = 30;
    })
    .await;
    let admin = client(&server, &server.admin_token);
    let stale_c = client(&server, &server.mint(Role::Runner, Some("stale")));
    let fresh_c = client(&server, &server.mint(Role::Runner, Some("fresh")));
    let stale = stale_c
        .runners()
        .register("stale", Default::default())
        .await
        .unwrap();
    let fresh = fresh_c
        .runners()
        .register("fresh", Default::default())
        .await
        .unwrap();
    let req = create_job(&[("a", &[]), ("b", &["a"])], &[]);
    let lost = admin.project("default").jobs().create(&req).await.unwrap();
    let kept = admin.project("default").jobs().create(&req).await.unwrap();
    http_claim_running(&stale_c, lost.id, stale.id).await;
    http_claim_running(&fresh_c, kept.id, fresh.id).await;
    make_stale(&pool, stale.id).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let reaped = loop {
        let j = admin.project("default").jobs().get(lost.id).await.unwrap();
        if j.spec.state.is_terminal() {
            break j;
        }
        assert!(tokio::time::Instant::now() < deadline, "job not reaped");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        is_runner_lost(&reaped.spec.state),
        "{:?}",
        reaped.spec.state
    );
    assert_eq!(reaped.spec.state.ran_by(), Some(stale.id));
    assert!(reaped.spec.state.started_at().is_some());
    assert!(
        reaped.spec.tasks.iter().all(|t| t.state.is_terminal()),
        "tasks finalized: {:?}",
        reaped.spec.tasks
    );
    // Give the loop another tick: the fresh runner's job is left alone.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let kept = admin.project("default").jobs().get(kept.id).await.unwrap();
    assert!(matches!(kept.spec.state, JobState::Running { .. }));
}

#[sqlx::test(migrations = false)]
async fn db_missing_runner_job_reaped(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "gone").await;
    let job = running_job(&db, r.id, &[]).await;
    // The runner row vanishes behind the server's back (D44.1 normally prevents this).
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(r.id.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(reap_once(&db, STALE).await.unwrap(), Some(vec![job.id]));
    let j = db.get::<Job>(job.id).await.unwrap();
    assert!(is_runner_lost(&j.spec.state));
}

#[sqlx::test(migrations = false)]
async fn db_heartbeat_after_scan_spares_job(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let job = running_job(&db, r.id, &[]).await;
    make_stale(&pool, r.id).await;
    // The scan sees the job ...
    let victims: Vec<(i64,)> = sqlx::query_as(sql::REAPER_VICTIMS)
        .bind(STALE.as_seconds_f64())
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(victims, vec![(job.id.0,)]);
    // ... then a heartbeat lands before the per-job transaction locks it.
    let runner = model::runner::get(&db, &api::Ref::Id(r.id)).await.unwrap();
    with_retry(&db, |tx| {
        let p = put(&runner);
        async move { model::runner::update(tx, &Actor::Runner(r.id), &api::Ref::Id(r.id), p).await }
    })
    .await
    .unwrap();
    let reaped = with_retry(&db, |tx| model::job::reap(tx, job.id, STALE))
        .await
        .unwrap();
    assert!(!reaped, "the locked re-check sees the heartbeat");
    let j = db.get::<Job>(job.id).await.unwrap();
    assert!(matches!(j.spec.state, JobState::Running { .. }));
    assert_eq!(j.version, job.version);
    assert_eq!(reap_once(&db, STALE).await.unwrap(), Some(vec![]));
}

#[sqlx::test(migrations = false)]
async fn db_reap_skips_dependents(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let job = running_job(&db, r.id, &[]).await;
    let dep = new_job(&db, &[job.id]).await;
    let dep2 = new_job(&db, &[dep.id]).await;
    let other = new_job(&db, &[]).await;
    assert_eq!(dep.spec.state, JobState::Blocked);
    assert_eq!(dep2.spec.state, JobState::Blocked);
    make_stale(&pool, r.id).await;

    assert_eq!(reap_once(&db, STALE).await.unwrap(), Some(vec![job.id]));
    let j = db.get::<Job>(job.id).await.unwrap();
    assert!(is_runner_lost(&j.spec.state));
    for d in [dep.id, dep2.id] {
        let d = db.get::<Job>(d).await.unwrap();
        assert!(
            matches!(d.spec.state, JobState::Skipped { .. }),
            "{:?}",
            d.spec.state
        );
    }
    let other = db.get::<Job>(other.id).await.unwrap();
    assert_eq!(other.spec.state, JobState::Pending);
    // Reaping again is a no-op and writes nothing.
    let n = events_for(&pool, job.id.0).await.len();
    assert_eq!(reap_once(&db, STALE).await.unwrap(), Some(vec![]));
    assert_eq!(events_for(&pool, job.id.0).await.len(), n);
}

#[sqlx::test(migrations = false)]
async fn db_two_reapers_single_sweep(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let jobs = vec![
        running_job(&db, r.id, &[]).await.id,
        running_job(&db, r.id, &[]).await.id,
        running_job(&db, r.id, &[]).await.id,
    ];
    make_stale(&pool, r.id).await;

    // Another replica holds the reaper lock: this one skips the sweep entirely.
    let mut other = pool.acquire().await.unwrap();
    let (got,): (bool,) = sqlx::query_as(sql::TRY_ADVISORY_LOCK)
        .bind(sql::REAPER_KEY)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    assert!(got);
    assert_eq!(reap_once(&db, STALE).await.unwrap(), None);
    for id in &jobs {
        let j = db.get::<Job>(*id).await.unwrap();
        assert!(matches!(j.spec.state, JobState::Running { .. }));
    }
    // The pruner's lock is independent of the reaper's.
    let mut third = pool.acquire().await.unwrap();
    let (got,): (bool,) = sqlx::query_as(sql::TRY_ADVISORY_LOCK)
        .bind(sql::PRUNE_KEY)
        .fetch_one(&mut *third)
        .await
        .unwrap();
    assert!(got);
    sqlx::query(sql::ADVISORY_UNLOCK)
        .bind(sql::PRUNE_KEY)
        .execute(&mut *third)
        .await
        .unwrap();
    sqlx::query(sql::ADVISORY_UNLOCK)
        .bind(sql::REAPER_KEY)
        .execute(&mut *other)
        .await
        .unwrap();

    // Two concurrent sweeps: every job is reaped exactly once between them.
    let (a, b) = tokio::join!(reap_once(&db, STALE), reap_once(&db, STALE));
    let mut reaped: Vec<JobId> = a.unwrap().into_iter().chain(b.unwrap()).flatten().collect();
    reaped.sort();
    assert_eq!(reaped, jobs);
    for id in &jobs {
        let failed = sqlx::query_as::<_, (i64,)>(
            "SELECT count(*) FROM events WHERE object_id = $1 AND payload->'state'->>'state' = 'failed'",
        )
        .bind(id.0)
        .fetch_one(&pool)
        .await
        .unwrap()
        .0;
        assert_eq!(failed, 1, "job {id} finalized once");
    }
    // The lock was released after the sweep.
    let (got,): (bool,) = sqlx::query_as(sql::TRY_ADVISORY_LOCK)
        .bind(sql::REAPER_KEY)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    assert!(got, "sweepers unlock when done");
}

async fn watermark(pool: &PgPool) -> i64 {
    sqlx::query_as::<_, (i64,)>("SELECT pruned_through FROM event_watermark")
        .fetch_one(pool)
        .await
        .unwrap()
        .0
}

#[sqlx::test(migrations = false)]
async fn db_prune_advances_watermark(pool: PgPool) {
    let db = db(pool.clone()).await;
    let old: Vec<_> = futures_util::future::join_all((0..3).map(|_| new_job(&db, &[]))).await;
    let young = new_job(&db, &[]).await;
    let old_max = old.iter().map(|j| j.version).max().unwrap();
    sqlx::query("UPDATE events SET created_at = now() - interval '100 hours' WHERE seq <= $1")
        .bind(old_max)
        .execute(&pool)
        .await
        .unwrap();
    // More than one batch of synthetic old events above the real ones.
    let base = young.version + 1_000;
    sqlx::query(
        "INSERT INTO events (seq, object_type, object_id, op, payload, created_at) \
         SELECT g, 'job', 0, 'update', '{}', now() - interval '100 hours' \
         FROM generate_series($1::bigint, $1::bigint + 10049) g",
    )
    .bind(base)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(watermark(&pool).await, 0);

    let retention = Duration::from_secs(72 * 3600);
    let n = prune_once(&pool, retention).await.unwrap();
    let expected_old = sqlx::query_as::<_, (i64,)>("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap()
        .0;
    assert_eq!(expected_old, 1, "only the young event survives");
    assert_eq!(n, old.len() as u64 + 10_050);
    assert_eq!(watermark(&pool).await, base + 10_049);
    assert_eq!(events_for(&pool, young.id.0).await.len(), 1);

    // Idempotent; the watermark never moves backwards.
    assert_eq!(prune_once(&pool, retention).await.unwrap(), 0);
    assert_eq!(watermark(&pool).await, base + 10_049);
}

#[sqlx::test(migrations = false)]
async fn db_prune_loop_runs(pool: PgPool) {
    let server = spawn_test_server_with(pool.clone(), |c| {
        c.prune_interval_secs = 1;
        c.event_retention_hours = 0;
    })
    .await;
    let admin = client(&server, &server.admin_token);
    let job = admin
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while watermark(&pool).await < job.version {
        assert!(tokio::time::Instant::now() < deadline, "pruner never ran");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(events_for(&pool, job.id.0).await.is_empty());
}
