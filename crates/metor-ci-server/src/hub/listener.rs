//! The listener and delivery loop: `LISTEN` turns notifications into wakeups, and
//! each wakeup advances the horizon and broadcasts the newly final events in seq order.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::horizon::Horizon;
use super::{EventRecord, Inner};
use crate::db::{EVENTS_CHANNEL, EventRow, LOGS_CHANNEL, sql};
use crate::error::ServerError;

const PAGE: i64 = 500;
const PENDING_TICK: Duration = Duration::from_millis(250);
const SAFETY_TICK: Duration = Duration::from_secs(5);

pub(super) fn start(inner: Arc<Inner>, shutdown: CancellationToken, tracker: &TaskTracker) {
    tracker.spawn(listen(inner.clone(), shutdown.clone()));
    tracker.spawn(deliver_loop(inner, shutdown));
}

async fn connect(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut l = PgListener::connect_with(pool).await?;
    l.listen_all([EVENTS_CHANNEL, LOGS_CHANNEL]).await?;
    Ok(l)
}

/// Turns notifications into wakeups. Reconnects with backoff; every (re)connect wakes everyone,
/// since notifications may have been lost meanwhile.
async fn listen(inner: Arc<Inner>, shutdown: CancellationToken) {
    let mut listener: Option<PgListener> = None;
    let mut backoff = Duration::from_millis(250);
    loop {
        let Some(l) = listener.as_mut() else {
            let r = tokio::select! {
                _ = shutdown.cancelled() => return,
                r = connect(&inner.pool) => r,
            };
            match r {
                Ok(l) => {
                    listener = Some(l);
                    backoff = Duration::from_millis(250);
                    inner.listener_ok.store(true, Ordering::Release);
                    inner.wake.notify_one();
                    inner.logs.wake_all();
                }
                Err(e) => {
                    inner.listener_ok.store(false, Ordering::Release);
                    tracing::warn!(error = %e, "event listener cannot connect; retrying");
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(SAFETY_TICK);
                }
            }
            continue;
        };
        let r = tokio::select! {
            _ = shutdown.cancelled() => return,
            r = l.try_recv() => r,
        };
        match r {
            Ok(Some(n)) if n.channel() == EVENTS_CHANNEL => inner.wake.notify_one(),
            Ok(Some(n)) if n.channel() == LOGS_CHANNEL => inner.logs.wake(n.payload()),
            Ok(Some(_)) => {}
            Ok(None) => {
                // sqlx already reconnected and re-listened.
                tracing::warn!("event listener connection lost; reconnected");
                inner.wake.notify_one();
                inner.logs.wake_all();
            }
            Err(e) => {
                inner.listener_ok.store(false, Ordering::Release);
                tracing::warn!(error = %e, "event listener failed; reconnecting");
                listener = None;
            }
        }
    }
}

/// Settles the horizon (up to 1 s), publishes the initial head, then delivers on every wakeup.
async fn deliver_loop(inner: Arc<Inner>, shutdown: CancellationToken) {
    let mut h = Horizon::default();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut probed = false;
    loop {
        match h.advance(&inner.pool).await {
            Ok(_) => probed = true,
            Err(e) => tracing::warn!(error = %e, "watch horizon probe failed"),
        }
        if probed && (!h.is_pending() || Instant::now() >= deadline) {
            break;
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = sleep(Duration::from_millis(20)) => {}
        }
    }
    let mut cursor = h.safe_seq();
    if cursor == 0 && h.is_pending() {
        // A long-running transaction stalled the initial horizon beyond 1 s; seed the cursor at
        // the latest committed event so the hub does not replay retained history once it clears.
        if let Ok(max_seq) = sqlx::query_scalar::<_, i64>(sql::EVENTS_MAX_SEQ)
            .fetch_one(&inner.pool)
            .await
        {
            cursor = max_seq;
        }
    }
    inner.head.store(cursor, Ordering::Release);
    inner.sent.store(cursor, Ordering::Release);
    inner.ready.send_replace(true);
    let mut safety = interval(SAFETY_TICK);
    safety.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut stall_logged: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = inner.wake.notified() => {}
            _ = sleep(PENDING_TICK), if h.is_pending() => {}
            _ = safety.tick() => {}
        }
        if let Err(e) = deliver(&inner, &mut h, &mut cursor).await {
            tracing::warn!(error = %e, "watch delivery failed");
        }
        check_stall(&inner, &h, &mut stall_logged).await;
    }
}

/// Advances the horizon and broadcasts every event in `(cursor, safe]`. Only seqs at or below
/// the horizon are read, so an event that commits after a higher seq is never skipped.
async fn deliver(inner: &Inner, h: &mut Horizon, cursor: &mut i64) -> Result<(), ServerError> {
    let safe = h.advance(&inner.pool).await?;
    while *cursor < safe {
        let rows: Vec<EventRow> = sqlx::query_as(sql::EVENTS_RANGE)
            .bind(*cursor)
            .bind(safe)
            .bind(PAGE)
            .fetch_all(&inner.pool)
            .await?;
        let upto = match rows.last() {
            Some(r) if rows.len() as i64 == PAGE => r.seq,
            _ => safe,
        };
        // The head covers these events before any of them is broadcast, so a watcher that
        // subscribed and then read a lower head receives them live.
        inner.head.store(upto, Ordering::Release);
        for row in rows {
            let _ = inner.tx.send(Arc::new(EventRecord::new(row)));
        }
        inner.sent.store(upto, Ordering::Release);
        *cursor = upto;
    }
    Ok(())
}

type Blocker = (i32, String, Option<String>, f64, String);

/// Flags `/healthz` and names the blocking backends while a pair waits too long.
async fn check_stall(inner: &Inner, h: &Horizon, logged: &mut Option<Instant>) {
    let Some(p) = h
        .oldest()
        .filter(|p| p.at.elapsed() >= inner.stall_warn.max(Duration::from_millis(1)))
    else {
        if inner.stalled.swap(false, Ordering::AcqRel) {
            tracing::info!("watch delivery resumed");
        }
        *logged = None;
        return;
    };
    inner.stalled.store(true, Ordering::Release);
    if logged.is_some_and(|t| t.elapsed() < inner.stall_warn) {
        return;
    }
    *logged = Some(Instant::now());
    let blockers: Vec<Blocker> = sqlx::query_as(sql::HORIZON_BLOCKERS)
        .bind(p.x)
        .fetch_all(&inner.pool)
        .await
        .unwrap_or_default();
    let blockers: Vec<String> = blockers
        .into_iter()
        .map(|(pid, state, xid, secs, query)| {
            format!(
                "pid={pid} xid={} state={state} open={secs:.0}s query={query:?}",
                xid.unwrap_or_default()
            )
        })
        .collect();
    tracing::warn!(
        waiting_seq = p.m,
        waiting_secs = p.at.elapsed().as_secs(),
        ?blockers,
        "watch delivery stalled by a long transaction (consider idle_in_transaction_session_timeout)"
    );
}
