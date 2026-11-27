//! Test doubles shared by in-crate tests and, behind the `testing` feature, other crates.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use metor_ci_client::Error as ClientError;
use metor_ci_types::api::{ApiError, AppendLogsResponse, LogChunkIn};
use metor_ci_types::{Code, JobId, LogStream, TaskKey};
use tokio::sync::watch;

use crate::logs::LogSink;

/// An in-memory [`LogSink`] with server semantics (strict seqs, idempotent identical re-sends,
/// `log_seq_conflict` on different content), injectable failures and a hold gate.
#[derive(Clone)]
pub struct FakeLogSink {
    state: Arc<Mutex<State>>,
    held: Arc<watch::Sender<bool>>,
}

#[derive(Default)]
struct State {
    stored: BTreeMap<(JobId, TaskKey), Vec<LogChunkIn>>,
    attempts: Vec<Vec<LogChunkIn>>,
    failures: VecDeque<ClientError>,
}

impl Default for FakeLogSink {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeLogSink {
    pub fn new() -> Self {
        Self {
            state: Arc::default(),
            held: Arc::new(watch::Sender::new(false)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next append fails with `err` (queued in order).
    pub fn fail_next(&self, err: ClientError) {
        self.lock().failures.push_back(err);
    }

    /// The next `n` appends fail with a transient 503.
    pub fn fail_transient(&self, n: usize) {
        for _ in 0..n {
            self.fail_next(ClientError::Api {
                status: 503,
                error: ApiError::new(Code::Unavailable, "unavailable"),
            });
        }
    }

    /// An API error with `code`, carrying `details.seq` if given.
    pub fn api_error(code: Code, seq: Option<i32>) -> ClientError {
        let mut error = ApiError::new(code, code.as_str());
        if let Some(seq) = seq {
            error = error.with_details(serde_json::json!({ "seq": seq }));
        }
        ClientError::Api {
            status: code.http_status(),
            error,
        }
    }

    /// Appends block until [`Self::release`].
    pub fn hold(&self) {
        self.held.send_replace(true);
    }

    pub fn release(&self) {
        self.held.send_replace(false);
    }

    /// Every append attempt, in order, including failed ones.
    pub fn attempts(&self) -> Vec<Vec<LogChunkIn>> {
        self.lock().attempts.clone()
    }

    /// Every stored chunk over all tasks, in seq order per task.
    pub fn accepted(&self) -> Vec<LogChunkIn> {
        self.lock().stored.values().flatten().cloned().collect()
    }

    /// Stored chunks of one task.
    pub fn chunks(&self, job: JobId, task: &TaskKey) -> Vec<LogChunkIn> {
        self.lock()
            .stored
            .get(&(job, task.clone()))
            .cloned()
            .unwrap_or_default()
    }

    /// The concatenated data of `stream` over all stored chunks.
    pub fn text(&self, stream: LogStream) -> String {
        self.accepted()
            .into_iter()
            .filter(|c| c.stream == stream)
            .map(|c| c.data)
            .collect()
    }
}

impl LogSink for FakeLogSink {
    async fn append(
        &self,
        job: JobId,
        task: &TaskKey,
        chunks: &[LogChunkIn],
    ) -> Result<AppendLogsResponse, ClientError> {
        let mut held = self.held.subscribe();
        let _ = held.wait_for(|h| !*h).await;
        let mut st = self.lock();
        st.attempts.push(chunks.to_vec());
        if let Some(e) = st.failures.pop_front() {
            return Err(e);
        }
        let stored = st.stored.entry((job, task.clone())).or_default();
        let mut max = stored.last().map_or(-1, |c| c.seq);
        for c in chunks {
            if c.seq <= max {
                if stored.iter().find(|s| s.seq == c.seq) != Some(c) {
                    return Err(Self::api_error(Code::LogSeqConflict, Some(c.seq)));
                }
                continue;
            }
            stored.push(c.clone());
            max = c.seq;
        }
        Ok(AppendLogsResponse {
            accepted_through: max,
        })
    }
}
