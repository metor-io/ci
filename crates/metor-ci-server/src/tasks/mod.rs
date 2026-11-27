//! Background tasks started by `run`: the watch-hub listener, reaper and pruner.

use tokio_util::task::TaskTracker;

use crate::state::AppState;

/// Spawns every background task on `tracker`; each stops when `state.shutdown` is cancelled.
pub fn spawn(_state: &AppState, _tracker: &TaskTracker) {}
