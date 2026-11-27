//! Background tasks started by `serve_on`: the watch-hub listener, reaper and pruner.

pub mod prune;
pub mod reaper;

use tokio_util::task::TaskTracker;

use crate::state::AppState;

/// Spawns every background task on `tracker`; each stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    crate::hub::spawn(state, tracker);
    reaper::spawn(state, tracker);
    prune::spawn(state, tracker);
}
