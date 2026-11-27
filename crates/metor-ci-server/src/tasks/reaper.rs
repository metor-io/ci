//! The reaper (plan 03 §10).

use tokio_util::task::TaskTracker;

use crate::state::AppState;

/// Starts the reaper loop.
pub fn spawn(_state: &AppState, _tracker: &TaskTracker) {}
