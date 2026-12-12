//! Plan 09 §1.2: queue admission, popping, slot release and queue CRUD.

mod common;

use std::collections::BTreeSet;

use chrono::TimeDelta;
use common::*;
use metor_ci_auth::Role;
use metor_ci_server::db::{ObjectQueries, Tx, with_retry};
use metor_ci_server::model;
use metor_ci_server::model::job::Created;
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::api::{CreateQueue, Enqueued, Put, Ref};
use metor_ci_types::*;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

async fn new_queue(db: &PgPool, name: &str, concurrency: u32) -> Object<Queue> {
    let req = CreateQueue {
        name: name.into(),
        concurrency,
        paused: false,
    };
    let project = model::project::default_id(db).await.unwrap();
    model::queue::create(Tx::begin(db).await.unwrap(), project, req)
        .await
        .unwrap()
}

/// Creates a one-task job in queue `q`, named `name`.
async fn submit(db: &PgPool, actor: Actor, q: QueueId, name: &str) -> Created {
    let mut req = create_job(&[("a", &[])], &[]);
    req.name = Some(name.into());
    req.queue = Some(Ref::Id(q));
    with_retry(db, |tx| {
        let req = req.clone();
        async move { model::job::create(tx, &actor, req).await }
    })
    .await
    .unwrap()
}

fn job(c: Created) -> Object<Job> {
    c.into_job().expect("created, not enqueued")
}

fn enqueued(c: Created) -> Enqueued {
    match c {
        Created::Enqueued(e) => e,
        Created::Job(j) => panic!("job {} was created, not enqueued", j.id),
    }
}

async fn queue(db: &PgPool, q: QueueId) -> Object<Queue> {
    db.get::<Queue>(q).await.unwrap()
}

async fn put_queue(
    db: &PgPool,
    actor: Actor,
    q: &Object<Queue>,
    f: impl Fn(&mut Queue),
) -> Result<Object<Queue>, metor_ci_server::ServerError> {
    let mut p = Put::from(q);
    f(&mut p.spec);
    let id = q.id;
    with_retry(db, |tx| {
        let p = p.clone();
        async move { model::queue::update(tx, &actor, id, p).await }
    })
    .await
}

/// The job popped from entry `e`.
async fn popped(db: &PgPool, q: QueueId, e: QueueEntryId) -> Option<Object<Job>> {
    let f = metor_ci_types::api::JobFilter {
        queue: Some(q),
        ..Default::default()
    };
    let page = metor_ci_types::api::PageParams {
        limit: Some(1000),
        ..Default::default()
    };
    model::list::jobs(db, &f, &page, 0)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|j| j.spec.queue_entry == Some(e))
}

#[sqlx::test(migrations = false)]
async fn db_enqueue_when_full_then_pop_on_finish(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "bench", 1).await;

    let first = job(submit(&db, Actor::User, q.id, "first").await);
    assert_eq!(first.spec.queue, Some(q.id));
    assert_eq!(first.spec.queue_entry, None, "admitted directly");
    assert_eq!(first.spec.state, JobState::Pending);
    assert_eq!(queue(&db, q.id).await.spec.active, [first.id]);

    let e = enqueued(submit(&db, Actor::User, q.id, "second").await);
    assert_eq!((e.queue_id, e.position), (q.id, 1));
    let qq = queue(&db, q.id).await;
    assert_eq!(qq.spec.entries.len(), 1);
    assert_eq!(qq.spec.entries[0].id, e.entry_id);
    assert_eq!(
        qq.version, e.entry_id.0,
        "the entry id is the enqueue write's seq"
    );
    assert!(popped(&db, q.id, e.entry_id).await.is_none());

    run_job(&db, &first, r.id, succeeded()).await;
    let second = popped(&db, q.id, e.entry_id).await.expect("popped");
    assert_eq!(second.name, "second");
    assert_eq!(second.spec.state, JobState::Pending);
    assert!(second.spec.enqueued_at.is_some());
    let qq = queue(&db, q.id).await;
    assert_eq!(qq.spec.active, [second.id]);
    assert!(qq.spec.entries.is_empty());
}

