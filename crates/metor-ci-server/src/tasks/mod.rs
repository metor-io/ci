//! Periodic background tasks: the reaper and the event pruner.

pub mod prune;
pub mod reaper;

use tokio_util::task::TaskTracker;

use crate::AppState;

/// Spawns the reaper and pruner on `tracker`; each stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    reaper::spawn(state, tracker);
    prune::spawn(state, tracker);
}
