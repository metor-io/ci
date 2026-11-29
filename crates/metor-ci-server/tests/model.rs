//! Model-layer tests: the mutation pipeline, propagation, deletes and the reaper (plan 03 M1/M3/M6).

mod common;

use std::sync::Arc;

use chrono::TimeDelta;
use common::*;
use metor_ci_server::db::{ObjectQueries, Tx, with_retry};
use metor_ci_server::model;
use metor_ci_types::api::Ref;
use metor_ci_types::*;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn db_event_seq_equals_version_with_xid(pool: PgPool) {
    let db = db(pool.clone()).await;
    let job = new_job(&db, &[]).await;
    let (seq, xid): (i64, Option<String>) =
        sqlx::query_as("SELECT seq, xid::text FROM events WHERE object_id = $1")
            .bind(job.id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(seq, job.version);
    assert!(xid.is_some());
}

#[sqlx::test(migrations = false)]
async fn db_stale_version_409_with_current(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let claim = |j: &mut Job| {
        j.state = JobState::Claimed {
            runner_id: r.id,
            claimed_at: Default::default(),
        }
    };
    let won = update_job(&db, Actor::Runner(r.id), &job, claim)
        .await
        .unwrap();
    let err = update_job(&db, Actor::Runner(r.id), &job, claim)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::VersionConflict);
    let ServerError::Api(api) = err else { panic!() };
    assert_eq!(api.details["current"]["version"], won.version);
}

use metor_ci_server::ServerError;

#[sqlx::test(migrations = false)]
async fn db_missing_version_428(pool: PgPool) {
    let db = db(pool).await;
    let job = new_job(&db, &[]).await;
    let mut p = put(&job);
    p.version = None;
    let err = model::job::update(Tx::begin(&db).await.unwrap(), &Actor::Admin, job.id, p)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::PreconditionRequired);
}

#[sqlx::test(migrations = false)]
async fn db_server_overwrites_timestamps(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let bogus = "2000-01-01T00:00:00Z".parse().unwrap();
    let j = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Claimed {
            runner_id: r.id,
            claimed_at: bogus,
        }
    })
    .await
    .unwrap();
    let JobState::Claimed { claimed_at, .. } = j.spec.state else {
        panic!()
    };
    assert!(claimed_at > bogus + TimeDelta::days(9000));
}

#[sqlx::test(migrations = false)]
async fn db_touch_no_version_no_event_and_cas(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let touched = with_retry(&db, |tx| {
        let p = put(&r);
        async move { model::runner::update(tx, &Actor::Runner(r.id), &Ref::Id(r.id), p).await }
    })
    .await
    .unwrap();
    assert_eq!(touched.version, r.version);
    assert!(touched.spec.last_seen > r.spec.last_seen);
    assert_eq!(
        events_for(&pool, r.id.0).await.len(),
        1,
        "only the create event"
    );

    let mut stale = put(&r);
    stale.version = Some(r.version - 1);
    let err = model::runner::update(
        Tx::begin(&db).await.unwrap(),
        &Actor::Runner(r.id),
        &Ref::Id(r.id),
        stale,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), Code::VersionConflict);

    let mut changed = put(&touched);
    changed.spec.metadata.insert("os".into(), "linux".into());
    let c = model::runner::update(
        Tx::begin(&db).await.unwrap(),
        &Actor::Runner(r.id),
        &Ref::Name("box".into()),
        changed,
    )
    .await
    .unwrap();
    assert!(c.version > r.version);
    assert_eq!(events_for(&pool, r.id.0).await.len(), 2);
}

#[sqlx::test(migrations = false)]
async fn db_noop_put_no_write_no_event(pool: PgPool) {
    let db = db(pool.clone()).await;
    let job = new_job(&db, &[]).await;
    let same = update_job(&db, Actor::Admin, &job, |_| {}).await.unwrap();
    assert_eq!(same.version, job.version);
    assert_eq!(events_for(&pool, job.id.0).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn db_job_token_create_fills_parent(pool: PgPool) {
    let db = db(pool).await;
    let parent = new_job(&db, &[]).await;
    let req = create_job(&[("a", &[])], &[]);
    let child = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Job(parent.id), req)
        .await
        .unwrap()
        .into_job()
        .unwrap();
    assert_eq!(child.spec.parent, Some(parent.id));
}

#[sqlx::test(migrations = false)]
async fn db_validation_failure_rolls_back(pool: PgPool) {
    let db = db(pool.clone()).await;
    let req = create_job(&[("a", &["a"])], &[]);
    let err = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::TaskCycle);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM objects")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let req = create_job(&[("a", &[])], &[JobId(999)]);
    let err = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::UnknownJobDependency);
}