#[sqlx::test(migrations = false)]
async fn db_fifo_and_concurrency(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "pair", 2).await;
    let a = job(submit(&db, Actor::User, q.id, "a").await);
    let b = job(submit(&db, Actor::User, q.id, "b").await);
    let mut waiting = Vec::new();
    for n in ["c", "d", "e"] {
        waiting.push(enqueued(submit(&db, Actor::User, q.id, n).await));
    }
    assert_eq!(
        waiting.iter().map(|e| e.position).collect::<Vec<_>>(),
        [1, 2, 3]
    );

    run_job(&db, &b, r.id, failed()).await;
    let c = popped(&db, q.id, waiting[0].entry_id).await.unwrap();
    assert_eq!(c.name, "c", "first in, first out");
    assert!(popped(&db, q.id, waiting[1].entry_id).await.is_none());
    assert_eq!(queue(&db, q.id).await.spec.active, [a.id, c.id]);

    run_job(&db, &a, r.id, succeeded()).await;
    let d = popped(&db, q.id, waiting[1].entry_id).await.unwrap();
    assert_eq!(d.name, "d");
    assert_eq!(queue(&db, q.id).await.spec.active, [c.id, d.id]);
}

#[sqlx::test(migrations = false)]
async fn db_pause_concurrency_and_removal(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "bench", 1).await;
    let first = job(submit(&db, Actor::User, q.id, "first").await);
    let e1 = enqueued(submit(&db, Actor::User, q.id, "e1").await);
    let e2 = enqueued(submit(&db, Actor::User, q.id, "e2").await);
    let e3 = enqueued(submit(&db, Actor::User, q.id, "e3").await);

    // Paused: a finished job frees its slot, but nothing pops.
    let qq = put_queue(&db, Actor::Admin, &queue(&db, q.id).await, |s| {
        s.paused = true
    })
    .await
    .unwrap();
    assert!(qq.spec.paused);
    run_job(&db, &first, r.id, succeeded()).await;
    let qq = queue(&db, q.id).await;
    assert!(qq.spec.active.is_empty());
    assert_eq!(qq.spec.entries.len(), 3);

    // A user may remove an entry but not reorder or unpause.
    let qq = put_queue(&db, Actor::User, &qq, |s| {
        s.entries.retain(|e| e.id != e2.entry_id)
    })
    .await
    .unwrap();
    assert_eq!(
        qq.spec.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        [e1.entry_id, e3.entry_id]
    );
    let err = put_queue(&db, Actor::User, &qq, |s| s.paused = false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::QueueEditNotAllowed);
    let err = put_queue(&db, Actor::User, &qq, |s| s.entries.reverse())
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::QueueEditNotAllowed);

    // Unpausing with room for two pops both remaining entries in the same write.
    let qq = put_queue(&db, Actor::Admin, &qq, |s| {
        s.paused = false;
        s.concurrency = 2;
    })
    .await
    .unwrap();
    assert!(qq.spec.entries.is_empty());
    assert_eq!(qq.spec.active.len(), 2);
    let j1 = popped(&db, q.id, e1.entry_id).await.unwrap();
    let j3 = popped(&db, q.id, e3.entry_id).await.unwrap();
    assert!(popped(&db, q.id, e2.entry_id).await.is_none(), "removed");

    // Lowering concurrency below the active count drains without cancelling anything.
    let e4 = enqueued(submit(&db, Actor::User, q.id, "e4").await);
    put_queue(&db, Actor::Admin, &queue(&db, q.id).await, |s| {
        s.concurrency = 1
    })
    .await
    .unwrap();
    run_job(&db, &j1, r.id, succeeded()).await;
    assert!(
        popped(&db, q.id, e4.entry_id).await.is_none(),
        "still one active"
    );
    run_job(&db, &j3, r.id, succeeded()).await;
    assert!(popped(&db, q.id, e4.entry_id).await.is_some());
}

