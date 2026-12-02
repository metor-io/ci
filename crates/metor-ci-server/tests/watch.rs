//! Watch hub and WebSocket watch endpoints (plan 03 §7, §12 "watch").

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::*;
use futures_util::StreamExt;
use metor_ci_auth::Role;
use metor_ci_server::config::ServerConfig;
use metor_ci_server::db::sql;
use metor_ci_server::db::with_retry;
use metor_ci_server::hub::{Hub, Out, Subscription, WatchFilter};
use metor_ci_server::model;
use metor_ci_server::testing::{TestServer, spawn_test_server, spawn_test_server_with};
use metor_ci_types::api::headers::{WS_PROTOCOL, bearer_protocol};
use metor_ci_types::api::{Put, Ref};
use metor_ci_types::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, PartialEq)]
enum Frame {
    Json(Value),
    Close(u16),
}

async fn ws(
    server: &TestServer,
    path: &str,
    token: Option<&str>,
) -> Result<Socket, tungstenite::Error> {
    let url = format!("{}/api/v1{path}", server.url.replace("http://", "ws://"));
    let mut req = url.into_client_request()?;
    if let Some(t) = token {
        req.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {t}")).unwrap(),
        );
    }
    Ok(tokio_tungstenite::connect_async(req).await?.0)
}

