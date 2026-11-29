//! The pruner (plan 03 §10): deletes events past retention in short batches and advances
//! `event_watermark.pruned_through` in the same transaction (D44.10), then webhook deliveries past
//! theirs (D95), then ended sessions and old sign-in attempts (plan 10 §5). Logs are never pruned
//! by age (D41).

use std::time::Duration;

use sqlx::PgPool;
use tokio::time::MissedTickBehavior;
use tokio_util::task::TaskTracker;

use super::reaper::under_advisory_lock;
use crate::AppState;
use crate::db::sql;
use crate::error::Result;

/// Starts the prune loop; it stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    let pool = state.pool.clone();
    let shutdown = state.shutdown.clone();
    let interval = Duration::from_secs(state.cfg.prune_interval_secs.max(1));
    let retention = Duration::from_secs(state.cfg.event_retention_hours.saturating_mul(3600));
    let deliveries = Duration::from_secs(state.cfg.delivery_retention_hours.saturating_mul(3600));
    tracker.spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => {}
            }
            match under_advisory_lock(&pool, sql::PRUNE_KEY, || prune_once(&pool, retention)).await
            {
                Ok(Some(n)) if n > 0 => tracing::info!(events = n, "pruned events"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "event prune failed"),
            }
            match under_advisory_lock(&pool, sql::PRUNE_KEY, || {
                prune_deliveries(&pool, deliveries)
            })
            .await
            {
                Ok(Some(n)) if n > 0 => tracing::info!(deliveries = n, "pruned webhook deliveries"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "delivery prune failed"),
            }
            // Sign-in attempts share the delivery retention.
            match under_advisory_lock(&pool, sql::PRUNE_KEY, || {
                crate::model::session::prune(&pool, deliveries)
            })
            .await
            {
                Ok(Some(n)) if n > 0 => tracing::info!(rows = n, "pruned sessions and sign-ins"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "session prune failed"),
            }
        }
    });
}

/// Deletes every event older than `retention`, one transaction per batch of 10000, until none
/// are left. Returns the number of events deleted. Takes no lock; the loop runs it under
/// `PRUNE_KEY`.
pub async fn prune_once(pool: &PgPool, retention: Duration) -> Result<u64> {
    let secs = retention.as_secs_f64();
    let mut total = 0u64;
    loop {
        let mut tx = pool.begin().await?;
        let (n,): (i64,) = sqlx::query_as(sql::PRUNE_BATCH)
            .bind(secs)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        if n <= 0 {
            return Ok(total);
        }
        total += n as u64;
    }
}

/// Deletes every webhook delivery older than `retention`, in batches of 10000. Returns the
/// number deleted. Deliveries take no part in the watch horizon, so batches can be large.
pub async fn prune_deliveries(pool: &PgPool, retention: Duration) -> Result<u64> {
    let secs = retention.as_secs_f64();
    let mut total = 0u64;
    loop {
        let (n,): (i64,) = sqlx::query_as(sql::DELIVERY_PRUNE)
            .bind(secs)
            .fetch_one(pool)
            .await?;
        if n <= 0 {
            return Ok(total);
        }
        total += n as u64;
    }
}
