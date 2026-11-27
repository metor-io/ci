//! Timers that work natively (tokio) and in the browser (`setTimeout`).
//!
//! The client never spawns; callers drive its futures, so these only need a timer source, not a
//! runtime of their own.

use std::time::Duration;

/// The deadline of [`timeout`] passed.
#[derive(Debug)]
pub(crate) struct Elapsed;

/// Waits for `d`.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

/// Waits for `d`.
#[cfg(target_family = "wasm")]
pub(crate) async fn sleep(d: Duration) {
    let ms = i32::try_from(d.as_millis()).unwrap_or(i32::MAX);
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        // Without a window (a worker, say) the timer can't be armed; the sleep then ends at once
        // and the caller's backoff simply retries sooner.
        let armed = web_sys::window()
            .map(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms));
        if !matches!(armed, Some(Ok(_))) {
            let _ = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// Runs `fut`, giving up after `d`.
pub(crate) async fn timeout<F: Future>(d: Duration, fut: F) -> Result<F::Output, Elapsed> {
    use futures_util::future::{Either, select};

    let fut = std::pin::pin!(fut);
    let timer = std::pin::pin!(sleep(d));
    match select(fut, timer).await {
        Either::Left((out, _)) => Ok(out),
        Either::Right(((), _)) => Err(Elapsed),
    }
}

/// A uniformly random duration in `[0, max]`, for backoff jitter.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn jitter(max: Duration) -> Duration {
    let ms = u64::try_from(max.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rand::random_range(0..=ms))
}

/// A uniformly random duration in `[0, max]`, for backoff jitter.
#[cfg(target_family = "wasm")]
pub(crate) fn jitter(max: Duration) -> Duration {
    max.mul_f64(js_sys::Math::random())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_fires_and_passes() {
        assert!(
            timeout(Duration::from_millis(5), std::future::pending::<()>())
                .await
                .is_err()
        );
        assert_eq!(
            timeout(Duration::from_secs(5), async { 7 }).await.unwrap(),
            7
        );
        for _ in 0..100 {
            assert!(jitter(Duration::from_millis(10)) <= Duration::from_millis(10));
        }
    }
}
