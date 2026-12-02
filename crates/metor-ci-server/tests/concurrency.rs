//! Plan 03 §4.2–§5: concurrent writers serialize through version CAS and row locks.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::*;
use metor_ci_auth::Role;
use metor_ci_client::Mutate;
use metor_ci_server::db::ObjectQueries;
use metor_ci_server::model;
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::*;
use rand::{RngExt, SeedableRng};
use sqlx::PgPool;
use tokio::sync::Barrier;

#[sqlx::test(migrations = false)]
async fn db_concurrent_task_updates_serialize_with_cas(pool: PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    let admin = client(&server, &server.admin_token);
    let runner = client(&server, &server.mint(Role::Runner, Some("box")));
    let me = runner
        .runners()
        .register("box", Default::default())
        .await
        .unwrap();
    let keys: Vec<String> = (0..8).map(|i| format!("t{i}")).collect();
    let tasks: Vec<(&str, &[&str])> = keys.iter().map(|k| (k.as_str(), &[][..])).collect();
    let job = admin
        .project("default")
        .jobs()
        .create(&create_job(&tasks, &[]))
        .await
        .unwrap();
    http_claim_running(&runner, job.id, me.id).await;

    // Each worker moves its own task pending -> running -> succeeded, retrying on conflict.
    let barrier = Arc::new(Barrier::new(keys.len()));
    let workers = keys.iter().cloned().map(|k| {
        let jobs = runner.project("default").jobs();
        let barrier = barrier.clone();
        let id = job.id;
        async move {
            barrier.wait().await;
            for target in [
                TaskState::Running {
                    started_at: Default::default(),
                },
                succeeded(),
            ] {
                let res = jobs
                    .retry_on_conflict(id, |j| {
                        let t = j.spec.task_mut(&k).expect("task");
                        if t.state.kind() == target.kind() {
                            return Ok(Mutate::Skip);
                        }
                        t.state = target.clone();
                        Ok(Mutate::Write)
                    })
                    .await;
                if let Err(e) = res {
                    panic!("task {k}: {e}");
                }
            }
        }
    });
    futures_util::future::join_all(workers).await;

    let done = admin.project("default").jobs().get(job.id).await.unwrap();
    assert!(
        done.spec
            .tasks
            .iter()
            .all(|t| matches!(t.state, TaskState::Succeeded { .. })),
        "{:?}",
        done.spec.tasks
    );
    assert!(matches!(done.spec.state, JobState::Succeeded { .. }));
    // create + claim + running + 16 task updates, each one event; nothing lost or doubled.
    let events = events_for(&pool, job.id.0).await;
    assert_eq!(events.len(), 3 + 16, "{events:?}");
    assert_eq!(events.last().unwrap().0, done.version);
}

/// How a job in the stress DAG ends.
#[derive(Clone, Copy, Debug)]
enum End {
    Succeed,
    Fail,
    Cancel,
}

async fn assert_no_stuck(db: &PgPool, ids: &[JobId]) -> HashMap<JobId, Object<Job>> {
    let mut all = HashMap::new();
    for id in ids {
        all.insert(*id, db.get::<Job>(*id).await.unwrap());
    }
    for j in all.values() {
        let deps_done = j
            .spec
            .depends_on
            .iter()
            .all(|d| all[d].spec.state.is_terminal());
        if deps_done {
            assert!(
                !matches!(j.spec.state, JobState::Blocked),
                "job {} still blocked though its deps are terminal",
                j.id
            );
        } else {
            assert!(
                matches!(j.spec.state, JobState::Blocked) || j.spec.state.is_terminal(),
                "job {} is {:?} before its deps finished",
                j.id,
                j.spec.state
            );
        }
    }
    all
}

#[sqlx::test(migrations = false)]
async fn db_lock_order_stress_random_dag(pool: PgPool) {
    const JOBS: usize = 160;
    let db = db(pool).await;
    let seed: u64 = rand::random();
    eprintln!("seed {seed}");
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
    let r = new_runner(&db, "box").await;

    // A random DAG: each job depends on up to three of the 60 jobs before it.
    let mut ids: Vec<JobId> = Vec::new();
    for i in 0..JOBS {
        let mut deps: Vec<JobId> = Vec::new();
        if i >= 40 {
            for _ in 0..rng.random_range(1..=3) {
                let lo = i.saturating_sub(60);
                deps.push(ids[rng.random_range(lo..i)]);
            }
            deps.sort();
            deps.dedup();
        }
        let mut req = create_job(&[("a", &[])], &deps);
        req.allow_failure = rng.random_bool(0.3);
        let job = model::job::create(
            metor_ci_server::db::Tx::begin(&db).await.unwrap(),
            &Actor::Admin,
            req,
        )
        .await
        .unwrap()
        .into_job()
        .unwrap();
        ids.push(job.id);
    }

    let mut ends: HashMap<JobId, End> = HashMap::new();
    for id in &ids {
        let p = rng.random_range(0..100);
        let end = match p {
            0..70 => End::Succeed,
            70..85 => End::Fail,
            _ => End::Cancel,
        };
        ends.insert(*id, end);
    }

    let mut waves = 0;
    loop {
        let all = assert_no_stuck(&db, &ids).await;
        let pending: Vec<Object<Job>> = all
            .into_values()
            .filter(|j| j.spec.state == JobState::Pending)
            .collect();
        if pending.is_empty() {
            break;
        }
        waves += 1;
        assert!(waves <= JOBS, "no progress");

        // Bring every runnable job to the last step first ...
        let prepared = futures_util::future::join_all(pending.into_iter().map(|j| {
            let db = db.clone();
            let end = ends[&j.id];
            async move {
                match end {
                    End::Cancel => j,
                    _ => {
                        let j = update_job(&db, Actor::Runner(r.id), &j, |s| {
                            s.state = JobState::Running {
                                runner_id: r.id,
                                started_at: Default::default(),
                            }
                        })
                        .await
                        .unwrap();
                        update_job(&db, Actor::Runner(r.id), &j, |s| {
                            s.tasks[0].state = TaskState::Running {
                                started_at: Default::default(),
                            }
                        })
                        .await
                        .unwrap()
                    }
                }
            }
        }))
        .await;

        // ... then finish them all at once, so propagation runs concurrently.
        let barrier = Arc::new(Barrier::new(prepared.len()));
        let finishes = prepared.into_iter().map(|j| {
            let db = db.clone();
            let barrier = barrier.clone();
            let end = ends[&j.id];
            async move {
                barrier.wait().await;
                let res = match end {
                    End::Cancel => {
                        update_job(&db, Actor::User, &j, |s| {
                            s.state = JobState::Cancelled {
                                runner_id: None,
                                started_at: None,
                                finished_at: Default::default(),
                            }
                        })
                        .await
                    }
                    End::Succeed | End::Fail => {
                        let outcome = match end {
                            End::Succeed => succeeded(),
                            _ => failed(),
                        };
                        update_job(&db, Actor::Runner(r.id), &j, |s| {
                            s.tasks[0].state = outcome.clone()
                        })
                        .await
                    }
                };
                res.unwrap_or_else(|e| panic!("job {} ({end:?}): {e:?}", j.id))
            }
        });
        let tasks: Vec<_> = finishes.map(tokio::spawn).collect();
        for t in tasks {
            t.await.unwrap();
        }
    }

    let all = assert_no_stuck(&db, &ids).await;
    assert!(
        all.values().all(|j| j.spec.state.is_terminal()),
        "every job ends terminal"
    );
    assert!(waves >= 2, "the DAG has depth");
}