#[sqlx::test(migrations = false)]
async fn db_two_runners_racing_claim_one_wins(pool: PgPool) {
    let db = db(pool).await;
    let (a, b) = (new_runner(&db, "a").await, new_runner(&db, "b").await);
    for _ in 0..20 {
        let job = new_job(&db, &[]).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for r in [a.id, b.id] {
            let (db, job, barrier) = (db.clone(), job.clone(), barrier.clone());
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                update_job(&db, Actor::Runner(r), &job, |j| {
                    j.state = JobState::Claimed {
                        runner_id: r,
                        claimed_at: Default::default(),
                    }
                })
                .await
            }));
        }
        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.unwrap());
        }
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter_map(|r| r.as_ref().err())
                .next()
                .unwrap()
                .code(),
            Code::VersionConflict
        );
    }
}

#[sqlx::test(migrations = false)]
async fn db_create_state_by_dep_state(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let ok = run_job(&db, &new_job(&db, &[]).await, r.id, succeeded()).await;
    let bad = run_job(&db, &new_job(&db, &[]).await, r.id, failed()).await;
    let open = new_job(&db, &[]).await;
    assert_eq!(new_job(&db, &[ok.id]).await.spec.state, JobState::Pending);
    assert_eq!(new_job(&db, &[open.id]).await.spec.state, JobState::Blocked);
    let skipped = new_job(&db, &[ok.id, bad.id]).await;
    assert!(matches!(skipped.spec.state, JobState::Skipped { .. }));
    assert!(
        skipped
            .spec
            .tasks
            .iter()
            .all(|t| matches!(t.state, TaskState::Skipped { .. }))
    );
}

#[sqlx::test(migrations = false)]
async fn db_dep_success_unblocks_and_failure_skips_closure(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let root = new_job(&db, &[]).await;
    let child = new_job(&db, &[root.id]).await;
    let grandchild = new_job(&db, &[child.id]).await;
    let done = run_job(&db, &root, r.id, succeeded()).await;
    assert!(matches!(done.spec.state, JobState::Succeeded { .. }));
    assert_eq!(
        db.get::<Job>(child.id).await.unwrap().spec.state,
        JobState::Pending
    );
    assert_eq!(
        db.get::<Job>(grandchild.id).await.unwrap().spec.state,
        JobState::Blocked
    );

    let child = db.get::<Job>(child.id).await.unwrap();
    let failed_child = run_job(&db, &child, r.id, failed()).await;
    assert!(matches!(
        failed_child.spec.state,
        JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        }
    ));
    assert!(matches!(
        db.get::<Job>(grandchild.id).await.unwrap().spec.state,
        JobState::Skipped { .. }
    ));
}

#[sqlx::test(migrations = false)]
async fn db_diamond_waits_for_both(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let (a, b) = (new_job(&db, &[]).await, new_job(&db, &[]).await);
    let d = new_job(&db, &[a.id, b.id]).await;
    run_job(&db, &a, r.id, succeeded()).await;
    assert_eq!(
        db.get::<Job>(d.id).await.unwrap().spec.state,
        JobState::Blocked
    );
    run_job(&db, &b, r.id, succeeded()).await;
    assert_eq!(
        db.get::<Job>(d.id).await.unwrap().spec.state,
        JobState::Pending
    );
}

#[sqlx::test(migrations = false)]
async fn db_concurrent_dep_finishes_unblock_once(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    for _ in 0..10 {
        let (a, b) = (new_job(&db, &[]).await, new_job(&db, &[]).await);
        let d = new_job(&db, &[a.id, b.id]).await;
        let (h1, h2) = {
            let (db1, db2) = (db.clone(), db.clone());
            (
                tokio::spawn(async move { run_job(&db1, &a, r.id, succeeded()).await }),
                tokio::spawn(async move { run_job(&db2, &b, r.id, succeeded()).await }),
            )
        };
        h1.await.unwrap();
        h2.await.unwrap();
        assert_eq!(
            db.get::<Job>(d.id).await.unwrap().spec.state,
            JobState::Pending
        );
    }
}

#[sqlx::test(migrations = false)]
async fn db_cancel_pending_skips_dependents(pool: PgPool) {
    let db = db(pool).await;
    let job = new_job(&db, &[]).await;
    let dep = new_job(&db, &[job.id]).await;
    let c = update_job(&db, Actor::User, &job, |j| {
        j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: Default::default(),
        }
    })
    .await
    .unwrap();
    assert!(
        c.spec
            .tasks
            .iter()
            .all(|t| matches!(t.state, TaskState::Cancelled { .. }))
    );
    assert!(matches!(
        db.get::<Job>(dep.id).await.unwrap().spec.state,
        JobState::Skipped { .. }
    ));
}

