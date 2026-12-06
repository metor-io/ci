//! The artifact sweeper: expires bytes past retention (D185), drops uploads never completed,
//! and deletes queued bytes from the store.

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use sqlx::PgPool;
use tokio::time::MissedTickBehavior;
use tokio_util::task::TaskTracker;

use super::reaper::under_advisory_lock;
use crate::AppState;
use crate::db::sql;
use crate::error::Result;
use crate::model::artifact;
use crate::store::ArtifactStore;

/// How many artifacts or keys one step of a sweep handles.
const BATCH: i64 = 500;

/// How long past its URL's expiry an upload is kept before it's abandoned.
const UPLOAD_GRACE: Duration = Duration::from_secs(3600);

/// What one sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub expired: u64,
    pub abandoned: u64,
    pub deleted: u64,
}

/// Starts the sweep loop when there is a store; it stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    let Some(store) = state.artifacts.clone() else {
        return;
    };
    let pool = state.pool.clone();
    let shutdown = state.shutdown.clone();
    tracker.spawn(async move {
        let mut tick = tokio::time::interval(store.sweep_interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => {}
            }
            match sweep_once(&pool, &store).await {
                Ok(Some(s)) if s != Swept::default() => tracing::info!(
                    expired = s.expired,
                    abandoned = s.abandoned,
                    deleted = s.deleted,
                    "swept artifacts"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "artifact sweep failed"),
            }
        }
    });
}

/// One sweep, under an advisory lock so one server sweeps at a time. Returns `None` if another
/// holds it.
pub async fn sweep_once(pool: &PgPool, store: &ArtifactStore) -> Result<Option<Swept>> {
    under_advisory_lock(pool, sql::ARTIFACT_SWEEP_KEY, || async {
        let now = Utc::now();
        let mut swept = Swept::default();
        if let Some(retention) = store.retention {
            swept.expired = artifact::expire(pool, now - delta(retention), BATCH).await?;
        }
        let stale = delta(store.upload_ttl() + UPLOAD_GRACE);
        swept.abandoned = artifact::abandon(pool, now - stale, BATCH).await?;
        swept.deleted = artifact::drain_deletions(pool, store, BATCH).await?;
        Ok(swept)
    })
    .await
}

fn delta(d: Duration) -> TimeDelta {
    TimeDelta::from_std(d).unwrap_or(TimeDelta::MAX)
}
