//! Startup: waiting for the API, the duplicate-instance guard (D48) and registration (D34).

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_types::api::{Ref, ServerInfo};
use metor_ci_types::{Object, Runner, RunnerId};

use crate::api::{Backoff, ControlPlane};
use crate::error::RunnerError;
use crate::metadata::Metadata;

/// Who this runner is once registered.
#[derive(Clone, Debug)]
pub struct RunnerHandle {
    pub id: RunnerId,
    pub name: String,
    /// The metadata the server stored; selectors match against it.
    pub metadata: Metadata,
}

/// `GET /info`, retrying with backoff (1 s to 30 s) until the API answers (D36).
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

/// D48: if `name`'s `last_seen` is within `2 × heartbeat` of `now`, wait that long and fail if
/// it moved. `takeover` skips the wait.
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

/// Creates the runner or replaces its metadata.
pub(crate) async fn register<C: ControlPlane>(
    cp: &C,
    name: &str,
    metadata: Metadata,
) -> Result<Object<Runner>, RunnerError> {
    let obj = cp.register(name, metadata).await?;
    tracing::info!(id = %obj.id, name, "registered");
    Ok(obj)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fake::FakeCp;

    #[tokio::test]
    async fn register_creates_when_missing() {
        let cp = FakeCp::default();
        let obj = register(&cp, "r1", Metadata::from([("os".into(), json!("linux"))]))
            .await
            .unwrap();
        assert_eq!(obj.name, "r1");
        assert_eq!(cp.lock().runners.len(), 1);
    }

    #[tokio::test]
    async fn register_replaces_metadata() {
        let cp = FakeCp::default();
        let first = register(&cp, "r1", Metadata::from([("tags".into(), json!(["a"]))]))
            .await
            .unwrap();
        let second = register(&cp, "r1", Metadata::from([("os".into(), json!("linux"))]))
            .await
            .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(
            second.spec.metadata,
            Metadata::from([("os".into(), json!("linux"))])
        );
    }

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