#[sqlx::test(migrations = false)]
async fn db_cancel_running_via_cancelling_then_derived(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let job = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let job = update_job(&db, Actor::User, &job, |j| {
        j.state = JobState::Cancelling {
            started_at: None,
            runner_id: r.id,
            requested_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let done = update_job(&db, Actor::Runner(r.id), &job, |j| {
        for t in &mut j.tasks {
            t.state = TaskState::Cancelled {
                started_at: None,
                finished_at: Default::default(),
            };
        }
    })
    .await
    .unwrap();
    assert!(matches!(done.spec.state, JobState::Cancelled { .. }));
}

#[sqlx::test(migrations = false)]
async fn db_runner_abandon_finalizes_and_propagates(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let dep = new_job(&db, &[job.id]).await;
    let job = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let job = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.tasks[0].state = TaskState::Running {
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let lost = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::RunnerLost,
            finished_at: Default::default(),
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        lost.spec.tasks[0].state,
        TaskState::Failed {
            reason: TaskFailure::RunnerLost,
            ..
        }
    ));
    assert!(matches!(
        lost.spec.tasks[1].state,
        TaskState::Skipped { .. }
    ));
    assert!(matches!(
        db.get::<Job>(dep.id).await.unwrap().spec.state,
        JobState::Skipped { .. }
    ));
}

#[sqlx::test(migrations = false)]
async fn db_runner_self_fail_runner_error(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let job = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let err = TaskState::Failed {
        started_at: None,
        reason: TaskFailure::RunnerError {
            code: "MCI-4001".into(),
            message: "clone".into(),
        },
        finished_at: Default::default(),
        artifacts: vec![],
    };
    let done = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.tasks[0].state = err.clone()
    })
    .await
    .unwrap();
    assert!(matches!(
        done.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        }
    ));
}

#[sqlx::test(migrations = false)]
async fn db_delete_guards(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let err = model::job::delete(Tx::begin(&db).await.unwrap(), job.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::JobNotTerminal);

    let running = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let err = model::runner::delete(Tx::begin(&db).await.unwrap(), &Ref::Id(r.id), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::RunnerBusy);

    let done = run_job(&db, &running, r.id, succeeded()).await;
    let blocked_on_other = new_job(&db, &[]).await;
    let dependent = new_job(&db, &[done.id, blocked_on_other.id]).await;
    let err = model::job::delete(Tx::begin(&db).await.unwrap(), done.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::JobHasDependents);
    let ServerError::Api(api) = err else { panic!() };
    assert_eq!(api.details["ids"][0], dependent.id.0);

    let lone = run_job(&db, &new_job(&db, &[]).await, r.id, succeeded()).await;
    model::job::delete(Tx::begin(&db).await.unwrap(), lone.id, Some(lone.version))
        .await
        .unwrap();
    assert_eq!(
        events_for(&pool, lone.id.0).await.last().unwrap().1,
        "delete"
    );
    model::runner::delete(
        Tx::begin(&db).await.unwrap(),
        &Ref::Name("box".into()),
        None,
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_post_existing_runner_409(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let req = metor_ci_types::api::CreateRunner {
        name: "box".into(),
        metadata: Default::default(),
    };
    let err = model::runner::create(Tx::begin(&db).await.unwrap(), RunnerCreator::Admin, req)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::AlreadyExists);
    let ServerError::Api(api) = err else { panic!() };
    assert_eq!(api.details["id"], r.id.0);
}

#[sqlx::test(migrations = false)]
async fn db_reaper_fails_stale_runner_jobs(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "box").await;
    let job = new_job(&db, &[]).await;
    let job = update_job(&db, Actor::Runner(r.id), &job, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let reaped = model::job::reap(
        Tx::begin(&db).await.unwrap(),
        job.id,
        TimeDelta::seconds(60),
    )
    .await
    .unwrap();
    assert!(!reaped, "fresh runner is spared");
    sqlx::query("UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', '\"2000-01-01T00:00:00Z\"') WHERE id = $1")
        .bind(r.id.0)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        model::job::reap(
            Tx::begin(&db).await.unwrap(),
            job.id,
            TimeDelta::seconds(60)
        )
        .await
        .unwrap()
    );
    let j = db.get::<Job>(job.id).await.unwrap();
    assert!(matches!(
        j.spec.state,
        JobState::Failed {
            reason: JobFailure::RunnerLost,
            ..
        }
    ));
    assert!(
        !model::job::reap(
            Tx::begin(&db).await.unwrap(),
            job.id,
            TimeDelta::seconds(60)
        )
        .await
        .unwrap(),
        "idempotent"
    );
}

