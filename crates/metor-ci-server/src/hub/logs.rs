//! Log tail wakeups (plan 03 §8). Wakeups only trigger re-reads; the table is authoritative.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use tokio::sync::watch;

type Key = (i64, String);

/// Per-(job, task) wake channels, fed by `metor_logs` notifications.
#[derive(Default)]
pub struct LogHub {
    map: Mutex<HashMap<Key, watch::Sender<u64>>>,
}

impl LogHub {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Key, watch::Sender<u64>>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes on every append to `(job, task)` after this call. Channels nobody listens to any
    /// more are dropped here, since this is the only place the map grows.
    pub fn subscribe(&self, job: i64, task: &str) -> watch::Receiver<u64> {
        let mut map = self.map();
        map.retain(|_, s| s.receiver_count() > 0);
        map.entry((job, task.to_string()))
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }

    /// Handles a `metor_logs` payload, `<job>:<task>:<seq>`.
    pub fn wake(&self, payload: &str) {
        let Some((job, rest)) = payload.split_once(':') else {
            return;
        };
        let (Ok(job), Some((task, _))) = (job.parse::<i64>(), rest.rsplit_once(':')) else {
            return;
        };
        if let Some(s) = self.map().get(&(job, task.to_string())) {
            s.send_modify(|n| *n += 1);
        }
    }

    /// Wakes every tail (after a lost listener connection).
    pub fn wake_all(&self) {
        for s in self.map().values() {
            s.send_modify(|n| *n += 1);
        }
    }
}
