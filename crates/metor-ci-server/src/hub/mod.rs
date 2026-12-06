//! The watch hub: delivers committed events to watchers in seq order, gap-free.
//!
//! `horizon` decides which seqs are final, `listener` broadcasts them, and `subscribe` backfills
//! from the table and then follows the broadcast. [`LogHub`] carries the lighter wakeups for log
//! tails.

mod filter;
mod horizon;
mod listener;
mod logs;
mod subscribe;

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::ws::Utf8Bytes;
use chrono::{TimeDelta, Utc};
use metor_ci_types::api::watch::HEARTBEAT_SECS;
use metor_ci_types::api::{ApiError, WatchFrame};
use metor_ci_types::codes::Code;
use metor_ci_types::{
    DeriveCtx, Event, IdentityProvider, Job, ObjectType, Queue, RoleBinding, Runner, Spec, Webhook,
};
use sqlx::PgPool;
use tokio::sync::{Notify, broadcast, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use filter::WatchFilter;
pub use logs::LogHub;
pub use subscribe::Subscription;

use crate::config::ServerConfig;
use crate::db::convert::ConvertError;
use crate::db::{EventRow, sql};
use crate::error::ServerError;

/// What a watch or tail producer hands to the WebSocket pump.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A serialized frame.
    Text(Utf8Bytes),
    /// Close the socket with this code and reason; nothing follows.
    Close(u16, &'static str),
}

/// One committed event, shared by every watcher. The frame is serialized once, at first send.
#[derive(Debug)]
pub struct EventRecord {
    pub row: EventRow,
    frame: OnceLock<Option<Utf8Bytes>>,
}

impl EventRecord {
    pub fn new(row: EventRow) -> Self {
        Self {
            row,
            frame: OnceLock::new(),
        }
    }

    /// Returns the `event` frame with `derived` stamped, or `None` if the row cannot be converted.
    ///
    /// `derived` is computed once at first send so every watcher sees the same values.
    pub fn frame(&self, ctx: &DeriveCtx) -> Option<Utf8Bytes> {
        self.frame
            .get_or_init(|| match event_frame(&self.row, ctx) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::error!(seq = self.row.seq, error = %e, "cannot convert event; skipping");
                    None
                }
            })
            .clone()
    }
}

fn event_frame(row: &EventRow, ctx: &DeriveCtx) -> Result<Utf8Bytes, ConvertError> {
    fn typed<T: Spec>(row: &EventRow, ctx: &DeriveCtx) -> Result<String, ConvertError> {
        let event = match Event::<T>::try_from(row.clone())? {
            Event::Create { seq, object } => Event::Create {
                seq,
                object: object.with_derived(ctx),
            },
            Event::Update { seq, object } => Event::Update {
                seq,
                object: object.with_derived(ctx),
            },
            d @ Event::Delete { .. } => d,
        };
        Ok(serde_json::to_string(&WatchFrame::Event { event })?)
    }
    let text = match row.parsed_type()? {
        ObjectType::Job => typed::<Job>(row, ctx)?,
        ObjectType::Runner => typed::<Runner>(row, ctx)?,
        ObjectType::Queue => typed::<Queue>(row, ctx)?,
        ObjectType::Webhook => typed::<Webhook>(row, ctx)?,
        ObjectType::IdentityProvider => typed::<IdentityProvider>(row, ctx)?,
        ObjectType::RoleBinding => typed::<RoleBinding>(row, ctx)?,
        ObjectType::JobSpec => typed::<metor_ci_types::spec::JobSpec>(row, ctx)?,
        ObjectType::Project => typed::<metor_ci_types::Project>(row, ctx)?,
        ObjectType::Artifact => typed::<metor_ci_types::Artifact>(row, ctx)?,
    };
    Ok(text.into())
}

/// Serializes a type-independent frame (`caught_up`, `heartbeat`, `resync_required`, `error`).
pub(crate) fn control_frame(f: WatchFrame<Job>) -> Out {
    Out::Text(serde_json::to_string(&f).unwrap_or_default().into())
}