#[sqlx::test(migrations = false)]
async fn db_cancel_and_reap_release(pool: PgPool) {
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "bench", 1).await;
    let first = job(submit(&db, Actor::User, q.id, "first").await);
    let e1 = enqueued(submit(&db, Actor::User, q.id, "e1").await);
    let e2 = enqueued(submit(&db, Actor::User, q.id, "e2").await);

    // Cancelling an unclaimed popped job releases its slot.
    update_job(&db, Actor::User, &first, |j| {
        j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: Default::default(),
        }
    })
    .await
    .unwrap();
    let j1 = popped(&db, q.id, e1.entry_id)
        .await
        .expect("popped after cancel");

    // A reaped job releases its slot too.
    update_job(&db, Actor::Runner(r.id), &j1, |j| {
        j.state = JobState::Running {
            runner_id: r.id,
            started_at: Default::default(),
        }
    })
    .await
    .unwrap();
    make_stale(&pool, r.id).await;
    let reaped = with_retry(&db, |tx| {
        model::job::reap(tx, j1.id, TimeDelta::seconds(60))
    })
    .await
    .unwrap();
    assert!(reaped);
    let j2 = popped(&db, q.id, e2.entry_id)
        .await
        .expect("popped after reap");
    assert_eq!(queue(&db, q.id).await.spec.active, [j2.id]);
}

#[sqlx::test(migrations = false)]
async fn db_child_inherits_parent_slot(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "bench", 1).await;
    let parent = job(submit(&db, Actor::User, q.id, "parent").await);
    let waiting = enqueued(submit(&db, Actor::User, q.id, "other").await);

    // The parent holds the only slot; its child in the same queue runs anyway.
    let child = job(submit(&db, Actor::Job(parent.id), q.id, "child").await);
    assert_eq!(child.spec.parent, Some(parent.id));
    assert_eq!(child.spec.queue, Some(q.id));
    let qq = queue(&db, q.id).await;
    assert_eq!(qq.spec.active, [parent.id], "the child takes no slot");
    assert_eq!(qq.spec.entries.len(), 1);

    // Its grandchild inherits as well, through the child.
    let grandchild = job(submit(&db, Actor::Job(child.id), q.id, "grandchild").await);
    assert_eq!(grandchild.spec.queue, Some(q.id));

    // Finishing a child frees nothing, and neither does a parent that waits for its subtree
    // (D116). The slot frees when the last descendant finishes and the parent settles.
    run_job(&db, &child, r.id, succeeded()).await;
    assert!(popped(&db, q.id, waiting.entry_id).await.is_none());
    // The children moved the root's task counts (D178), so read it again.
    let parent = db.find::<Job>(parent.id).await.unwrap().unwrap();
    let parent = run_job(&db, &parent, r.id, succeeded()).await;
    assert_eq!(parent.spec.state.kind(), JobStateKind::Waiting);
    assert!(popped(&db, q.id, waiting.entry_id).await.is_none());
    run_job(&db, &grandchild, r.id, succeeded()).await;
    assert!(popped(&db, q.id, waiting.entry_id).await.is_some());
}

#[sqlx::test(migrations = false)]
async fn db_job_token_removes_only_its_children(pool: PgPool) {
    let db = db(pool).await;
    let q = new_queue(&db, "bench", 1).await;
    let other_q = new_queue(&db, "other", 1).await;
    let holder = job(submit(&db, Actor::User, q.id, "holder").await);
    let parent = job(submit(&db, Actor::User, other_q.id, "parent").await);
    let mine = enqueued(submit(&db, Actor::Job(parent.id), q.id, "mine").await);
    let theirs = enqueued(submit(&db, Actor::User, q.id, "theirs").await);
    assert_ne!(holder.id, parent.id);

    let qq = queue(&db, q.id).await;
    let err = put_queue(&db, Actor::Job(parent.id), &qq, |s| {
        s.entries.retain(|e| e.id != theirs.entry_id)
    })
    .await
    .unwrap_err();
    assert_eq!(err.code(), Code::OutOfScope);
    let qq = put_queue(&db, Actor::Job(parent.id), &qq, |s| {
        s.entries.retain(|e| e.id != mine.entry_id)
    })
    .await
    .unwrap();
    assert_eq!(qq.spec.entries.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn db_create_rejects_bad_queue_references(pool: PgPool) {
    let db = db(pool).await;
    let q = new_queue(&db, "bench", 1).await;
    let dep = new_job(&db, &[]).await;

    let mut req = create_job(&[("a", &[])], &[dep.id]);
    req.queue = Some(Ref::Id(q.id));
    let err = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::User, req)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::QueueWithDependsOn);

    let mut req = create_job(&[("a", &[])], &[]);
    req.queue = Some(Ref::Name("nope".into()));
    let err = model::job::create(Tx::begin(&db).await.unwrap(), &Actor::User, req)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::UnknownQueue);

    // A queue named by name is stored by id.
    let mut req = create_job(&[("a", &[])], &[]);
    req.queue = Some(Ref::Name("bench".into()));
    let j = job(
        model::job::create(Tx::begin(&db).await.unwrap(), &Actor::User, req)
            .await
            .unwrap(),
    );
    assert_eq!(j.spec.queue, Some(q.id));
}

