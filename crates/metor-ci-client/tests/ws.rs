mod common;

use std::time::Duration;

use common::{Reply, Scripted, TOKEN, api_error, job};
use futures_util::{Stream, StreamExt, TryStreamExt};
use metor_ci_client::{Client, Error, ListWatchEvent, WatchUpdate};
use metor_ci_types::api::{JobFilter, ListResponse, LogChunk, LogFrame, WatchFrame};
use metor_ci_types::{Code, Event, Job, JobId, JobStateKind, LogStream, TaskKey};
use serde_json::{Value, json};

/// The streams don't name `Send` (browser sockets aren't), so check that native builds keep it.
#[test]
fn native_streams_are_send() {
    fn send<T: Send>(_: T) {}
    let c = Client::new("http://127.0.0.1:1", TOKEN).unwrap();
    send(
        c.project("default")
            .jobs()
            .watch(JobFilter::default(), None),
    );
    send(c.project("default").jobs().list_watch(JobFilter::default()));
    send(
        c.project("default")
            .jobs()
            .list_all(JobFilter::default(), Default::default()),
    );
    send(c.logs(JobId(1), TaskKey::new("a").unwrap()).tail(None));
}

fn ev(seq: i64) -> Value {
    serde_json::to_value(WatchFrame::<Job>::Event {
        event: Event::Update {
            seq,
            object: job(42, seq, json!({"state": "pending"})),
        },
    })
    .unwrap()
}

fn caught_up(seq: i64) -> Value {
    serde_json::to_value(WatchFrame::<Job>::CaughtUp { seq }).unwrap()
}

fn heartbeat(seq: i64) -> Value {
    serde_json::to_value(WatchFrame::<Job>::Heartbeat { seq }).unwrap()
}

fn chunk(seq: i32) -> Value {
    serde_json::to_value(LogFrame::Chunk(LogChunk {
        seq,
        stream: LogStream::Stdout,
        data: format!("line {seq}\n"),
        created_at: "2026-11-27T00:00:00Z".parse().unwrap(),
    }))
    .unwrap()
}

async fn take<S: Stream + Unpin>(s: &mut S, n: usize) -> Vec<S::Item> {
    tokio::time::timeout(Duration::from_secs(10), s.take(n).collect())
        .await
        .expect("stream stalled")
}

async fn end<S: Stream + Unpin>(s: &mut S) -> Option<S::Item> {
    tokio::time::timeout(Duration::from_secs(10), s.next())
        .await
        .expect("stream stalled")
}

#[tokio::test]
async fn watch_resumes_without_loss_or_duplicates() {
    let server = Scripted::start(vec![
        Reply::WsDrop(vec![caught_up(10), ev(11), ev(12)]),
        // A replay of 12 is dropped; the heartbeat moves the cursor to 20.
        Reply::WsDrop(vec![ev(12), ev(13), caught_up(13), ev(14), heartbeat(20)]),
        Reply::WsHold(vec![caught_up(20), ev(21)]),
    ])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let filter = JobFilter {
        state: Some(vec![JobStateKind::Pending]),
        ..Default::default()
    };
    let mut w = client.project("default").jobs().watch(filter, None);
    let seqs: Vec<i64> = take(&mut w, 5)
        .await
        .into_iter()
        .map(|e| e.unwrap().seq())
        .collect();
    assert_eq!(seqs, [11, 12, 13, 14, 21]);
    assert_eq!(w.seq(), Some(21));
    assert_eq!(
        server.targets(),
        [
            "/api/v1/projects/default/jobs/watch?state=pending",
            "/api/v1/projects/default/jobs/watch?since=12&state=pending",
            "/api/v1/projects/default/jobs/watch?since=20&state=pending",
        ]
    );
    let seen = server.seen.lock().unwrap();
    assert!(seen.iter().all(|s| s.auth.as_deref() == Some("Bearer tok")));
}

#[tokio::test]
async fn watch_one_uses_item_path_and_reconnects_after_close() {
    let server = Scripted::start(vec![
        Reply::WsClose(vec![caught_up(7), ev(8)]),
        Reply::WsHold(vec![ev(9)]),
    ])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let mut w = client
        .project("default")
        .jobs()
        .watch_one(JobId(42), Some(7));
    let seqs: Vec<i64> = take(&mut w, 2)
        .await
        .into_iter()
        .map(|e| e.unwrap().seq())
        .collect();
    assert_eq!(seqs, [8, 9]);
    assert_eq!(
        server.targets(),
        [
            "/api/v1/projects/default/jobs/42/watch?since=7",
            "/api/v1/projects/default/jobs/42/watch?since=8"
        ]
    );
}

#[tokio::test]
async fn with_status_reports_a_lost_and_restored_connection() {
    let server = Scripted::start(vec![
        Reply::WsClose(vec![caught_up(7), ev(8)]),
        Reply::WsHold(vec![caught_up(8), ev(9)]),
    ])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let w = client
        .project("default")
        .jobs()
        .watch_one(JobId(42), Some(7))
        .with_status();
    let updates: Vec<String> = w
        .take(4)
        .map(|u| match u.unwrap() {
            WatchUpdate::Event(e) => format!("event {}", e.seq()),
            WatchUpdate::Lost(_) => "lost".into(),
            WatchUpdate::Restored => "restored".into(),
        })
        .collect()
        .await;
    assert_eq!(updates, ["event 8", "lost", "restored", "event 9"]);
}

