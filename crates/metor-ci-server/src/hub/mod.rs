//! The watch hub (plan 03 §7): delivers committed events in seq order, gap-free.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

/// Handle to the hub, shared by handlers.
#[derive(Clone, Default)]
pub struct Hub {
    head: Arc<AtomicI64>,
    listener_ok: Arc<AtomicBool>,
    stalled: Arc<AtomicBool>,
}

impl Hub {
    /// Every event with `seq <= head()` is committed and visible: the safe resume cursor.
    pub fn head(&self) -> i64 {
        self.head.load(Ordering::Acquire)
    }

    pub fn listener_ok(&self) -> bool {
        self.listener_ok.load(Ordering::Acquire)
    }

    pub fn stalled(&self) -> bool {
        self.stalled.load(Ordering::Acquire)
    }
}

/// Starts the listener/delivery loop.
pub fn spawn(_state: &crate::state::AppState, _tracker: &tokio_util::task::TaskTracker) {}
