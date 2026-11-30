//! Subscribe and resume: backfill, `caught_up`, live events, heartbeats.
//!
//! Why a watcher sees no gaps and no duplicates:
//!
//! - Every event with `seq <= head` is final and visible, so a backfill over `(since, head]` is
//!   complete.
//! - The delivery loop stores the head before broadcasting the events it covers,
//!   and a watcher subscribes to the broadcast before reading the head. So any event above the
//!   head it read arrives on its receiver.
//! - `last` only increases, and live events with `seq <= last` are dropped.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use metor_ci_types::api::watch::CLOSE_RESYNC;
use metor_ci_types::api::{ApiError, WatchFrame};
use metor_ci_types::codes::Code;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, sleep_until, timeout};

use super::{EventRecord, Inner, Out, WatchFilter, control_frame, resync_error};
use crate::db::{EventRow, sql};
use crate::error::ServerError;
use crate::model::list;

const PAGE: i64 = 500;
const READY_WAIT: Duration = Duration::from_secs(10);

/// A running watch: frames to forward to the client, ending with [`Out::Close`].
pub struct Subscription {
    rx: mpsc::Receiver<Out>,
}

impl Subscription {
    /// The next frame; `None` once the producer stopped.
    pub async fn recv(&mut self) -> Option<Out> {
        self.rx.recv().await
    }

    pub(crate) fn into_inner(self) -> mpsc::Receiver<Out> {
        self.rx
    }
}

pub(super) async fn start(
    inner: Arc<Inner>,
    heartbeat: Duration,
    filter: WatchFilter,
    since: Option<i64>,
) -> Result<Subscription, ServerError> {
    let mut ready = inner.ready.subscribe();
    if !matches!(timeout(READY_WAIT, ready.wait_for(|r| *r)).await, Ok(Ok(_))) {
        return Err(ServerError::api(Code::Unavailable, "watch hub is starting"));
    }
    // Subscribe first, then read the head: see the module docs.
    let rx = inner.tx.subscribe();
    let head = inner.head();
    if let Some(since) = since {
        let wm = inner.watermark().await?;
        if since < wm {
            return Err(resync_error(wm).into());
        }
    }
    // A `since` above the head (an `as_of` from another replica, say) needs no backfill: live
    // events cover the rest, and those up to `since` are dropped as already seen.
    let backfill_to = match since {
        Some(since) if since < head => Some(head),
        _ => None,
    };
    let known = if filter.has_fixed() {
        Some(
            list::ids(&inner.pool, filter.ids_query())
                .await?
                .into_iter()
                .collect(),
        )
    } else {
        None
    };
    let (tx, out) = mpsc::channel(64);
    let w = Watcher {
        last: since.unwrap_or(head),
        inner,
        filter,
        known,
        tx,
    };
    tokio::spawn(w.run(rx, backfill_to, heartbeat));
    Ok(Subscription { rx: out })
}

/// Why a watcher ended.
enum Stop {
    /// The client went away.
    Gone,
    /// The events to replay were pruned; carries `pruned_through`.
    Resync(i64),
    Failed(ServerError),
}

impl From<ServerError> for Stop {
    fn from(e: ServerError) -> Self {
        Self::Failed(e)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.into())
    }
}

struct Watcher {
    inner: Arc<Inner>,
    filter: WatchFilter,
    tx: mpsc::Sender<Out>,
    /// Every event `<= last` was sent or filtered out.
    last: i64,
    /// For filters with fixed criteria: the objects known to pass them. Seeded with the objects
    /// that match at subscribe time and grown by every delivered create or update, so it is
    /// bounded by the subscription's matches. A delete is delivered only for these.
    known: Option<HashSet<i64>>,
}

impl Watcher {
    async fn run(
        mut self,
        rx: broadcast::Receiver<Arc<EventRecord>>,
        backfill_to: Option<i64>,
        heartbeat: Duration,
    ) {
        let end = match self.serve(rx, backfill_to, heartbeat).await {
            Ok(()) => Out::Close(1001, "watch hub stopped"),
            Err(Stop::Gone) => return,
            Err(Stop::Resync(pruned)) => {
                let oldest_seq = pruned + 1;
                let _ = self
                    .tx
                    .send(control_frame(WatchFrame::ResyncRequired { oldest_seq }))
                    .await;
                Out::Close(CLOSE_RESYNC, "resync required")
            }
            Err(Stop::Failed(e)) => {
                tracing::warn!(error = %e, "watch failed");
                let error = ApiError::new(Code::Unavailable, "watch failed; reconnect");
                let _ = self
                    .tx
                    .send(control_frame(WatchFrame::Error { error }))
                    .await;
                Out::Close(1011, "internal error")
            }
        };
        let _ = self.tx.send(end).await;
    }

    async fn send(&self, out: Out) -> Result<(), Stop> {
        self.tx.send(out).await.map_err(|_| Stop::Gone)
    }

