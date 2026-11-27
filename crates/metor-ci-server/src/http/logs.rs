//! Task logs (plan 03 §8, D41): append, read, tail.

use std::collections::HashMap;

use axum::Json;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, State};
use axum::response::Response;
use chrono::{DateTime, Utc};
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::logs::{MAX_APPEND_BYTES, MAX_CHUNKS_PER_APPEND};
use metor_ci_types::api::{
    ApiError, AppendLogs, AppendLogsResponse, LogChunk, LogFrame, LogPage, LogQuery,
};
use metor_ci_types::codes::Code;
use metor_ci_types::{Actor, Job, JobId, LogStream, TaskState};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use super::watch::{MAX_CLIENT_MESSAGE, pump};
use super::{ApiJson, ApiQuery, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::convert::ConvertError;
use crate::db::{ObjectQueries, sql};
use crate::error::{Result, ServerError};
use crate::hub::{Out, Subscription, WatchFilter};

const TAIL_PAGE: i64 = 1000;

#[derive(Deserialize)]
pub struct TailParams {
    #[serde(default)]
    after: Option<i32>,
}

/// The task's state, or 404 if the job or task doesn't exist.
async fn task_state(s: &AppState, job: i64, key: &str) -> Result<TaskState> {
    let job = s.db.get::<Job>(JobId(job)).await?;
    job.spec
        .task(key)
        .map(|t| t.state.clone())
        .ok_or_else(|| ServerError::not_found(format!("task {key:?} of job {}", job.id)))
}

fn too_large(msg: String, details: serde_json::Value) -> ServerError {
    ApiError::new(Code::PayloadTooLarge, msg)
        .with_details(details)
        .into()
}

/// Shape checks on an append: chunk count and sizes, no NUL, strictly increasing seqs.
fn check_append(s: &AppState, req: &AppendLogs) -> Result<()> {
    if req.chunks.is_empty() {
        return Err(ServerError::api(Code::BadRequest, "no chunks"));
    }
    if req.chunks.len() > MAX_CHUNKS_PER_APPEND {
        return Err(too_large(
            format!("at most {MAX_CHUNKS_PER_APPEND} chunks per append"),
            json!({ "limit_chunks": MAX_CHUNKS_PER_APPEND }),
        ));
    }
    let limit = s.cfg.max_log_chunk_bytes;
    let mut total = 0;
    let mut prev: Option<i32> = None;
    for c in &req.chunks {
        if c.data.len() > limit {
            return Err(too_large(
                format!("log chunk {} exceeds {limit} bytes", c.seq),
                json!({ "limit_bytes": limit }),
            ));
        }
        total += c.data.len();
        if c.seq < 0 || c.data.contains('\0') {
            let msg = format!(
                "chunk {}: seq must be >= 0 and data must not contain NUL",
                c.seq
            );
            return Err(ApiError::new(Code::BadRequest, msg.clone())
                .with_details(json!({ "reason": msg }))
                .into());
        }
        if let Some(p) = prev
            && c.seq <= p
        {
            return Err(ApiError::new(
                Code::LogSeqNotIncreasing,
                format!("seq {} does not follow {p}", c.seq),
            )
            .with_details(json!({ "seq": c.seq }))
            .into());
        }
        prev = Some(c.seq);
    }
    if total > MAX_APPEND_BYTES {
        return Err(too_large(
            format!("an append carries at most {MAX_APPEND_BYTES} bytes of log data"),
            json!({ "limit_bytes": MAX_APPEND_BYTES }),
        ));
    }
    Ok(())
}

/// `POST /jobs/{id}/tasks/{key}/logs`: owning runner only, strictly increasing seqs, idempotent
/// retries, nothing after the task ends.
pub async fn append(
    State(s): State<AppState>,
    authed: Authed,
    Path((id, key)): Path<(String, String)>,
    ApiJson(req): ApiJson<AppendLogs>,
) -> Result<Json<AppendLogsResponse>> {
    let id = job_id(&id)?.0;
    authed.authorize(Operation::LogsAppend, ResourceKind::Job, Target::object(id))?;
    check_append(&s, &req)?;
    let Actor::Runner(runner) = authed.actor()? else {
        return Err(ServerError::api(
            Code::Forbidden,
            "only the owning runner may append logs",
        ));
    };
    let mut tx = s.pool.begin().await?;
    sqlx::query(sql::LOG_LOCK)
        .bind(id)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    let payload: Option<serde_json::Value> = sqlx::query_scalar(sql::LOG_JOB_PAYLOAD)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let payload = payload.ok_or_else(|| ServerError::not_found(format!("job {id}")))?;
    let job: Job = serde_json::from_value(payload).map_err(ConvertError::Payload)?;
    if job.state.owner() != Some(runner) {
        return Err(ServerError::api(
            Code::Forbidden,
            format!("job {id} is not owned by this runner"),
        ));
    }
    let task = job
        .task(&key)
        .ok_or_else(|| ServerError::not_found(format!("task {key:?} of job {id}")))?;
    if task.state.is_terminal() {
        return Err(
            ApiError::new(Code::TaskTerminal, format!("task {key:?} has finished"))
                .with_details(json!({ "state": task.state.kind().as_str() }))
                .into(),
        );
    }
    let max: Option<i32> = sqlx::query_scalar(sql::LOG_MAX_SEQ)
        .bind(id)
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?;
    let max = max.unwrap_or(-1);
    // Seqs at or below `max` are a retry: accepted if identical to what is stored, else 409.
    let (old, new): (Vec<_>, Vec<_>) = req.chunks.iter().partition(|c| c.seq <= max);
    if !old.is_empty() {
        let seqs: Vec<i32> = old.iter().map(|c| c.seq).collect();
        let stored: HashMap<i32, (String, String)> =
            sqlx::query_as::<_, (i32, String, String)>(sql::LOG_EXISTING)
                .bind(id)
                .bind(&key)
                .bind(&seqs)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|(seq, stream, data)| (seq, (stream, data)))
                .collect();
        for c in &old {
            let same = stored
                .get(&c.seq)
                .is_some_and(|(st, d)| st == c.stream.as_str() && *d == c.data);
            if !same {
                return Err(ApiError::new(
                    Code::LogSeqConflict,
                    format!("seq {} was already written with different content", c.seq),
                )
                .with_details(json!({ "seq": c.seq }))
                .into());
            }
        }
    }
    let mut accepted = max;
    if let Some(last) = new.last().map(|c| c.seq) {
        let seqs: Vec<i32> = new.iter().map(|c| c.seq).collect();
        let streams: Vec<&str> = new.iter().map(|c| c.stream.as_str()).collect();
        let data: Vec<&str> = new.iter().map(|c| c.data.as_str()).collect();
        sqlx::query(sql::LOG_INSERT)
            .bind(id)
            .bind(&key)
            .bind(&seqs)
            .bind(&streams)
            .bind(&data)
            .execute(&mut *tx)
            .await?;
        sqlx::query(sql::NOTIFY_LOGS)
            .bind(format!("{id}:{key}:{last}"))
            .execute(&mut *tx)
            .await?;
        accepted = last;
    }
    tx.commit().await?;
    Ok(Json(AppendLogsResponse {
        accepted_through: accepted,
    }))
}

