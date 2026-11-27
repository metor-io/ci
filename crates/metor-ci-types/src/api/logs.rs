//! Task logs: `/jobs/{id}/tasks/{key}/logs` and its `/watch` tail (D6, D41).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::log::LogStream;

pub const MAX_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_CHUNKS_PER_APPEND: usize = 256;
/// The body cap for an append; smaller than [`super::MAX_BODY_BYTES`].
pub const MAX_APPEND_BYTES: usize = 1024 * 1024;
pub const DEFAULT_LOG_LIMIT: u32 = 1000;
pub const MAX_LOG_LIMIT: u32 = 5000;

/// One chunk as appended by the runner. `seq` strictly increases per (job, task) (D41).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LogChunkIn {
    pub seq: i32,
    pub stream: LogStream,
    /// UTF-8, no NUL, at most [`MAX_CHUNK_BYTES`].
    pub data: String,
}

/// `POST /jobs/{id}/tasks/{key}/logs`: at most [`MAX_CHUNKS_PER_APPEND`] chunks.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AppendLogs {
    pub chunks: Vec<LogChunkIn>,
}

/// The response to [`AppendLogs`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppendLogsResponse {
    /// The highest stored seq.
    pub accepted_through: i32,
}

/// One stored chunk.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LogChunk {
    pub seq: i32,
    pub stream: LogStream,
    pub data: String,
    pub created_at: DateTime<Utc>,
}

/// `GET /jobs/{id}/tasks/{key}/logs` query parameters.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LogQuery {
    /// Return chunks with `seq > after`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl LogQuery {
    /// The effective page size: `limit` clamped to `1..=MAX_LOG_LIMIT`, or [`DEFAULT_LOG_LIMIT`].
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(DEFAULT_LOG_LIMIT)
            .clamp(1, MAX_LOG_LIMIT)
    }
}

/// One page of a task's logs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LogPage {
    pub chunks: Vec<LogChunk>,
    /// Pass as `after` for the next page; `None` when there are no more stored chunks.
    pub next_after: Option<i32>,
    /// The task is terminal and this is the last page.
    pub complete: bool,
}

/// Server-to-client frames of a log tail.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogFrame {
    Chunk(LogChunk),
    /// Sent every [`super::watch::HEARTBEAT_SECS`] while idle.
    Heartbeat,
    /// The task is terminal and everything was sent; the server closes normally.
    Eof {
        last_seq: Option<i32>,
    },
    /// Fatal; the server closes the socket.
    Error {
        error: ApiError,
    },
}
