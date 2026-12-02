//! Plan 13 §1–§2: a job's family, and the `ids` and `linked_to` filters that keep it live.

mod common;

use common::*;
use metor_ci_server::db::Tx;
use metor_ci_server::model;
use metor_ci_server::testing::spawn_test_server;
use metor_ci_types::api::{JobFamily, JobFilter};
use metor_ci_types::*;
use reqwest::Method;
use sqlx::PgPool;

async fn job(db: &PgPool, parent: Option<JobId>, depends_on: &[JobId]) -> JobId {
    let mut req = create_job(&[("a", &[])], depends_on);
    req.parent = parent;
    model::job::create(Tx::begin(db).await.unwrap(), &Actor::Admin, req)
        .await
        .unwrap()
        .into_job()
        .unwrap()
        .id
}

fn ids(f: &JobFamily) -> Vec<JobId> {
    f.jobs.iter().map(|j| j.id).collect()
}

#[sqlx::test(migrations = false)]
async fn db_family_walks_down_from_the_root_then_up(pool: PgPool) {
    let db = db(pool).await;
    // `upstream` feeds the tree from outside; `bystander` also depends on it, so it is reached
    // only by walking down from an Up member, which the family doesn't do.
    let upstream = job(&db, None, &[]).await;
    let bystander = job(&db, None, &[upstream]).await;
    let root = job(&db, None, &[]).await;
    let child = job(&db, Some(root), &[upstream]).await;
    let grandchild = job(&db, Some(child), &[]).await;
    let sibling = job(&db, Some(root), &[]).await;
    // A root job of its own that depends on a member, and its child.
    let dependent = job(&db, None, &[sibling]).await;
    let dependent_child = job(&db, Some(dependent), &[]).await;
    let unrelated = job(&db, None, &[]).await;

    let want_down = vec![root, child, grandchild, sibling, dependent, dependent_child];
    for from in [grandchild, root, sibling] {
        let f = model::family::family(&db, from, 0).await.unwrap();
        assert_eq!(f.root, root, "from {from}");
        assert_eq!(f.down, want_down, "from {from}");
        let mut all = want_down.clone();
        all.push(upstream);
        all.sort();
        assert_eq!(ids(&f), all, "from {from}");
        assert!(!ids(&f).contains(&bystander) && !ids(&f).contains(&unrelated));
        assert!(!f.truncated);
    }
    // From the dependent's side, its own root is `dependent`: the tree above `sibling` is
    // upstream context, so `child` and `grandchild` aren't walked down to.
    let f = model::family::family(&db, dependent_child, 0)
        .await
        .unwrap();
    assert_eq!(f.root, dependent);
    assert_eq!(f.down, [dependent, dependent_child]);
    assert_eq!(ids(&f), [root, sibling, dependent, dependent_child]);

    // A job with no relatives is its own family.
    let f = model::family::family(&db, unrelated, 0).await.unwrap();
    assert_eq!(
        (f.root, f.down.clone(), ids(&f)),
        (unrelated, vec![unrelated], vec![unrelated])
    );
}

#[sqlx::test]
async fn db_family_endpoint_and_id_filters(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let (url, admin) = (&server.url, Some(server.admin_token.as_str()));
    let client = metor_ci_client::Client::new(url, &server.admin_token).unwrap();
    let mk = |parent: Option<JobId>, deps: Vec<JobId>| {
        let mut req = create_job(&[("a", &[])], &deps);
        req.parent = parent;
        req
    };
    let root = client
        .project("default")
        .jobs()
        .create(&mk(None, vec![]))
        .await
        .unwrap()
        .id;
    let child = client
        .project("default")
        .jobs()
        .create(&mk(Some(root), vec![]))
        .await
        .unwrap()
        .id;
    let dep = client
        .project("default")
        .jobs()
        .create(&mk(None, vec![root]))
        .await
        .unwrap()
        .id;
    let other = client
        .project("default")
        .jobs()
        .create(&mk(None, vec![]))
        .await
        .unwrap()
        .id;

    let f = client
        .project("default")
        .jobs()
        .family(child)
        .await
        .unwrap();
    assert_eq!((f.root, ids(&f)), (root, vec![root, child, dep]));
    let r = call(
        url,
        Method::GET,
        "/api/v1/projects/default/jobs/999999/family",
        admin,
        None,
    )
    .await;
    assert_eq!(r.status, 404);

    let list = |f: JobFilter| {
        let client = client.clone();
        async move {
            let mut got: Vec<JobId> = client
                .project("default")
                .jobs()
                .list(&f, &Default::default())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|j| j.id)
                .collect();
            got.sort();
            got
        }
    };
    let by_ids = JobFilter {
        ids: Some(vec![root, other]),
        ..Default::default()
    };
    assert_eq!(list(by_ids).await, [root, other]);
    let linked = JobFilter {
        linked_to: Some(vec![root]),
        ..Default::default()
    };
    assert_eq!(list(linked).await, [child, dep], "a child and a dependent");

    // Too many ids are refused, on lists and watches alike.
    let many: Vec<String> = (1..=1001).map(|i| i.to_string()).collect();
    let r = call(
        url,
        Method::GET,
        &format!("/api/v1/projects/default/jobs?ids={}", many.join(",")),
        admin,
        None,
    )
    .await;
    assert_eq!((r.status, r.code()), (400, "MCI-3001"));
}