/// The hub's shared state.
pub(crate) struct Inner {
    tx: broadcast::Sender<Arc<EventRecord>>,
    /// Stored before a batch is broadcast: every event `<= head` is final.
    head: AtomicI64,
    /// Stored after a batch is broadcast: every event `<= sent` is in every receiver.
    sent: AtomicI64,
    /// Set once the delivery loop has initialized `head`.
    ready: watch::Sender<bool>,
    listener_ok: AtomicBool,
    stalled: AtomicBool,
    wake: Notify,
    pool: PgPool,
    stale_after: TimeDelta,
    stall_warn: Duration,
    logs: LogHub,
}

impl Inner {
    fn head(&self) -> i64 {
        self.head.load(Ordering::Acquire)
    }

    fn derive_ctx(&self) -> DeriveCtx {
        DeriveCtx {
            now: Utc::now(),
            runner_stale_after: self.stale_after,
        }
    }

    async fn watermark(&self) -> Result<i64, ServerError> {
        Ok(sqlx::query_scalar(sql::WATERMARK)
            .fetch_one(&self.pool)
            .await?)
    }
}

/// Handle to the hub, shared by handlers.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
    heartbeat: Duration,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("head", &self.head())
            .field("listener_ok", &self.listener_ok())
            .field("stalled", &self.stalled())
            .field("heartbeat", &self.heartbeat)
            .finish_non_exhaustive()
    }
}

impl Hub {
    /// Creates a hub over `pool`. It delivers nothing until [`Hub::start`] is called.
    pub fn new(pool: PgPool, cfg: &ServerConfig) -> Self {
        let (tx, _) = broadcast::channel(cfg.watch_buffer.max(1));
        Self {
            inner: Arc::new(Inner {
                tx,
                head: AtomicI64::new(0),
                sent: AtomicI64::new(0),
                ready: watch::channel(false).0,
                listener_ok: AtomicBool::new(false),
                stalled: AtomicBool::new(false),
                wake: Notify::new(),
                pool,
                stale_after: cfg.stale_after(),
                stall_warn: Duration::from_secs(cfg.watch_stall_warn_secs),
                logs: LogHub::default(),
            }),
            heartbeat: Duration::from_secs(HEARTBEAT_SECS),
        }
    }

    /// Overrides the idle heartbeat interval (tests).
    pub fn with_heartbeat(mut self, every: Duration) -> Self {
        self.heartbeat = every;
        self
    }

    /// The idle heartbeat interval for watches and log tails.
    pub fn heartbeat(&self) -> Duration {
        self.heartbeat
    }

    /// Starts the listener and delivery loop on `tracker`; both stop when `shutdown` fires.
    pub fn start(&self, shutdown: CancellationToken, tracker: &TaskTracker) {
        listener::start(self.inner.clone(), shutdown, tracker);
    }

    /// Every event with `seq <= head()` is final: the safe `as_of` for lists and resume cursor
    /// for watches.
    pub fn head(&self) -> i64 {
        self.inner.head()
    }

    /// Whether the `LISTEN` connection is up.
    pub fn listener_ok(&self) -> bool {
        self.inner.listener_ok.load(Ordering::Acquire)
    }

    /// Whether a long transaction has held back delivery past `watch_stall_warn_secs`.
    pub fn stalled(&self) -> bool {
        self.inner.stalled.load(Ordering::Acquire)
    }

    /// Wakeups for log tails.
    pub fn logs(&self) -> &LogHub {
        &self.inner.logs
    }

    /// Starts a watch. A `since` below the watermark fails with 410 `resync_required` here, so
    /// handlers can answer before upgrading.
    pub async fn subscribe(
        &self,
        filter: WatchFilter,
        since: Option<i64>,
    ) -> Result<Subscription, ServerError> {
        subscribe::start(self.inner.clone(), self.heartbeat, filter, since).await
    }
}

/// 410 `resync_required` for a watermark of `pruned_through`.
pub(crate) fn resync_error(pruned_through: i64) -> ApiError {
    let oldest_seq = pruned_through + 1;
    ApiError::new(
        Code::ResyncRequired,
        format!("events up to {pruned_through} were pruned; re-list and watch from as_of"),
    )
    .with_details(serde_json::json!({ "oldest_seq": oldest_seq }))
}