    async fn serve(
        &mut self,
        mut rx: broadcast::Receiver<Arc<EventRecord>>,
        backfill_to: Option<i64>,
        heartbeat: Duration,
    ) -> Result<(), Stop> {
        if let Some(to) = backfill_to {
            self.backfill(to).await?;
        }
        self.send(control_frame(WatchFrame::CaughtUp { seq: self.last }))
            .await?;
        let tx = self.tx.clone();
        let mut next_hb = Instant::now() + heartbeat;
        loop {
            tokio::select! {
                _ = tx.closed() => return Err(Stop::Gone),
                r = rx.recv() => match r {
                    Ok(e) => {
                        if self.on_event(&e).await? {
                            next_hb = Instant::now() + heartbeat;
                        }
                    }
                    Err(RecvError::Lagged(n)) => self.lagged(n).await?,
                    Err(RecvError::Closed) => return Ok(()),
                },
                _ = sleep_until(next_hb) => {
                    // Every event `<= sent` was broadcast before `sent` was stored, so once `rx`
                    // is drained they have all been handled. The head alone isn't enough: (H)
                    // stores it before broadcasting.
                    let sent = self.inner.sent.load(Ordering::Acquire);
                    loop {
                        match rx.try_recv() {
                            Ok(e) => {
                                self.on_event(&e).await?;
                            }
                            Err(TryRecvError::Lagged(n)) => self.lagged(n).await?,
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Closed) => return Ok(()),
                        }
                    }
                    self.last = self.last.max(sent);
                    self.send(control_frame(WatchFrame::Heartbeat { seq: self.last })).await?;
                    next_hb = Instant::now() + heartbeat;
                }
            }
        }
    }

    /// Handles one live event; true if a frame was sent.
    async fn on_event(&mut self, e: &EventRecord) -> Result<bool, Stop> {
        if e.row.seq <= self.last {
            return Ok(false);
        }
        self.last = e.row.seq;
        if !self.admits(&e.row).await? {
            return Ok(false);
        }
        match e.frame(&self.inner.derive_ctx()) {
            Some(t) => self.send(Out::Text(t)).await.map(|_| true),
            None => Ok(false),
        }
    }

    /// Whether to deliver `row`.
    ///
    /// With fixed criteria, a delete is delivered only for an object known to pass them. An
    /// object the watcher hasn't seen, such as one deleted between `since` and subscribing, is
    /// judged by its last stored payload. If that was pruned too, the delete is delivered: a
    /// delete of an unknown id is harmless to a client, while a missed one leaves a ghost.
    async fn admits(&mut self, row: &EventRow) -> Result<bool, Stop> {
        if !self.filter.matches(row) {
            return Ok(false);
        }
        let Some(known) = &mut self.known else {
            return Ok(true);
        };
        if row.op != "delete" {
            known.insert(row.object_id);
            return Ok(true);
        }
        if known.remove(&row.object_id) {
            return Ok(true);
        }
        let last: Option<Option<serde_json::Value>> = sqlx::query_scalar(sql::EVENT_LAST_PAYLOAD)
            .bind(&row.object_type)
            .bind(row.object_id)
            .bind(row.seq)
            .fetch_optional(&self.inner.pool)
            .await?;
        Ok(last.flatten().is_none_or(|p| self.filter.matches_fixed(&p)))
    }

    async fn lagged(&mut self, skipped: u64) -> Result<(), Stop> {
        tracing::debug!(skipped, "watcher lagged; backfilling");
        let head = self.inner.head();
        self.backfill(head).await
    }

    /// Replays matching events in `(last, to]` from the table; every seq `<= to` is final. The
    /// watermark is checked before and after, since the pruner may run meanwhile.
    async fn backfill(&mut self, to: i64) -> Result<(), Stop> {
        let from = self.last;
        let wm = self.inner.watermark().await?;
        if from < wm {
            return Err(Stop::Resync(wm));
        }
        while self.last < to {
            let rows: Vec<EventRow> = match self.filter.id {
                Some(id) => {
                    sqlx::query_as(sql::EVENTS_BACKFILL_ONE)
                        .bind(self.last)
                        .bind(to)
                        .bind(self.filter.ty().as_str())
                        .bind(id)
                        .bind(PAGE)
                        .fetch_all(&self.inner.pool)
                        .await?
                }
                None => {
                    sqlx::query_as(sql::EVENTS_BACKFILL)
                        .bind(self.last)
                        .bind(to)
                        .bind(self.filter.ty().as_str())
                        .bind(PAGE)
                        .fetch_all(&self.inner.pool)
                        .await?
                }
            };
            let full = rows.len() as i64 == PAGE;
            for row in rows {
                self.last = row.seq;
                if self.admits(&row).await?
                    && let Some(t) = EventRecord::new(row).frame(&self.inner.derive_ctx())
                {
                    self.send(Out::Text(t)).await?;
                }
            }
            if !full {
                break;
            }
        }
        let wm = self.inner.watermark().await?;
        if from < wm {
            return Err(Stop::Resync(wm));
        }
        self.last = self.last.max(to);
        Ok(())
    }
}
