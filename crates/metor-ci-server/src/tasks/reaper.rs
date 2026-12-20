//! The reaper: fails jobs whose runner is gone or stale, and cancels gates that timed out. Runner staleness is
//! derived from `last_seen` and never written.

use std::future::Future;

use chrono::TimeDelta;
use metor_ci_types::JobId;
use sqlx::PgPool;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::AppState;
use crate::db::sql;
use crate::db::with_retry;
use crate::error::Result;
use crate::model;

/// Starts the reaper loop; it stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    let pool = state.pool.clone();
    let shutdown = state.shutdown.clone();
    let interval = state.cfg.reaper_interval();
    let stale = state.cfg.stale_after();
    tracker.spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Err(e) = sweep(&pool, stale, &shutdown).await {
                tracing::warn!(error = %e, "reaper sweep failed");
            }
        }
    });
}

/// One sweep: reaps every job whose runner is missing or stale for `stale_after`.
///
/// Returns `None` if another sweeper holds the advisory lock, otherwise the reaped job ids.
pub async fn reap_once(pool: &PgPool, stale_after: TimeDelta) -> Result<Option<Vec<JobId>>> {
    sweep(pool, stale_after, &CancellationToken::new()).await
}

async fn sweep(
    pool: &PgPool,
    stale_after: TimeDelta,
    shutdown: &CancellationToken,
) -> Result<Option<Vec<JobId>>> {
    under_advisory_lock(pool, sql::REAPER_KEY, || async move {
        let secs = stale_after.as_seconds_f64();
        let victims: Vec<(i64,)> = sqlx::query_as(sql::REAPER_VICTIMS)
            .bind(secs)
            .fetch_all(pool)
            .await?;
        let mut reaped = Vec::new();
        for (id,) in victims {
            if shutdown.is_cancelled() {
                break;
            }
            let id = JobId(id);
            // One job failing to reap (e.g. contention past the retry budget) doesn't stop the
            // sweep; the next one picks it up again.
            match with_retry(pool, |tx| model::job::reap(tx, id, stale_after)).await {
                Ok(true) => {
                    tracing::info!(job = %id, "reaped job: runner lost");
                    reaped.push(id);
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(job = %id, error = %e, "reaping job failed"),
            }
        }
        expire_gates(pool, shutdown).await?;
        Ok(reaped)
    })
    .await
}

/// Cancels the gates nobody submitted within their timeout (D289).
async fn expire_gates(pool: &PgPool, shutdown: &CancellationToken) -> Result<()> {
    let expired: Vec<i64> = sqlx::query_scalar(sql::EXPIRED_GATES)
        .fetch_all(pool)
        .await?;
    for id in expired {
        if shutdown.is_cancelled() {
            break;
        }
        let id = JobId(id);
        match with_retry(pool, |tx| model::gate::expire(tx, id)).await {
            Ok(true) => tracing::info!(job = %id, "cancelled gate: timed out"),
            Ok(false) => {}
            Err(e) => tracing::warn!(job = %id, error = %e, "cancelling a timed-out gate failed"),
        }
    }
    Ok(())
}

/// Runs `f` while holding the session advisory lock `key` on a dedicated pooled connection, or
/// returns `None` if it is held elsewhere. The connection is closed instead of returned to the
/// pool if the unlock doesn't happen (an error, or the future being dropped mid-sweep), so a
/// session lock never leaks into the pool.
pub(crate) async fn under_advisory_lock<T, F, Fut>(
    pool: &PgPool,
    key: i64,
    f: F,
) -> Result<Option<T>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut conn = pool.acquire().await?;
    let (got,): (bool,) = sqlx::query_as(sql::TRY_ADVISORY_LOCK)
        .bind(key)
        .fetch_one(&mut *conn)
        .await?;
    if !got {
        return Ok(None);
    }
    let mut guard = LockConn {
        conn,
        unlocked: false,
    };
    let out = f().await;
    let unlocked: std::result::Result<(bool,), _> = sqlx::query_as(sql::ADVISORY_UNLOCK)
        .bind(key)
        .fetch_one(&mut *guard.conn)
        .await;
    guard.unlocked = matches!(unlocked, Ok((true,)));
    out.map(Some)
}

/// A pooled connection holding a session advisory lock; see [`under_advisory_lock`].
pub(crate) struct LockConn {
    conn: PoolConnection<Postgres>,
    unlocked: bool,
}

impl Drop for LockConn {
    fn drop(&mut self) {
        if !self.unlocked {
            self.conn.close_on_drop();
        }
    }
}