#[sqlx::test(migrations = false)]
async fn db_delete_busy_queue_409(pool: PgPool) {
    let db = db(pool).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "bench", 1).await;
    let first = job(submit(&db, Actor::User, q.id, "first").await);
    let del = |db: PgPool| async move {
        with_retry(&db, |tx| model::queue::delete(tx, q.id, None)).await
    };
    assert_eq!(del(db.clone()).await.unwrap_err().code(), Code::QueueBusy);
    run_job(&db, &first, r.id, succeeded()).await;
    del(db.clone()).await.unwrap();
    assert!(db.find::<Queue>(q.id).await.unwrap().is_none());
    // The finished job keeps naming the deleted queue; nothing else depends on it.
    assert_eq!(
        db.get::<Job>(first.id).await.unwrap().spec.queue,
        Some(q.id)
    );
}

/// Many concurrent enqueues and finishes: the queue never holds more than `concurrency` active
/// jobs, and every entry is popped exactly once.
#[sqlx::test(migrations = false)]
async fn db_enqueue_and_finish_race(pool: PgPool) {
    const JOBS: usize = 40;
    const CONCURRENCY: usize = 3;
    let db = db(pool.clone()).await;
    let r = new_runner(&db, "r").await;
    let q = new_queue(&db, "race", CONCURRENCY as u32).await;

    let submits = (0..JOBS).map(|i| {
        let db = db.clone();
        tokio::spawn(async move { submit(&db, Actor::User, q.id, &format!("j{i}")).await })
    });
    let mut entries = BTreeSet::new();
    for s in submits {
        if let Created::Enqueued(e) = s.await.unwrap() {
            entries.insert(e.entry_id);
        }
    }
    assert_eq!(entries.len(), JOBS - CONCURRENCY);

    // Finish whatever is active, concurrently, until the queue drains.
    let mut finished = BTreeSet::new();
    loop {
        let qq = queue(&db, q.id).await;
        if qq.spec.active.is_empty() && qq.spec.entries.is_empty() {
            break;
        }
        let runs = qq.spec.active.iter().map(|id| {
            let db = db.clone();
            let id = *id;
            tokio::spawn(async move {
                let j = db.get::<Job>(id).await.unwrap();
                run_job(&db, &j, r.id, succeeded()).await;
                id
            })
        });
        for h in runs.collect::<Vec<_>>() {
            assert!(finished.insert(h.await.unwrap()), "a job finished twice");
        }
    }
    assert_eq!(finished.len(), JOBS);

    let popped: Vec<i64> = sqlx::query_scalar(
        "SELECT (payload->>'queue_entry')::bigint FROM objects \
         WHERE type = 'job' AND (payload->>'queue')::bigint = $1 AND payload->>'queue_entry' IS NOT NULL",
    )
    .bind(q.id.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    let popped_set: BTreeSet<QueueEntryId> = popped.iter().map(|i| QueueEntryId(*i)).collect();
    assert_eq!(popped.len(), popped_set.len(), "an entry was popped twice");
    assert_eq!(popped_set, entries);

    let max_active: Vec<i64> = sqlx::query_scalar(
        "SELECT jsonb_array_length(payload->'active')::bigint FROM events WHERE object_id = $1 AND payload IS NOT NULL",
    )
    .bind(q.id.0)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        max_active.iter().all(|n| *n as usize <= CONCURRENCY),
        "{max_active:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn db_http_queue_crud_and_enqueue(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = server.admin_token.clone();
    let user = server.mint(Role::User, None);
    let url = &server.url;

    let body = json!({"name": "bench"});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/queues",
        Some(&user),
        Some(body.clone()),
    )
    .await;
    assert_eq!((r.status, r.code()), (403, "MCI-2004"));
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/queues",
        Some(&admin),
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.body["concurrency"], 1);
    assert_eq!(r.body["derived"], json!({"waiting": 0}));
    let qid = r.body["id"].as_i64().unwrap();
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/queues",
        Some(&admin),
        Some(body),
    )
    .await;
    assert_eq!((r.status, r.code()), (409, "MCI-3006"));

    let job = json!({"name": "flash", "tasks": [{"id": "a", "cmds": ["true"]}], "queue": "bench"});
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        Some(&user),
        Some(job.clone()),
    )
    .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.body["queue"], qid);
    let first = r.body["id"].as_i64().unwrap();
    let r = call(
        url,
        Method::POST,
        "/api/v1/projects/default/jobs",
        Some(&user),
        Some(job),
    )
    .await;
    assert_eq!(r.status, 202, "{:?}", r.body);
    assert_eq!(r.body["queue_id"], qid);
    assert_eq!(r.body["position"], 1);

    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues/bench",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["active"], json!([first]));
    assert_eq!(r.body["derived"]["waiting"], 1);
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs?queue={qid}"),
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.body["items"].as_array().map(Vec::len), Some(1));

    let r = call(
        url,
        Method::DELETE,
        "/api/v1/projects/default/queues/bench",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!((r.status, r.code()), (409, "MCI-3016"));
    assert_eq!(r.body["details"]["entries"], 1);

    // A user removes the waiting entry with a PUT.
    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues/bench",
        Some(&user),
        None,
    )
    .await;
    let mut put: Value = r.body.clone();
    put["entries"] = json!([]);
    let r = call(
        url,
        Method::PUT,
        "/api/v1/projects/default/queues/bench",
        Some(&user),
        Some(put),
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["derived"]["waiting"], 0);

    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/queues?name=bench",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(r.body["items"][0]["id"], qid);
}