#[sqlx::test(migrations = false)]
async fn db_list_order_filters_pagination(pool: PgPool) {
    let db = db(pool).await;
    let jobs: Vec<_> = futures_util::future::join_all((0..5).map(|_| new_job(&db, &[]))).await;
    let page = metor_ci_types::api::PageParams {
        limit: Some(2),
        ..Default::default()
    };
    let first = model::list::jobs(&db, &Default::default(), &page, 7)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.as_of, 7);
    let max = jobs.iter().map(|j| j.id).max().unwrap();
    assert_eq!(first.items[0].id, max);
    let next = metor_ci_types::api::PageParams {
        after: first.next_after,
        ..page.clone()
    };
    let second = model::list::jobs(&db, &Default::default(), &next, 7)
        .await
        .unwrap();
    assert!(second.items[0].id < first.items[1].id);
    let filter = metor_ci_types::api::JobFilter {
        state: Some(vec![JobStateKind::Running]),
        ..Default::default()
    };
    assert!(
        model::list::jobs(&db, &filter, &page, 7)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn db_finished_tasks_keep_started_at(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let done = run_job(&db, &new_job(&db, &[]).await, r.id, succeeded()).await;
    for t in &done.spec.tasks {
        let (s, f) = (
            t.state.started_at().expect("ran"),
            t.state.finished_at().expect("finished"),
        );
        assert!(s <= f && s.timestamp() > 0, "{t:?}");
    }
}

#[sqlx::test(migrations = false)]
async fn db_finished_jobs_keep_run_history(pool: PgPool) {
    use metor_ci_types::api::JobFilter;

    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let done = run_job(&db, &new_job(&db, &[]).await, r.id, succeeded()).await;
    assert_eq!(done.spec.state.ran_by(), Some(r.id));
    let started = done.spec.state.started_at().expect("started");
    assert!(started.timestamp() > 0 && started <= done.updated_at);
    new_job(&db, &[]).await;

    let list = async |f: JobFilter| -> Vec<JobId> {
        model::list::jobs(&db, &f, &Default::default(), 0)
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    let ran_by = JobFilter {
        ran_by: Some(r.id),
        ..Default::default()
    };
    assert_eq!(list(ran_by).await, [done.id]);
    // `runner_id` still means the current owner.
    let owner = JobFilter {
        runner_id: Some(r.id),
        ..Default::default()
    };
    assert!(list(owner).await.is_empty());
}

#[sqlx::test(migrations = false)]
async fn db_list_root_and_depends_on(pool: PgPool) {
    use metor_ci_types::api::JobFilter;

    let db = db(pool).await;
    let r = new_runner(&db, "box").await;
    let a = new_job(&db, &[]).await;
    // `b` finishes, so `depends_on` must also find terminal dependents (outside the D54 index).
    let b = new_job(&db, &[a.id]).await;
    // `c` is a child, of a job that never runs: depending on its own parent would deadlock
    // (D116).
    let x = new_job(&db, &[]).await;
    let mut req = create_job(&[("a", &[])], &[a.id]);
    req.parent = Some(x.id);
    let c = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap();
    let a = run_job(&db, &a, r.id, succeeded()).await;
    let b = db.get::<Job>(b.id).await.unwrap();
    run_job(&db, &b, r.id, succeeded()).await;

    let list = async |f: JobFilter| -> Vec<JobId> {
        model::list::jobs(&db, &f, &Default::default(), 0)
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    let root = |root| JobFilter {
        root: Some(root),
        ..Default::default()
    };
    assert_eq!(list(root(true)).await, [x.id, b.id, a.id]);
    assert_eq!(list(root(false)).await, [c.id]);
    let deps = JobFilter {
        depends_on: Some(a.id),
        ..Default::default()
    };
    assert_eq!(list(deps.clone()).await, [c.id, b.id]);
    let both = JobFilter {
        root: Some(true),
        ..deps
    };
    assert_eq!(list(both).await, [b.id]);
}

/// The `depends_on` filter can use the full GIN index, so finished dependents are indexed too.
#[sqlx::test(migrations = false)]
async fn db_depends_on_filter_uses_full_index(pool: PgPool) {
    use metor_ci_types::api::JobFilter;
    use sea_orm::{DbBackend, QueryTrait};

    db(pool.clone()).await;
    let f = JobFilter {
        depends_on: Some(JobId(7)),
        ..Default::default()
    };
    let query = model::list::job_query(&f)
        .build(DbBackend::Postgres)
        .to_string();
    let mut tx = pool.begin().await.unwrap();
    // Enough finished jobs, each with its own dependency, that the GIN index is the selective
    // choice once analyzed.
    for stmt in [
        "INSERT INTO objects (type, name, version, payload) \
         SELECT 'job', 'j', g, jsonb_build_object('depends_on', jsonb_build_array(g), \
         'state', jsonb_build_object('state', 'succeeded')) FROM generate_series(1, 5000) g",
        "ANALYZE objects",
        "SET LOCAL enable_seqscan = off",
    ] {
        sqlx::query(stmt).execute(&mut *tx).await.unwrap();
    }
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {query}")))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let plan = plan.join("\n");
    assert!(plan.contains("objects_job_depends_on_all"), "{plan}");
}