async fn next(sock: &mut Socket, wait: Duration) -> Option<Frame> {
    loop {
        match timeout(wait, sock.next()).await.ok()?? {
            Ok(Message::Text(t)) => return Some(Frame::Json(serde_json::from_str(&t).unwrap())),
            Ok(Message::Close(f)) => return Some(Frame::Close(f.map_or(1005, |f| f.code.into()))),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

/// Reads frames until `caught_up`, returning its seq.
async fn caught_up(sock: &mut Socket) -> i64 {
    loop {
        match next(sock, Duration::from_secs(10)).await {
            Some(Frame::Json(v)) if v["type"] == "caught_up" => return v["seq"].as_i64().unwrap(),
            Some(Frame::Json(v)) if v["type"] == "event" => {}
            other => panic!("expected caught_up, got {other:?}"),
        }
    }
}

/// The next event's seq, skipping heartbeats; `None` if nothing arrives within `wait`.
async fn next_event(sock: &mut Socket, wait: Duration) -> Option<Value> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match next(sock, left).await? {
            Frame::Json(v) if v["type"] == "event" => return Some(v["event"].clone()),
            Frame::Json(v) if v["type"] == "heartbeat" => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
}

async fn setup(pool: PgPool) -> (TestServer, PgPool) {
    let server = spawn_test_server(pool.clone()).await;
    (server, pool)
}

async fn create_job_http(server: &TestServer) -> i64 {
    let body = json!({"name": "ci", "tasks": [{"id": "a", "cmds": ["true"]}]});
    let resp: Value = reqwest::Client::new()
        .post(format!("{}/api/v1/projects/default/jobs", server.url))
        .bearer_auth(&server.admin_token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    resp["version"].as_i64().unwrap()
}

/// Opens a transaction holding a seq the way `commit()` does: xid first, then nextval.
async fn hold_seq(pool: &PgPool) -> (sqlx::Transaction<'static, sqlx::Postgres>, i64) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(sql::ASSIGN_XID)
        .execute(&mut *tx)
        .await
        .unwrap();
    let seq: i64 = sqlx::query_scalar(sql::NEXTVAL)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, seq)
}

#[sqlx::test(migrations = false)]
async fn db_horizon_holds_back_until_lower_seq_commits(pool: PgPool) {
    let (server, _db) = setup(pool.clone()).await;
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch",
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    caught_up(&mut sock).await;
    let (mut held, low) = hold_seq(&pool).await;
    let high = create_job_http(&server).await;
    assert!(high > low);
    assert_eq!(
        next_event(&mut sock, Duration::from_millis(1500)).await,
        None
    );
    // Commit an event at the lower seq: a copy of the job's create, as an update.
    let (id, mut payload): (i64, Value) =
        sqlx::query_as("SELECT object_id, payload FROM events WHERE seq = $1")
            .bind(high)
            .fetch_one(&pool)
            .await
            .unwrap();
    payload["version"] = low.into();
    sqlx::query(sql::INSERT_EVENT)
        .bind(low)
        .bind("job")
        .bind(id)
        .bind("update")
        .bind(payload)
        .bind(json!({"state": {"state": "pending"}}))
        .execute(&mut *held)
        .await
        .unwrap();
    held.commit().await.unwrap();
    let a = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    let b = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    assert_eq!(
        (a["seq"].as_i64(), b["seq"].as_i64()),
        (Some(low), Some(high))
    );
    assert_eq!(a["op"], "update");
}

#[sqlx::test(migrations = false)]
async fn db_horizon_skips_rolled_back_seq(pool: PgPool) {
    let (server, _db) = setup(pool.clone()).await;
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch",
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    let start = caught_up(&mut sock).await;
    let (held, low) = hold_seq(&pool).await;
    assert!(low > start);
    let high = create_job_http(&server).await;
    assert_eq!(
        next_event(&mut sock, Duration::from_millis(800)).await,
        None
    );
    held.rollback().await.unwrap();
    let e = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    assert_eq!(e["seq"].as_i64(), Some(high));
    // The head moved past the rolled-back seq.
    let deadline = Instant::now() + Duration::from_secs(10);
    let as_of = loop {
        let resp = reqwest::Client::new()
            .get(format!("{}/api/v1/projects/default/jobs", server.url))
            .bearer_auth(&server.admin_token)
            .send()
            .await
            .unwrap();
        let v: Value = resp.json().await.unwrap();
        let as_of = v["as_of"].as_i64().unwrap();
        if as_of >= high || Instant::now() > deadline {
            break as_of;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(as_of >= high);
}

/// Bumps a runner's metadata `n` times, retrying on contention.
async fn write_runner(db: PgPool, mut r: Object<Runner>, n: usize) {
    for i in 0..n {
        let mut p = Put::from(&r);
        p.spec.metadata.insert("n".into(), json!(i));
        let (id, actor) = (Ref::Id(r.id), Actor::Runner(r.id));
        r = with_retry(&db, |tx| {
            let (p, id) = (p.clone(), id.clone());
            async move { model::runner::update(tx, &actor, &id, p).await }
        })
        .await
        .unwrap();
    }
}

async fn list_as_of(server: &TestServer) -> i64 {
    let v: Value = reqwest::Client::new()
        .get(format!("{}/api/v1/runners?limit=1", server.url))
        .bearer_auth(&server.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    v["as_of"].as_i64().unwrap()
}

/// Collects event seqs until `last` is reached; asserts they strictly increase.
async fn collect_until(sock: &mut Socket, last: i64) -> Vec<i64> {
    let mut seqs: Vec<i64> = Vec::new();
    while seqs.last().is_none_or(|&s| s < last) {
        let e = next_event(sock, Duration::from_secs(30))
            .await
            .unwrap_or_else(|| panic!("stalled after {:?} of {last}", seqs.last()));
        let seq = e["seq"].as_i64().unwrap();
        assert!(
            seqs.last().is_none_or(|&p| seq > p),
            "{seq} after {:?}",
            seqs.last()
        );
        seqs.push(seq);
    }
    seqs
}

/// Collects every event seq (backfill and live) until `last`; asserts they strictly increase and
/// that `caught_up` arrives once, at a cursor `>= since` covering everything before it.
async fn collect_from(sock: &mut Socket, since: i64, last: i64) -> Vec<i64> {
    let mut seqs: Vec<i64> = Vec::new();
    let mut caught = None;
    while caught.is_none() || seqs.last().is_none_or(|&s| s < last) {
        match next(sock, Duration::from_secs(30)).await {
            Some(Frame::Json(v)) if v["type"] == "caught_up" => {
                let seq = v["seq"].as_i64().unwrap();
                assert!(caught.is_none() && seq >= since && seqs.last().is_none_or(|&p| seq >= p));
                caught = Some(seq);
            }
            Some(Frame::Json(v)) if v["type"] == "event" => {
                let seq = v["event"]["seq"].as_i64().unwrap();
                assert!(
                    seq > since && seqs.last().is_none_or(|&p| seq > p),
                    "{seq} after {:?}",
                    seqs.last()
                );
                seqs.push(seq);
            }
            Some(Frame::Json(v)) if v["type"] == "heartbeat" => {}
            other => panic!("stalled after {:?} of {last}: {other:?}", seqs.last()),
        }
    }
    seqs
}

async fn runner_seqs(pool: &PgPool, after: i64) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT seq FROM events WHERE object_type = 'runner' AND seq > $1 ORDER BY seq",
    )
    .bind(after)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn gap_test(pool: PgPool, watch_buffer: usize) {
    let server = spawn_test_server_with(pool.clone(), |c| c.watch_buffer = watch_buffer).await;
    let db = pool.clone();
    let mut runners = Vec::new();
    for i in 0..8 {
        runners.push(new_runner(&db, &format!("r{i}")).await);
    }
    let start = list_as_of(&server).await;
    let mut early = ws(
        &server,
        &format!("/runners/watch?since={start}"),
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    let writers: Vec<_> = runners
        .into_iter()
        .map(|r| tokio::spawn(write_runner(db.clone(), r, 250)))
        .collect();
    // Join midway from a safe cursor.
    let deadline = Instant::now() + Duration::from_secs(30);
    while runner_seqs(&pool, start).await.len() < 1000 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mid = list_as_of(&server).await;
    let mut late = ws(
        &server,
        &format!("/runners/watch?since={mid}"),
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    for w in writers {
        w.await.unwrap();
    }
    let all = runner_seqs(&pool, start).await;
    assert!(all.len() >= 2000);
    let last = *all.last().unwrap();
    assert_eq!(collect_from(&mut early, start, last).await, all);
    assert_eq!(
        collect_from(&mut late, mid, last).await,
        runner_seqs(&pool, mid).await
    );
}

#[sqlx::test(migrations = false)]
async fn db_since_backfill_then_live_no_gap_no_dup(pool: PgPool) {
    gap_test(pool, 4096).await;
}

#[sqlx::test(migrations = false)]
async fn db_lagged_recovers(pool: PgPool) {
    gap_test(pool, 8).await;
}

async fn bare_hub(
    pool: PgPool,
    adjust: impl FnOnce(&mut ServerConfig),
) -> (Hub, CancellationToken) {
    let db = common::db(pool).await;
    let mut cfg = ServerConfig::new("127.0.0.1:0".parse().unwrap(), "", "");
    adjust(&mut cfg);
    let hub = Hub::new(db, &cfg);
    let token = CancellationToken::new();
    hub.start(token.clone(), &TaskTracker::new());
    (hub, token)
}

async fn recv_json(sub: &mut Subscription) -> Result<Value, Out> {
    match timeout(Duration::from_secs(15), sub.recv())
        .await
        .unwrap()
        .unwrap()
    {
        Out::Text(t) => Ok(serde_json::from_str(&t).unwrap()),
        other => Err(other),
    }
}

#[sqlx::test(migrations = false)]
async fn db_resync_below_watermark(pool: PgPool) {
    let (server, db) = setup(pool.clone()).await;
    let r = new_runner(&db, "r").await;
    write_runner(db.clone(), r, 3).await;
    let wm: i64 = sqlx::query_scalar("SELECT max(seq) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE event_watermark SET pruned_through = $1")
        .bind(wm)
        .execute(&pool)
        .await
        .unwrap();
    // Before the upgrade: plain 410.
    match ws(
        &server,
        &format!("/runners/watch?since={}", wm - 1),
        Some(&server.admin_token),
    )
    .await
    {
        Err(tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status(), 410);
            let body: Value = serde_json::from_slice(resp.body().as_deref().unwrap()).unwrap();
            assert_eq!(body["name"], "resync_required");
            assert_eq!(body["details"]["oldest_seq"], wm + 1);
        }
        other => panic!("expected 410, got {other:?}"),
    }
    let mut ok = ws(
        &server,
        &format!("/runners/watch?since={wm}"),
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    assert_eq!(caught_up(&mut ok).await, wm);
    // The client surfaces it as ResyncRequired.
    let client = metor_ci_client::Client::new(&server.url, &server.admin_token).unwrap();
    let mut w = client.runners().watch(Default::default(), Some(wm - 1));
    match w.next().await {
        Some(Err(metor_ci_client::Error::ResyncRequired { oldest_seq, .. })) => {
            assert_eq!(oldest_seq, wm + 1)
        }
        other => panic!("expected resync, got {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn db_resync_frame_4410_after_lag(pool: PgPool) {
    let (hub, _stop) = bare_hub(pool.clone(), |c| c.watch_buffer = 1).await;
    let db = pool.clone();
    let r = new_runner(&db, "r").await;
    let mut sub = hub
        .subscribe(WatchFilter::all::<Runner>(None), None)
        .await
        .unwrap();
    // Fill the 64-frame channel without reading so the broadcast receiver lags.
    write_runner(db.clone(), r, 100).await;
    let last: i64 = sqlx::query_scalar("SELECT max(seq) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    while hub.head() < last {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sqlx::query("UPDATE event_watermark SET pruned_through = $1")
        .bind(last)
        .execute(&pool)
        .await
        .unwrap();
    let mut saw_resync = false;
    loop {
        match recv_json(&mut sub).await {
            Ok(v) if v["type"] == "resync_required" => {
                assert_eq!(v["oldest_seq"], last + 1);
                saw_resync = true;
            }
            Ok(_) => {}
            Err(Out::Close(code, _)) => {
                assert_eq!(code, 4410);
                break;
            }
            Err(o) => panic!("{o:?}"),
        }
    }
    assert!(saw_resync);
}

#[sqlx::test(migrations = false)]
async fn db_prev_state_filter_departures(pool: PgPool) {
    let (server, db) = setup(pool.clone()).await;
    let r = new_runner(&db, "r").await;
    let token = server.mint(Role::User, None);
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch?state=running",
        Some(&token),
    )
    .await
    .unwrap();
    let start = caught_up(&mut sock).await;
    new_job(&db, &[]).await;
    let job = new_job(&db, &[]).await;
    let done = run_job(&db, &job, r.id, succeeded()).await;
    assert!(done.spec.state.is_terminal());
    with_retry(&db, |tx| model::job::delete(tx, job.id, None))
        .await
        .unwrap();
    let expected: Vec<i64> = sqlx::query_scalar(
        "SELECT seq FROM events WHERE object_type = 'job' AND seq > $1 AND \
         (payload->'state'->>'state' = 'running' OR (op <> 'create' AND prev_state->'state'->>'state' = 'running')) \
         ORDER BY seq",
    )
    .bind(start)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        *expected.last().unwrap(),
        done.version,
        "the departure is expected"
    );
    let got = collect_until(&mut sock, done.version).await;
    assert_eq!(got, expected);
    // The delete of a job last seen succeeded doesn't match `running`.
    assert_eq!(
        next_event(&mut sock, Duration::from_millis(800)).await,
        None
    );
}

#[sqlx::test(migrations = false)]
async fn db_heartbeat_advances_seq(pool: PgPool) {
    let db = common::db(pool.clone()).await;
    let cfg = ServerConfig::new("127.0.0.1:0".parse().unwrap(), "", "");
    let hub = Hub::new(db.clone(), &cfg).with_heartbeat(Duration::from_millis(300));
    let _stop = CancellationToken::new();
    hub.start(_stop.clone(), &TaskTracker::new());
    let mut sub = hub
        .subscribe(WatchFilter::all::<Runner>(None), None)
        .await
        .unwrap();
    let start = recv_json(&mut sub).await.unwrap();
    assert_eq!(start["type"], "caught_up");
    let job = new_job(&db, &[]).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let v = recv_json(&mut sub).await.unwrap();
        assert_eq!(v["type"], "heartbeat", "jobs never reach a runner watch");
        if v["seq"].as_i64().unwrap() >= job.version {
            break;
        }
        assert!(Instant::now() < deadline, "heartbeat never advanced");
    }
}

#[sqlx::test(migrations = false)]
async fn db_unauthorized_rejected_before_upgrade(pool: PgPool) {
    let (server, _db) = setup(pool).await;
    let status = |r: Result<Socket, tungstenite::Error>| match r {
        Err(tungstenite::Error::Http(resp)) => resp.status().as_u16(),
        Ok(_) => 101,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(
        status(ws(&server, "/projects/default/jobs/watch", None).await),
        401
    );
    assert_eq!(
        status(ws(&server, "/projects/default/jobs/watch", Some("garbage")).await),
        401
    );
    let other_root = metor_ci_auth::KeyPair::new();
    let foreign = metor_ci_auth::MintSpec {
        role: Role::Admin,
        runner_name: None,
        ttl: None,
    }
    .mint(&other_root, std::time::SystemTime::now())
    .unwrap();
    assert_eq!(
        status(ws(&server, "/runners/watch", Some(&foreign)).await),
        401
    );
    assert_eq!(
        status(
            ws(
                &server,
                "/projects/default/jobs/999999/watch",
                Some(&server.admin_token)
            )
            .await
        ),
        404
    );
    assert_eq!(
        status(
            ws(
                &server,
                "/runners/watch?online=true",
                Some(&server.admin_token)
            )
            .await
        ),
        400
    );
    assert_eq!(
        status(
            ws(
                &server,
                "/projects/default/jobs/watch",
                Some(&server.admin_token)
            )
            .await
        ),
        101
    );
}

#[sqlx::test(migrations = false)]
async fn db_long_tx_stall_flags_health_then_releases(pool: PgPool) {
    let server = spawn_test_server_with(pool.clone(), |c| c.watch_stall_warn_secs = 1).await;
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch",
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    caught_up(&mut sock).await;
    let mut long = pool.begin().await.unwrap();
    sqlx::query(sql::ASSIGN_XID)
        .execute(&mut *long)
        .await
        .unwrap();
    let seq = create_job_http(&server).await;
    let health = || async {
        let v: Value = reqwest::get(format!("{}/healthz", server.url))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["watch"].as_str().unwrap().to_string()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while health().await != "stalled" {
        assert!(Instant::now() < deadline, "never flagged stalled");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        next_event(&mut sock, Duration::from_millis(200)).await,
        None
    );
    long.commit().await.unwrap();
    let e = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    assert_eq!(e["seq"].as_i64(), Some(seq));
    let deadline = Instant::now() + Duration::from_secs(15);
    while health().await != "ok" {
        assert!(Instant::now() < deadline, "never recovered");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[sqlx::test(migrations = false)]
async fn db_ws_close_1001_on_shutdown(pool: PgPool) {
    let (server, _db) = setup(pool).await;
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch",
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    caught_up(&mut sock).await;
    drop(server);
    loop {
        match next(&mut sock, Duration::from_secs(10)).await {
            Some(Frame::Close(code)) => {
                assert_eq!(code, 1001);
                break;
            }
            Some(Frame::Json(_)) => {}
            None => panic!("no close frame"),
        }
    }
}

/// A TCP proxy whose connections can all be cut at once.
async fn proxy(target: String) -> (String, broadcast::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (cut, _) = broadcast::channel::<()>(4);
    let cut2 = cut.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut inbound, _)) = listener.accept().await else {
                return;
            };
            let target = target.clone();
            let mut stop = cut2.subscribe();
            tokio::spawn(async move {
                let Ok(mut outbound) = TcpStream::connect(target).await else {
                    return;
                };
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                    _ = stop.recv() => {}
                }
            });
        }
    });
    (format!("http://{addr}"), cut)
}

#[sqlx::test(migrations = false)]
async fn db_client_watch_resumes_across_disconnect(pool: PgPool) {
    let (server, db) = setup(pool.clone()).await;
    let (url, cut) = proxy(server.url.trim_start_matches("http://").to_string()).await;
    let r = new_runner(&db, "r").await;
    let start = list_as_of(&server).await;
    let client = metor_ci_client::Client::new(&url, &server.admin_token).unwrap();
    let mut w = client.runners().watch(Default::default(), Some(start));
    let writing = Arc::new(AtomicBool::new(true));
    let writer = {
        let (db, writing) = (db.clone(), writing.clone());
        tokio::spawn(async move {
            write_runner(db, r, 300).await;
            writing.store(false, Ordering::Release);
        })
    };
    let mut seqs = Vec::new();
    let mut cuts = 0;
    loop {
        if !writing.load(Ordering::Acquire) && seqs.last() == runner_seqs(&pool, start).await.last()
        {
            break;
        }
        let ev = timeout(Duration::from_secs(30), w.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        seqs.push(ev.seq());
        if seqs.len() % 100 == 50 {
            cuts += 1;
            let _ = cut.send(());
        }
    }
    writer.await.unwrap();
    assert_eq!(cuts, 3);
    assert_eq!(seqs, runner_seqs(&pool, start).await);
}

/// A [`Tx`](metor_ci_server::db::Tx) that has written but not committed holds back later seqs,
/// even when it never locked a row (D63: the xid is assigned before the first `nextval`).
#[sqlx::test(migrations = false)]
async fn db_horizon_holds_back_open_insert_only_tx(pool: PgPool) {
    let (server, db) = setup(pool.clone()).await;
    let mut sock = ws(
        &server,
        "/projects/default/jobs/watch",
        Some(&server.admin_token),
    )
    .await
    .unwrap();
    caught_up(&mut sock).await;
    let mut tx = metor_ci_server::db::Tx::begin(&db).await.unwrap();
    let (name, job) = create_job(&[("a", &[])], &[]).into_parts();
    let project = metor_ci_server::model::project::default_id(&pool)
        .await
        .unwrap();
    let low = tx.insert(Some(project), name, &job).await.unwrap().version;
    let high = create_job_http(&server).await;
    assert!(high > low);
    assert_eq!(
        next_event(&mut sock, Duration::from_millis(1500)).await,
        None
    );
    tx.commit().await.unwrap();
    let a = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    let b = next_event(&mut sock, Duration::from_secs(15))
        .await
        .unwrap();
    assert_eq!(
        (a["seq"].as_i64(), b["seq"].as_i64()),
        (Some(low), Some(high))
    );
}

async fn cancelled_job(db: &PgPool, parent: Option<JobId>) -> Object<Job> {
    let mut req = create_job(&[("a", &[])], &[]);
    req.parent = parent;
    let job = model::job::create(
        metor_ci_server::db::Tx::begin(db).await.unwrap(),
        &Actor::Admin,
        req,
    )
    .await
    .unwrap()
    .into_job()
    .unwrap();
    update_job(db, Actor::Admin, &job, |j| {
        j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: Default::default(),
        }
    })
    .await
    .unwrap()
}

async fn delete_job(db: &PgPool, id: JobId) {
    with_retry(db, |tx| model::job::delete(tx, id, None))
        .await
        .unwrap();
}

/// Waits until every event up to `seq` is final, so a `since` of `seq` replays nothing earlier.
async fn wait_head(hub: &Hub, seq: i64) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while hub.head() < seq {
        assert!(Instant::now() < deadline, "head stuck below {seq}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A watch with fixed criteria delivers deletes only for objects that passed them (plan 03
/// §7.4): ones matching at subscribe time, ones it delivered since, and ones deleted during the
/// backfill window, judged by their last stored payload.
#[sqlx::test(migrations = false)]
async fn db_filtered_watch_deletes_only_matches(pool: PgPool) {
    let (hub, _stop) = bare_hub(pool.clone(), |_| {}).await;
    let db = common::db(pool).await;
    let parent = new_job(&db, &[]).await.id;
    let old_child = cancelled_job(&db, Some(parent)).await;
    let gap_child = cancelled_job(&db, Some(parent)).await;
    let unrelated = cancelled_job(&db, None).await;
    wait_head(&hub, unrelated.version).await;
    let since = hub.head();
    delete_job(&db, gap_child.id).await;

    let filter = metor_ci_types::api::JobFilter {
        parent: Some(parent),
        ..Default::default()
    };
    let mut sub = hub
        .subscribe(WatchFilter::jobs(&filter), Some(since))
        .await
        .unwrap();
    let new_child = cancelled_job(&db, Some(parent)).await;
    delete_job(&db, old_child.id).await;
    delete_job(&db, unrelated.id).await;
    delete_job(&db, new_child.id).await;

    let mut deleted = Vec::new();
    while deleted.last() != Some(&new_child.id.0) {
        let frame = recv_json(&mut sub).await.unwrap();
        if frame["type"] == "event" && frame["event"]["op"] == "delete" {
            deleted.push(frame["event"]["id"].as_i64().unwrap());
        }
    }
    assert_eq!(deleted, [gap_child.id.0, old_child.id.0, new_child.id.0]);
}

/// D67: browsers authenticate watch and tail sockets with a `bearer.<token>` subprotocol.
#[sqlx::test(migrations = false)]
async fn db_ws_subprotocol_auth(pool: PgPool) {
    let (server, db) = setup(pool).await;
    let base = &server.url;
    let admin = bearer_protocol(&server.admin_token);
    let job = new_job(&db, &[]).await;
    let tail = format!("/api/v1/jobs/{}/tasks/a/logs/watch", job.id);
    let watch = "/api/v1/projects/default/jobs/watch";
    for path in [watch, &tail] {
        let r = ws_upgrade(base, path, None, &[WS_PROTOCOL, &admin]).await;
        assert_eq!(r.status, 101, "{path}: {:?}", r.body);
        assert_eq!(r.headers["sec-websocket-protocol"], WS_PROTOCOL);
    }
    // The header form echoes nothing when nothing was offered.
    let r = ws_upgrade(base, watch, Some(&server.admin_token), &[]).await;
    assert_eq!(r.status, 101);
    assert!(r.headers.get("sec-websocket-protocol").is_none());

    // The header wins over the subprotocol.
    let r = ws_upgrade(base, watch, Some("garbage"), &[WS_PROTOCOL, &admin]).await;
    assert_eq!((r.status, r.code()), (401, "MCI-2001"));
    let garbage = [WS_PROTOCOL, "bearer.garbage"];
    let r = ws_upgrade(base, watch, Some(&server.admin_token), &garbage).await;
    assert_eq!(r.status, 101);

    // Wrong protocol lists are rejected before the upgrade.
    let user = bearer_protocol(&server.mint(Role::User, None));
    let lists: [&[&str]; 4] = [
        &[&admin],
        &["other.v2", &admin],
        &[WS_PROTOCOL, &admin, &user],
        &[WS_PROTOCOL],
    ];
    for protocols in lists {
        let r = ws_upgrade(base, watch, None, protocols).await;
        assert_eq!((r.status, r.code()), (401, "MCI-2001"), "{protocols:?}");
    }

    // Plain requests never read the subprotocol.
    let offer = format!("{WS_PROTOCOL}, {admin}");
    let headers = [("sec-websocket-protocol", offer.as_str())];
    let r = call_with(
        base,
        reqwest::Method::GET,
        "/api/v1/projects/default/jobs",
        None,
        None,
        &headers,
    )
    .await;
    assert_eq!(r.status, 401);
}

/// Collects formatted traces.
#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// A subprotocol token never shows up in the server's traces, even at `trace` level.
#[sqlx::test(migrations = false)]
async fn db_subprotocol_token_not_traced(pool: PgPool) {
    let captured = Captured::default();
    // The test client's own handshake logs are not the server's.
    tracing_subscriber::fmt()
        .with_env_filter("trace,tungstenite=off,tokio_tungstenite=off")
        .with_ansi(false)
        .with_writer(captured.clone())
        .try_init()
        .expect("no other subscriber in this process");
    let (server, _db) = setup(pool).await;
    let token = server.mint(Role::User, None);
    let entry = bearer_protocol(&token);
    let watch = "/api/v1/projects/default/jobs/watch";
    let ok = ws_upgrade(&server.url, watch, None, &[WS_PROTOCOL, &entry]).await;
    assert_eq!(ok.status, 101);
    let rejected = ws_upgrade(&server.url, watch, None, &[&entry]).await;
    assert_eq!(rejected.status, 401);

    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains(watch), "nothing traced");
    assert!(!logs.contains(token.trim_end_matches('=')), "token traced");
}