#[tokio::test]
async fn http_410_is_resync_required() {
    let server = Scripted::start(vec![Reply::Http(
        410,
        api_error(Code::ResyncRequired, json!({"oldest_seq": 100})),
    )])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let mut w = client
        .project("default")
        .jobs()
        .watch(JobFilter::default(), Some(5));
    let e = end(&mut w).await.unwrap().unwrap_err();
    assert!(
        matches!(
            e,
            Error::ResyncRequired {
                since: Some(5),
                oldest_seq: 100
            }
        ),
        "{e:?}"
    );
    assert!(end(&mut w).await.is_none());
}

#[tokio::test]
async fn resync_frame_is_terminal() {
    let server = Scripted::start(vec![Reply::WsHold(vec![
        caught_up(5),
        ev(6),
        serde_json::to_value(WatchFrame::<Job>::ResyncRequired { oldest_seq: 50 }).unwrap(),
    ])])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let mut w = client
        .project("default")
        .jobs()
        .watch(JobFilter::default(), None);
    assert_eq!(end(&mut w).await.unwrap().unwrap().seq(), 6);
    let e = end(&mut w).await.unwrap().unwrap_err();
    assert!(matches!(
        e,
        Error::ResyncRequired {
            since: Some(6),
            oldest_seq: 50
        }
    ));
    assert!(end(&mut w).await.is_none());
}

#[tokio::test]
async fn unauthorized_is_terminal() {
    let server = Scripted::start(vec![Reply::Http(
        401,
        api_error(Code::Unauthenticated, Value::Null),
    )])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let mut w = client
        .project("default")
        .jobs()
        .watch(JobFilter::default(), None);
    let e = end(&mut w).await.unwrap().unwrap_err();
    assert!(matches!(e, Error::Api { status: 401, .. }));
    assert!(end(&mut w).await.is_none());
    assert_eq!(server.targets().len(), 1);
}

fn list(ids: &[i64], as_of: i64) -> Value {
    serde_json::to_value(ListResponse {
        items: ids
            .iter()
            .map(|&i| job(i, 1, json!({"state": "pending"})))
            .collect(),
        next_after: None,
        as_of,
    })
    .unwrap()
}

#[tokio::test]
async fn list_watch_resnapshots_after_410() {
    let server = Scripted::start(vec![
        Reply::Http(200, list(&[1], 10)),
        Reply::Http(
            410,
            api_error(Code::ResyncRequired, json!({"oldest_seq": 40})),
        ),
        Reply::Http(200, list(&[1, 2], 50)),
        Reply::WsHold(vec![caught_up(50), ev(51)]),
    ])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let mut s = Box::pin(
        client
            .project("default")
            .jobs()
            .list_watch(JobFilter::default()),
    );
    let items = take(&mut s, 3).await;
    let items: Vec<ListWatchEvent<Job>> = items.into_iter().map(Result::unwrap).collect();
    assert!(matches!(&items[0], ListWatchEvent::Snapshot { items, as_of: 10 } if items.len() == 1));
    assert!(matches!(&items[1], ListWatchEvent::Snapshot { items, as_of: 50 } if items.len() == 2));
    assert!(matches!(&items[2], ListWatchEvent::Event(e) if e.seq() == 51));
    assert_eq!(
        server.targets(),
        [
            "/api/v1/projects/default/jobs?limit=1000&order=asc",
            "/api/v1/projects/default/jobs/watch?since=10",
            "/api/v1/projects/default/jobs?limit=1000&order=asc",
            "/api/v1/projects/default/jobs/watch?since=50",
        ]
    );
}

#[tokio::test]
async fn log_tail_resumes_and_ends_at_eof() {
    let server = Scripted::start(vec![
        Reply::WsDrop(vec![chunk(0), chunk(1)]),
        Reply::WsClose(vec![
            chunk(1),
            serde_json::to_value(LogFrame::Heartbeat).unwrap(),
            chunk(2),
            serde_json::to_value(LogFrame::Eof { last_seq: Some(2) }).unwrap(),
        ]),
    ])
    .await;
    let client = Client::new(&server.url, TOKEN).unwrap();
    let tail = client
        .logs(JobId(42), TaskKey::new("build").unwrap())
        .tail(None);
    let seqs: Vec<i32> = tokio::time::timeout(
        Duration::from_secs(10),
        tail.map_ok(|c| c.seq).try_collect::<Vec<_>>(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(seqs, [0, 1, 2]);
    assert_eq!(
        server.targets(),
        [
            "/api/v1/jobs/42/tasks/build/logs/watch",
            "/api/v1/jobs/42/tasks/build/logs/watch?after=1",
        ]
    );
}
