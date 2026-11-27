//! Heartbeat (plan 05 §4.1, D35): the runner PUTs its own object every `heartbeat_secs`, which
//! the server treats as a touch of `last_seen`.
//!
//! A successful touch leaves `version` alone, so the cached object stays valid until someone
//! else edits it; a 409 re-reads it. The merged metadata is not re-asserted until the next start.

use std::time::Duration;

use metor_ci_types::api::Ref;
use metor_ci_types::{Object, Runner};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::api::ControlPlane;
use crate::error::RunnerError;

/// One touch. Only a deleted runner object is fatal: it is never re-created, because jobs
/// reference its id.
pub(crate) async fn beat<C: ControlPlane>(
    cp: &C,
    cached: &mut Object<Runner>,
) -> Result<(), RunnerError> {
    match cp.touch(cached).await {
        Ok(o) => {
            if o.version != cached.version {
                tracing::warn!("runner object modified externally");
            }
            *cached = o;
        }
        Err(e) if e.is_not_found() => return Err(RunnerError::ObjectDeleted),
        Err(e) if e.is_conflict() => {
            tracing::warn!("runner object modified externally");
            match cp.runner(Ref::Id(cached.id)).await {
                Ok(o) => *cached = o,
                Err(e) if e.is_not_found() => return Err(RunnerError::ObjectDeleted),
                Err(e) => tracing::warn!(error = %e, "re-reading the runner object failed"),
            }
        }
        Err(e) => tracing::warn!(error = %e, "heartbeat failed"),
    }
    Ok(())
}

/// Touches every `period` until `stop`.
pub(crate) async fn run<C: ControlPlane>(
    cp: C,
    mut cached: Object<Runner>,
    period: Duration,
    stop: CancellationToken,
) -> Result<(), RunnerError> {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = tick.tick() => beat(&cp, &mut cached).await?,
        }
    }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::Code;
    use serde_json::Value;

    use super::*;
    use crate::fake::{FakeCp, api_err};

    #[tokio::test]
    async fn touch_keeps_cached_version() {
        let cp = FakeCp::default();
        let mut me = cp.insert_runner("r");
        let (v, seen) = (me.version, me.spec.last_seen);
        tokio::time::sleep(Duration::from_millis(2)).await;
        beat(&cp, &mut me).await.unwrap();
        assert_eq!(me.version, v);
        assert!(me.spec.last_seen > seen);
        assert_eq!(cp.lock().runner_gets, 0);
    }

    #[tokio::test]
    async fn refetches_on_409() {
        let cp = FakeCp::default();
        let mut me = cp.insert_runner("r");
        cp.lock()
            .touch_errors
            .push_back(api_err(Code::VersionConflict, "conflict", Value::Null));
        cp.lock().runners.get_mut(&me.id).unwrap().version += 5;
        beat(&cp, &mut me).await.unwrap();
        assert_eq!(cp.lock().runner_gets, 1);
        assert_eq!(me.version, cp.lock().runners[&me.id].version);
    }

    #[tokio::test]
    async fn fatal_on_404() {
        let cp = FakeCp::default();
        let mut me = cp.insert_runner("r");
        cp.lock().runners.clear();
        assert!(matches!(
            beat(&cp, &mut me).await,
            Err(RunnerError::ObjectDeleted)
        ));
        let stop = CancellationToken::new();
        let res = run(cp, me, Duration::from_millis(5), stop).await;
        assert!(matches!(res, Err(RunnerError::ObjectDeleted)));
    }
}
