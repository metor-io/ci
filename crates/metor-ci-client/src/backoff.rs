//! Exponential backoff with full jitter.

use std::time::Duration;

/// Exponential backoff with full jitter.
///
/// The ceiling starts at `base`, doubles after every delay and stops at `cap`; each delay is drawn
/// uniformly from zero to the current ceiling. [`reset`](Self::reset) starts over after a
/// success.
///
/// [`Backoff::default`] is the policy for retrying API calls and reconnecting watches: 250 ms
/// to 30 s.
#[derive(Clone, Debug)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    attempt: u32,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(Duration::from_millis(250), Duration::from_secs(30))
    }
}

impl Backoff {
    /// A backoff whose ceiling grows from `base` to `cap`.
    pub const fn new(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            cap,
            attempt: 0,
        }
    }

    /// Starts over from `base`.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// A random delay in `[0, min(cap, base * 2^attempt)]`, then bumps the attempt.
    pub fn next_delay(&mut self) -> Duration {
        let ceil = self
            .base
            .saturating_mul(1 << self.attempt.min(20))
            .min(self.cap);
        self.attempt = self.attempt.saturating_add(1);
        let ms = u64::try_from(ceil.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(rand::random_range(0..=ms))
    }

    /// Sleeps for [`next_delay`](Self::next_delay).
    pub async fn sleep(&mut self) {
        tokio::time::sleep(self.next_delay()).await;
    }
}
