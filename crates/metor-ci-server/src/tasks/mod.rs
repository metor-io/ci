//! Periodic background tasks: the reaper, the event pruner and the artifact sweeper.

pub mod artifacts;
pub mod prune;
pub mod reaper;

use tokio_util::task::TaskTracker;

use crate::AppState;

/// Spawns the reaper, the pruner and, with a store, the artifact sweeper on `tracker`; each stops when `state.shutdown` is cancelled.
pub fn spawn(state: &AppState, tracker: &TaskTracker) {
    reaper::spawn(state, tracker);
    prune::spawn(state, tracker);
    artifacts::spawn(state, tracker);
}