/// The client's `await_entry` reports both fates of an entry: popped into a job, or removed.
#[sqlx::test(migrations = false)]
async fn db_client_await_entry(pool: PgPool) {
    use metor_ci_client::{CreateJobOutcome, EntryOutcome};

    let server = spawn_test_server(pool.clone()).await;
    let admin = client(&server, &server.admin_token);
    let q = admin
        .project("default")
        .queues()
        .create(&CreateQueue {
            name: "bench".into(),
            concurrency: 1,
            paused: false,
        })
        .await
        .unwrap();
    let mut req = create_job(&[("a", &[])], &[]);
    req.queue = Some(Ref::Name("bench".into()));
    let CreateJobOutcome::Created(holder) =
        admin.project("default").jobs().submit(&req).await.unwrap()
    else {
        panic!("the first job takes the free slot");
    };
    let entry = |o| match o {
        CreateJobOutcome::Enqueued(e) => e.entry_id,
        CreateJobOutcome::Created(j) => panic!("job {} was not enqueued", j.id),
    };
    let first = entry(admin.project("default").jobs().submit(&req).await.unwrap());
    let second = entry(admin.project("default").jobs().submit(&req).await.unwrap());

    let waiter = {
        let c = admin.clone();
        tokio::spawn(async move {
            c.project("default")
                .queues()
                .await_entry(q.id, second)
                .await
        })
    };
    admin
        .project("default")
        .queues()
        .remove_entries(q.id, &[second])
        .await
        .unwrap();
    assert_eq!(waiter.await.unwrap().unwrap(), EntryOutcome::Removed);

    let waiter = {
        let c = admin.clone();
        tokio::spawn(async move { c.project("default").queues().await_entry(q.id, first).await })
    };
    admin
        .project("default")
        .jobs()
        .cancel(holder.id)
        .await
        .unwrap();
    let EntryOutcome::Popped(job) = waiter.await.unwrap().unwrap() else {
        panic!("the entry should have been popped");
    };
    assert_eq!(job.spec.queue_entry, Some(first));
}
