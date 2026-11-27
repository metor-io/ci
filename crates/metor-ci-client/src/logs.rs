//! [`LogsApi`]: appending, reading and tailing one task's logs.

use futures_util::Stream;
use metor_ci_types::api::{
    AppendLogs, AppendLogsResponse, LogChunk, LogChunkIn, LogFrame, LogPage, LogQuery, routes,
};
use metor_ci_types::{JobId, TaskKey};
use reqwest::Method;

use crate::ws::{self, Read};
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

    /// Appends chunks (owning runner only). Re-sending an identical seq is a no-op (D41).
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
        let client = self.client.clone();
        let path = routes::logs_watch_path(self.job, &self.task);
        async_stream::stream! {
            let mut last = after;
            let mut backoff = ws::backoff();
            loop {
                let url = client.url_with_query(&path, &[&TailParams { after: last }]);
                let mut socket = match ws::connect(&client, url).await {
                    Ok(s) => s,
                    Err(e) if ws::is_terminal(&e) => {
                        yield Err(e);
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, ?last, "log tail connect failed; retrying");
                        backoff.sleep().await;
                        continue;
                    }
                };
                let mut heard = false;
                let reason = loop {
                    let text = match ws::read(&mut socket).await {
                        Read::Text(t) => {
                            heard = true;
                            t
                        }
                        Read::Lost(reason) => break reason,
                    };
                    match serde_json::from_str::<LogFrame>(&text) {
                        Ok(LogFrame::Chunk(c)) => {
                            backoff.reset();
                            if last.is_some_and(|l| c.seq <= l) {
                                continue;
                            }
                            last = Some(c.seq);
                            yield Ok(c);
                        }
                        Ok(LogFrame::Heartbeat) => backoff.reset(),
                        Ok(LogFrame::Eof { .. }) => return,
                        Ok(LogFrame::Error { error }) => {
                            let e = Error::Api { status: error.http_status(), error };
                            if ws::is_terminal(&e) {
                                yield Err(e);
                                return;
                            }
                            break e.to_string();
                        }
                        Err(e) => {
                            yield Err(e.into());
                            return;
                        }
                    }
                };
                if !heard && let Some(e) = ws::rejected(&client).await {
                    yield Err(e);
                    return;
                }
                tracing::warn!(%reason, ?last, "log tail disconnected; reconnecting");
                backoff.sleep().await;
            }
        }
    }
}
