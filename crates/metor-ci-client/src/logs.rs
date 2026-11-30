//! [`LogsApi`]: appending, reading and tailing one task's logs.

use futures_util::Stream;
use metor_ci_types::api::{
    AppendLogs, AppendLogsResponse, LogChunk, LogChunkIn, LogFrame, LogPage, LogQuery, routes,
};
use metor_ci_types::{JobId, TaskKey};
use reqwest::Method;

use crate::ws::{self, Handler, Step};
use crate::{Client, Error, Result};

/// Logs of one task: `/jobs/{id}/tasks/{key}/logs`.
#[derive(Clone, Debug)]
pub struct LogsApi {
    client: Client,
    job: JobId,
    task: TaskKey,
}

/// Query string of the tail endpoint.
#[derive(serde::Serialize)]
struct TailParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<i32>,
}

impl LogsApi {
    pub(crate) fn new(client: Client, job: JobId, task: TaskKey) -> Self {
        Self { client, job, task }
    }

    /// Appends chunks (owning runner only). Re-sending an identical seq is a no-op.
    pub async fn append(&self, chunks: &[LogChunkIn]) -> Result<AppendLogsResponse> {
        let body = AppendLogs {
            chunks: chunks.to_vec(),
        };
        let req = self
            .client
            .request(Method::POST, &routes::logs_path(self.job, &self.task))
            .json(&body);
        self.client.send(req).await
    }

    /// One page of chunks with `seq > q.after`, ascending.
    pub async fn read(&self, q: &LogQuery) -> Result<LogPage> {
        let req = self
            .client
            .request(Method::GET, &routes::logs_path(self.job, &self.task))
            .query(q);
        self.client.send(req).await
    }

    /// Streams chunks with `seq > after`, then new ones as they arrive. Ends at `Eof` (the task
    /// finished); on disconnect it reconnects from the last seq it yielded.
    pub fn tail(&self, after: Option<i32>) -> impl Stream<Item = Result<LogChunk>> + 'static {
        struct TailHandler {
            client: Client,
            path: String,
            last: Option<i32>,
        }

        impl Handler for TailHandler {
            type Item = LogChunk;

            fn url(&mut self) -> Result<url::Url> {
                self.client
                    .url_with_query(&self.path, &[&TailParams { after: self.last }])
            }

            fn on_text(&mut self, text: &str) -> Step<LogChunk> {
                match serde_json::from_str::<LogFrame>(text) {
                    Ok(LogFrame::Chunk(c)) => {
                        if self.last.is_some_and(|l| c.seq <= l) {
                            return Step::Reset;
                        }
                        self.last = Some(c.seq);
                        Step::YieldReset(c)
                    }
                    Ok(LogFrame::Heartbeat) => Step::Reset,
                    Ok(LogFrame::Eof { .. }) => Step::Stop,
                    Ok(LogFrame::Error { error }) => {
                        let e = Error::Api {
                            status: error.http_status(),
                            error,
                        };
                        if ws::is_terminal(&e) {
                            Step::Fail(e)
                        } else {
                            Step::Reconnect(e.to_string())
                        }
                    }
                    Err(e) => Step::Fail(e.into()),
                }
            }
        }

        ws::drive(
            self.client.clone(),
            "log tail",
            TailHandler {
                client: self.client.clone(),
                path: routes::logs_watch_path(self.job, &self.task),
                last: after,
            },
        )
    }
}