async fn read_chunks(
    pool: &PgPool,
    job: i64,
    key: &str,
    after: Option<i32>,
    limit: i64,
) -> Result<Vec<LogChunk>> {
    let rows: Vec<(i32, String, String, DateTime<Utc>)> = sqlx::query_as(sql::LOG_READ)
        .bind(job)
        .bind(key)
        .bind(after.unwrap_or(-1))
        .bind(limit)
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|(seq, stream, data, created_at)| {
            let stream = stream
                .parse::<LogStream>()
                .map_err(|e| ServerError::api(Code::Internal, e.to_string()))?;
            Ok(LogChunk {
                seq,
                stream,
                data,
                created_at,
            })
        })
        .collect()
}

/// `GET /jobs/{id}/tasks/{key}/logs`: one page of chunks with `seq > after`.
pub async fn read(
    State(s): State<AppState>,
    authed: Authed,
    Path((id, key)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Json<LogPage>> {
    let id = job_id(&id)?.0;
    authed.authorize(Operation::LogsRead, ResourceKind::Job, Target::object(id))?;
    // State first: a task seen terminal here can gain no chunks after the read below.
    let terminal = task_state(&s, id, &key).await?.is_terminal();
    let limit = q.limit();
    let chunks = read_chunks(&s.pool, id, &key, q.after, i64::from(limit)).await?;
    let complete = terminal && chunks.len() < limit as usize;
    let next_after = chunks.last().map(|c| c.seq).filter(|_| !complete);
    Ok(Json(LogPage {
        chunks,
        next_after,
        complete,
    }))
}

/// `GET /jobs/{id}/tasks/{key}/logs/watch`: backlog, live chunks, then `eof` once terminal.
pub async fn tail(
    State(s): State<AppState>,
    authed: Authed,
    Path((id, key)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<TailParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let id = job_id(&id)?.0;
    authed.authorize(Operation::LogsRead, ResourceKind::Job, Target::object(id))?;
    task_state(&s, id, &key).await?;
    // Subscribe before the first read so no append is missed.
    let wake = s.hub.logs().subscribe(id, &key);
    let job_events = s
        .hub
        .subscribe(WatchFilter::all::<Job>(Some(id)), None)
        .await?;
    let (tx, rx) = mpsc::channel(64);
    let t = Tail {
        s: s.clone(),
        job: id,
        key,
        after: q.after,
        tx,
    };
    tokio::spawn(t.run(wake, job_events));
    let shutdown = s.shutdown.clone();
    Ok(ws
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |sock| pump(sock, rx, shutdown)))
}

/// The producer side of one log tail.
struct Tail {
    s: AppState,
    job: i64,
    key: String,
    /// The last seq sent.
    after: Option<i32>,
    tx: mpsc::Sender<Out>,
}

fn frame(f: &LogFrame) -> Out {
    Out::Text(serde_json::to_string(f).unwrap_or_default().into())
}

impl Tail {
    async fn run(mut self, wake: watch::Receiver<u64>, job_events: Subscription) {
        match self.serve(wake, job_events).await {
            Ok(Some(())) => {
                let _ = self.tx.send(Out::Close(1000, "eof")).await;
            }
            Ok(None) => {}
            Err(e) => {
                let error = match &e {
                    ServerError::Api(a) => a.clone(),
                    _ => ApiError::new(Code::Unavailable, "log tail failed; reconnect"),
                };
                let close = if error.http_status() == 404 {
                    1000
                } else {
                    1011
                };
                let _ = self.tx.send(frame(&LogFrame::Error { error })).await;
                let _ = self.tx.send(Out::Close(close, "error")).await;
            }
        }
    }

    /// Re-reads the table on every wakeup: a log notification, a job event (the task may have
    /// ended) or the heartbeat timer. `Ok(Some(()))` at eof, `Ok(None)` when the client went away.
    async fn serve(
        &mut self,
        mut wake: watch::Receiver<u64>,
        mut job_events: Subscription,
    ) -> Result<Option<()>> {
        let heartbeat = self.s.hub.heartbeat();
        let mut next_hb = Instant::now() + heartbeat;
        let mut events_open = true;
        loop {
            wake.borrow_and_update();
            let terminal = task_state(&self.s, self.job, &self.key)
                .await?
                .is_terminal();
            loop {
                let page =
                    read_chunks(&self.s.pool, self.job, &self.key, self.after, TAIL_PAGE).await?;
                let full = page.len() as i64 == TAIL_PAGE;
                for c in page {
                    self.after = Some(c.seq);
                    if self.tx.send(frame(&LogFrame::Chunk(c))).await.is_err() {
                        return Ok(None);
                    }
                    next_hb = Instant::now() + heartbeat;
                }
                if !full {
                    break;
                }
            }
            if terminal {
                let last_seq: Option<i32> = sqlx::query_scalar(sql::LOG_MAX_SEQ)
                    .bind(self.job)
                    .bind(&self.key)
                    .fetch_one(&self.s.pool)
                    .await?;
                if self
                    .tx
                    .send(frame(&LogFrame::Eof { last_seq }))
                    .await
                    .is_err()
                {
                    return Ok(None);
                }
                return Ok(Some(()));
            }
            tokio::select! {
                _ = self.tx.closed() => return Ok(None),
                r = wake.changed() => if r.is_err() { return Ok(None) },
                f = job_events.recv(), if events_open => events_open = f.is_some(),
                _ = sleep_until(next_hb) => {
                    if self.tx.send(frame(&LogFrame::Heartbeat)).await.is_err() {
                        return Ok(None);
                    }
                    next_hb = Instant::now() + heartbeat;
                }
            }
        }
    }
}
