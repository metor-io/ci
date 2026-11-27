//! Startup steps before registration (plan 05 §3): waiting for the API (D36) and the
//! duplicate-instance guard (D48).

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_client::Backoff;
use metor_ci_types::api::{Ref, ServerInfo};

use crate::api::ControlPlane;
use crate::error::RunnerError;

/// `GET /info`, retrying with backoff (1 s to 30 s) until the API answers.
pub(crate) async fn wait_for_api<C: ControlPlane>(cp: &C) -> Result<ServerInfo, RunnerError> {
    let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(30));
    loop {
        match cp.info().await {
            Ok(info) => return Ok(info),
            Err(e) if e.is_transient() => {
                tracing::warn!(error = %e, "API unreachable; retrying");
                backoff.sleep().await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Fails with [`RunnerError::NameLiveElsewhere`] if another process is heartbeating as `name`.
///
/// A `last_seen` within `2 × heartbeat` of the server's `now` may belong to a live twin or to our
/// own crashed predecessor, so the guard waits that long and checks whether `last_seen` moved.
/// Without it, orphan recovery would abandon the twin's jobs. `takeover` skips the wait.
pub(crate) async fn duplicate_guard<C: ControlPlane>(
    cp: &C,
    name: &str,
    heartbeat: Duration,
    now: DateTime<Utc>,
    takeover: bool,
) -> Result<(), RunnerError> {
    let first = match cp.runner(Ref::Name(name.into())).await {
        Ok(o) => o,
        Err(e) if e.is_not_found() => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let window = heartbeat * 2;
    let recent = now - first.spec.last_seen < TimeDelta::from_std(window).unwrap_or(TimeDelta::MAX);
    if !recent || takeover {
        return Ok(());
    }
    tracing::info!(name, wait = ?window, "runner was seen recently; checking for a live twin");
    tokio::time::sleep(window).await;
    let again = cp.runner(Ref::Id(first.id)).await?;
    if again.spec.last_seen != first.spec.last_seen {
        return Err(RunnerError::NameLiveElsewhere(name.into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCp;

    #[tokio::test(start_paused = true)]
    async fn duplicate_guard_exits_when_last_seen_advances() {
        let cp = FakeCp::default();
        let twin = cp.insert_runner("r1");
        let beat = {
            let cp = cp.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                cp.touch(&twin).await.unwrap();
            })
        };
        let err = duplicate_guard(&cp, "r1", Duration::from_secs(2), Utc::now(), false)
            .await
            .unwrap_err();
        assert!(matches!(err, RunnerError::NameLiveElsewhere(_)));
        beat.await.unwrap();
        // Nobody heartbeating: the guard passes after the wait.
        duplicate_guard(&cp, "r1", Duration::from_secs(2), Utc::now(), false)
            .await
            .unwrap();
        duplicate_guard(&cp, "missing", Duration::from_secs(2), Utc::now(), false)
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn takeover_skips_guard() {
        let cp = FakeCp::default();
        cp.insert_runner("r1");
        let start = tokio::time::Instant::now();
        duplicate_guard(&cp, "r1", Duration::from_secs(10), Utc::now(), true)
            .await
            .unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(cp.lock().runner_gets, 1);
    }
}
