//! Plan 11: parents wait for their children (D116), settle to the worse outcome (D117), and
//! cancelling a parent cancels its subtree (D118).

mod common;

use chrono::TimeDelta;
use common::*;
use metor_ci_server::db::{ObjectQueries, Tx};
use metor_ci_server::model;
use metor_ci_types::api::CreateJob;
use metor_ci_types::*;
use sqlx::PgPool;

async fn child_of(db: &PgPool, parent: JobId, depends_on: &[JobId]) -> Object<Job> {
    let mut req = create_job(&[("a", &[])], depends_on);
    req.parent = Some(parent);
    model::job::create(Tx::begin(db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap()
}

async fn get(db: &PgPool, id: JobId) -> Object<Job> {
    db.find::<Job>(id).await.unwrap().unwrap()
}

fn kind(j: &Object<Job>) -> JobStateKind {
    j.spec.state.kind()
}

fn failure(j: &Object<Job>) -> Option<JobFailure> {
    match &j.spec.state {
        JobState::Failed { reason, .. } => Some(*reason),
        _ => None,
    }
}

async fn start(db: &PgPool, job: &Object<Job>, r: RunnerId) -> Object<Job> {
    update_job(db, Actor::Runner(r), job, |j| {
        j.state = JobState::Running {
            runner_id: r,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn db_parent_waits_for_its_child_then_succeeds(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;
    let parent = new_job(&db, &[]).await;
    let dependent = new_job(&db, &[parent.id]).await;
    let child = child_of(&db, parent.id, &[]).await;

    let parent = run_job(&db, &get(&db, parent.id).await, r, succeeded()).await;
    assert_eq!(
        parent.spec.state,
        JobState::Waiting {
            runner_id: Some(r),
            started_at: parent.spec.state.started_at(),
            tasks_finished_at: match parent.spec.state {
                JobState::Waiting {
                    tasks_finished_at, ..
                } => tasks_finished_at,
                _ => panic!("{:?}", parent.spec.state),
            },
            failure: None,
        }
    );
    assert_eq!(parent.spec.state.owner(), None, "the runner's slot is free");
    assert_eq!(kind(&get(&db, dependent.id).await), JobStateKind::Blocked);
    let reaped = model::job::reap(Tx::begin(&db).await.unwrap(), parent.id, TimeDelta::zero())
        .await
        .unwrap();
    assert!(!reaped, "the reaper ignores waiting jobs");

    run_job(&db, &child, r, succeeded()).await;
    let parent = get(&db, parent.id).await;
    assert_eq!(kind(&parent), JobStateKind::Succeeded);
    assert_eq!(parent.spec.state.ran_by(), Some(r));
    assert_eq!(kind(&get(&db, dependent.id).await), JobStateKind::Pending);
}

#[sqlx::test(migrations = false)]
async fn db_child_failures_fail_the_parent_unless_allowed(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;

    // A failed child fails a parent whose tasks succeeded.
    let parent = new_job(&db, &[]).await;
    let child = child_of(&db, parent.id, &[]).await;
    run_job(&db, &get(&db, parent.id).await, r, succeeded()).await;
    run_job(&db, &child, r, failed()).await;
    assert_eq!(
        failure(&get(&db, parent.id).await),
        Some(JobFailure::ChildFailed)
    );

    // The parent's own failure wins.
    let parent = new_job(&db, &[]).await;
    let child = child_of(&db, parent.id, &[]).await;
    let waiting = run_job(&db, &get(&db, parent.id).await, r, failed()).await;
    assert_eq!(kind(&waiting), JobStateKind::Waiting);
    run_job(&db, &child, r, succeeded()).await;
    assert_eq!(
        failure(&get(&db, parent.id).await),
        Some(JobFailure::TaskFailed)
    );

    // A child with `allow_failure` doesn't count.
    let parent = new_job(&db, &[]).await;
    let mut req = create_job(&[("a", &[])], &[]);
    req.parent = Some(parent.id);
    req.allow_failure = true;
    let child = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap();
    run_job(&db, &get(&db, parent.id).await, r, succeeded()).await;
    run_job(&db, &child, r, failed()).await;
    assert_eq!(kind(&get(&db, parent.id).await), JobStateKind::Succeeded);
}

#[sqlx::test(migrations = false)]
async fn db_grandchildren_and_skipped_children(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;
    let root = new_job(&db, &[]).await;
    let child = child_of(&db, root.id, &[]).await;
    let grandchild = child_of(&db, child.id, &[]).await;
    // A child blocked on a job that will fail, so it ends skipped.
    let doomed = new_job(&db, &[]).await;
    let skipped = child_of(&db, root.id, &[doomed.id]).await;

    run_job(&db, &get(&db, root.id).await, r, succeeded()).await;
    let child = run_job(&db, &child, r, succeeded()).await;
    assert_eq!(kind(&child), JobStateKind::Waiting);
    run_job(&db, &grandchild, r, succeeded()).await;
    assert_eq!(kind(&get(&db, child.id).await), JobStateKind::Succeeded);
    assert_eq!(
        kind(&get(&db, root.id).await),
        JobStateKind::Waiting,
        "the blocked child still counts"
    );
    run_job(&db, &doomed, r, failed()).await;
    assert_eq!(kind(&get(&db, skipped.id).await), JobStateKind::Skipped);
    assert_eq!(
        kind(&get(&db, root.id).await),
        JobStateKind::Succeeded,
        "a skipped child doesn't fail its parent"
    );
}

#[sqlx::test(migrations = false)]
async fn db_cancel_cascades_to_the_subtree(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;

    // A running parent: its pending child is cancelled and its running child is asked to stop.
    let parent = start(&db, &new_job(&db, &[]).await, r).await;
    let pending = child_of(&db, parent.id, &[]).await;
    let running = start(&db, &child_of(&db, parent.id, &[]).await, r).await;
    let grandchild = child_of(&db, running.id, &[]).await;
    update_job(&db, Actor::User, &get(&db, parent.id).await, |j| {
        j.state = JobState::Cancelling {
            runner_id: r,
            started_at: None,
            requested_at: Default::default(),
        }
    })
    .await
    .unwrap();
    assert_eq!(kind(&get(&db, pending.id).await), JobStateKind::Cancelled);
    assert_eq!(kind(&get(&db, running.id).await), JobStateKind::Cancelling);
    assert_eq!(
        kind(&get(&db, grandchild.id).await),
        JobStateKind::Cancelled
    );

    // A waiting parent ends cancelled at once.
    let parent = new_job(&db, &[]).await;
    let child = start(&db, &child_of(&db, parent.id, &[]).await, r).await;
    let parent = run_job(&db, &get(&db, parent.id).await, r, succeeded()).await;
    let cancelled = update_job(&db, Actor::User, &get(&db, parent.id).await, |j| {
        j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: Default::default(),
        }
    })
    .await
    .unwrap();
    assert_eq!(kind(&cancelled), JobStateKind::Cancelled);
    assert_eq!(cancelled.spec.state.ran_by(), Some(r), "the run is kept");
    assert_eq!(kind(&get(&db, child.id).await), JobStateKind::Cancelling);
}

/// The parent's last task and its only child finish at the same time: whichever commits second
/// must settle the parent.
#[sqlx::test(migrations = false)]
async fn db_parent_and_child_finishing_together_settle(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;
    for _ in 0..20 {
        let mut req = create_job(&[("a", &[])], &[]);
        req.name = Some("parent".into());
        let parent = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
            .await
            .unwrap()
            .into_job()
            .unwrap();
        let child = child_of(&db, parent.id, &[]).await;
        let mut ready = Vec::new();
        for job in [parent.clone(), child.clone()] {
            let job = start(&db, &get(&db, job.id).await, r).await;
            let job = update_job(&db, Actor::Runner(r), &job, |j| {
                j.task_mut("a").unwrap().state = TaskState::Running {
                    started_at: Default::default(),
                }
            })
            .await
            .unwrap();
            ready.push(job);
        }
        // A child's write moves its root's counts, so like a runner, retry on a conflict.
        let finish = |job: Object<Job>| {
            let db = db.clone();
            async move {
                let mut job = job;
                loop {
                    match update_job(&db, Actor::Runner(r), &job, |j| {
                        j.task_mut("a").unwrap().state = succeeded()
                    })
                    .await
                    {
                        Ok(done) => return done,
                        Err(e) if e.code() == Code::VersionConflict => {
                            job = get(&db, job.id).await;
                        }
                        Err(e) => panic!("{e}"),
                    }
                }
            }
        };
        let (a, b) = (ready[0].clone(), ready[1].clone());
        tokio::join!(finish(a), finish(b));
        assert_eq!(kind(&get(&db, parent.id).await), JobStateKind::Succeeded);
    }
}

#[sqlx::test(migrations = false)]
async fn db_depending_on_an_ancestor_is_refused(pool: PgPool) {
    let db = db(pool).await;
    let root = new_job(&db, &[]).await;
    let child = child_of(&db, root.id, &[]).await;
    let sibling = child_of(&db, root.id, &[child.id]).await;
    assert_eq!(
        sibling.spec.depends_on,
        [child.id],
        "siblings may depend on each other"
    );
    for ancestor in [child.id, root.id] {
        let mut req = create_job(&[("a", &[])], &[ancestor]);
        req.parent = Some(child.id);
        let err = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::DependsOnAncestor);
    }
}

#[sqlx::test(migrations = false)]
async fn db_root_jobs_count_their_whole_subtree(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;
    let counts = |pending, running, succeeded, failed| TaskCounts {
        pending,
        running,
        succeeded,
        failed,
        ..TaskCounts::default()
    };
    // A new root counts its own two tasks; children carry no counts.
    let root = new_job(&db, &[]).await;
    assert_eq!(root.spec.subtree, Some(counts(2, 0, 0, 0)));
    let child = child_of(&db, root.id, &[]).await;
    let grandchild = child_of(&db, child.id, &[]).await;
    assert_eq!((child.spec.subtree, grandchild.spec.subtree), (None, None));
    let root_now = get(&db, root.id).await;
    assert_eq!(root_now.spec.subtree, Some(counts(4, 0, 0, 0)));
    assert!(
        root_now.version > root.version,
        "the root's version follows its tree"
    );

    // A task deep in the tree moves the root's counts.
    let started = start(&db, &grandchild, r).await;
    update_job(&db, Actor::Runner(r), &started, |j| {
        j.tasks[0].state = TaskState::Running {
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    assert_eq!(
        get(&db, root.id).await.spec.subtree,
        Some(counts(3, 1, 0, 0))
    );
    run_job(&db, &child, r, failed()).await;
    assert_eq!(
        get(&db, root.id).await.spec.subtree,
        Some(counts(2, 1, 0, 1))
    );

    // The root's own writes answer with current counts, so a runner can keep PUTting.
    let root_done = run_job(&db, &get(&db, root.id).await, r, succeeded()).await;
    assert_eq!(root_done.spec.subtree, Some(counts(0, 1, 2, 1)));
    assert_eq!(get(&db, root.id).await.version, root_done.version);

    // A PUT can't set it.
    let unchanged = update_job(&db, Actor::Admin, &root_done, |j| j.subtree = None)
        .await
        .unwrap();
    assert_eq!(unchanged.spec.subtree, root_done.spec.subtree);
}

#[sqlx::test(migrations = false)]
async fn db_allowed_failures_are_counted_apart(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "box").await.id;
    let req: CreateJob = serde_json::from_value(serde_json::json!({
        "name": "ci",
        "tasks": [
            {"id": "lint", "cmds": ["true"], "allow_failure": true},
            {"id": "test", "cmds": ["true"]},
        ],
    }))
    .unwrap();
    let job = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap();
    let done = run_job(&db, &job, r, failed()).await;
    let counts = TaskCounts {
        failed: 1,
        allowed: 1,
        ..TaskCounts::default()
    };
    assert_eq!(done.spec.subtree, Some(counts), "the root's subtree (D217)");
    assert_eq!(
        done.spec.task_counts(),
        counts,
        "and its own derived counts"
    );
    assert_eq!(counts.total(), 2);
    assert_eq!(counts.finished(), 2);
}
