//! Resuming watches: [`WatchStream`] and [`Api::list_watch`].

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::task::{Context, Poll};

use futures_util::{Stream, StreamExt};
use metor_ci_types::api::{Ref, Resource, WatchFrame, WatchParams, routes};
use metor_ci_types::{Code, Event, Object, Spec};
use url::Url;

use crate::ws::{self, Read};
use crate::{Api, Client, Error, Result};

/// One item of [`Api::list_watch`].
#[derive(Clone, Debug, PartialEq)]
pub enum ListWatchEvent<R: Spec> {
    /// The full matching set at `as_of`; sent first and again after every resync.
    Snapshot { items: Vec<Object<R>>, as_of: i64 },
    /// A change after the latest snapshot.
    Event(Event<R>),
}

/// One item of [`WatchStream::with_status`]: an event, or a change in the connection.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchUpdate<R: Spec> {
    Event(Event<R>),
    /// The connection dropped, or a reconnect failed, and the stream is retrying. Sent once per
    /// outage, with the first reason.
    Lost(String),
    /// A reconnect after [`WatchUpdate::Lost`] caught up with the server.
    Restored,
}

/// A resuming watch: a stream of events that survives disconnects.
///
/// The cursor advances on every event, `caught_up` and heartbeat. On close, error or 45 s of
/// silence it reconnects with `since = cursor`, backing off from 250 ms to 30 s. 400/401/403/404
/// and resync errors are yielded once and end the stream.
pub struct WatchStream<R: Spec> {
    inner: BoxStream<Result<WatchUpdate<R>>>,
    cursor: Arc<Cursor>,
}

/// A boxed stream; `Send` except on wasm, where browser sockets and timers are not.
#[cfg(not(target_family = "wasm"))]
type BoxStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;
#[cfg(target_family = "wasm")]
type BoxStream<T> = Pin<Box<dyn Stream<Item = T>>>;

impl<R: Spec> WatchStream<R> {
    /// The resume cursor: the last seq seen, or the initial `since`.
    pub fn seq(&self) -> Option<i64> {
        self.cursor.get()
    }

    fn new(
        client: Client,
        since: Option<i64>,
        url: impl Fn(Option<i64>) -> Result<Url> + Send + 'static,
    ) -> Self {
        let cursor = Arc::new(Cursor::new(since));
        Self {
            inner: Box::pin(run(client, cursor.clone(), url)),
            cursor,
        }
    }

    /// The same watch, also reporting when its connection is lost and restored, so a UI can say
    /// that it is reconnecting.
    pub fn with_status(self) -> impl Stream<Item = Result<WatchUpdate<R>>> + 'static {
        self.inner
    }

    /// A stream that yields `e` once and ends.
    fn failed(e: Error, since: Option<i64>) -> Self {
        Self {
            inner: Box::pin(futures_util::stream::once(async { Err(e) })),
            cursor: Arc::new(Cursor::new(since)),
        }
    }
}

impl<R: Spec> Stream for WatchStream<R> {
    type Item = Result<Event<R>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            return match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(WatchUpdate::Lost(_) | WatchUpdate::Restored))) => continue,
                Poll::Ready(Some(Ok(WatchUpdate::Event(e)))) => Poll::Ready(Some(Ok(e))),
                Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            };
        }
    }
}

impl<R: Spec> std::fmt::Debug for WatchStream<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchStream")
            .field("seq", &self.seq())
            .finish_non_exhaustive()
    }
}

/// The resume position shared between a [`WatchStream`] and its reconnect loop.
struct Cursor(AtomicI64);

impl Cursor {
    /// Marks "no cursor yet": watch live from the head.
    const NONE: i64 = i64::MIN;

    fn new(since: Option<i64>) -> Self {
        Self(AtomicI64::new(since.unwrap_or(Self::NONE)))
    }

    fn get(&self) -> Option<i64> {
        Some(self.0.load(Ordering::Relaxed)).filter(|&c| c != Self::NONE)
    }

    fn set(&self, seq: i64) {
        self.0.store(seq, Ordering::Relaxed);
    }

    /// Moves forward to `seq` if that is further along.
    fn advance(&self, seq: i64) {
        self.0.fetch_max(seq, Ordering::Relaxed);
    }
}

/// Turns a `resync_required` API error into [`Error::ResyncRequired`] carrying `since`.
fn with_cursor(e: Error, since: Option<i64>) -> Error {
    match e {
        Error::Api { error, .. } if error.code == Code::ResyncRequired => {
            let oldest_seq = error
                .details
                .get("oldest_seq")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default();
            Error::ResyncRequired { since, oldest_seq }
        }
        e => e,
    }
}

/// The reconnect loop behind [`WatchStream`].
fn run<R: Spec>(
    client: Client,
    cursor: Arc<Cursor>,
    url: impl Fn(Option<i64>) -> Result<Url> + Send + 'static,
) -> impl Stream<Item = Result<WatchUpdate<R>>> {
    async_stream::stream! {
        let mut backoff = ws::backoff();
        let mut lost = false;
        loop {
            let since = cursor.get();
            let mut socket = match ws::connect(&client, url(since)).await {
                Ok(s) => s,
                Err(e) => {
                    let e = with_cursor(e, since);
                    if ws::is_terminal(&e) {
                        yield Err(e);
                        return;
                    }
                    tracing::warn!(error = %e, ?since, "watch connect failed; retrying");
                    if !lost {
                        lost = true;
                        yield Ok(WatchUpdate::Lost(e.to_string()));
                    }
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
                let frame = match serde_json::from_str::<WatchFrame<R>>(&text) {
                    Ok(f) => f,
                    Err(e) => {
                        yield Err(e.into());
                        return;
                    }
                };
                match frame {
                    WatchFrame::CaughtUp { seq } => {
                        cursor.advance(seq);
                        backoff.reset();
                        if lost {
                            lost = false;
                            yield Ok(WatchUpdate::Restored);
                        }
                    }
                    WatchFrame::Heartbeat { seq } => cursor.advance(seq),
                    WatchFrame::Event { event } => {
                        let seq = event.seq();
                        if cursor.get().is_some_and(|c| seq <= c) {
                            tracing::debug!(seq, "dropping replayed watch event");
                            continue;
                        }
                        cursor.set(seq);
                        yield Ok(WatchUpdate::Event(event));
                    }
                    WatchFrame::ResyncRequired { oldest_seq } => {
                        yield Err(Error::ResyncRequired { since: cursor.get(), oldest_seq });
                        return;
                    }
                    WatchFrame::Error { error } => {
                        let e = with_cursor(Error::Api { status: error.http_status(), error }, cursor.get());
                        if ws::is_terminal(&e) {
                            yield Err(e);
                            return;
                        }
                        break e.to_string();
                    }
                }
            };
            if !heard && let Some(e) = ws::rejected(&client).await {
                yield Err(e);
                return;
            }
            tracing::warn!(%reason, since = ?cursor.get(), "watch disconnected; reconnecting");
            if !lost {
                lost = true;
                yield Ok(WatchUpdate::Lost(reason));
            }
            backoff.sleep().await;
        }
    }
}

impl<R: Resource> Api<R> {
    /// Watches the collection (`/{type}/watch`) from `since`, or live from the head when `None`.
    ///
    /// For a gap-free list then watch, pass a list's `as_of`; see [`Self::list_watch`].
    pub fn watch(&self, filter: R::Filter, since: Option<i64>) -> WatchStream<R> {
        if let Err(error) = R::check_watch_filter(&filter) {
            return WatchStream::failed(
                Error::Api {
                    status: error.http_status(),
                    error,
                },
                since,
            );
        }
        let client = self.client.clone();
        let extra = R::extra_query(&filter);
        WatchStream::new(self.client.clone(), since, move |since| {
            client.url_with_query(
                &routes::collection_watch::<R>(),
                &[&WatchParams { since }, &filter, &extra],
            )
        })
    }

    /// Watches one object (`/{type}/{ref}/watch`). `since = obj.version` is a valid cursor here.
    pub fn watch_one(&self, r: impl Into<Ref<R>>, since: Option<i64>) -> WatchStream<R> {
        let client = self.client.clone();
        let path = routes::item_watch_path(&r.into());
        WatchStream::new(self.client.clone(), since, move |since| {
            client.url_with_query(&path, &[&WatchParams { since }])
        })
    }

    /// Takes a [`snapshot`](Self::snapshot), yields it, then watches from its `as_of`. On a
    /// resync it starts over with a fresh snapshot.
    pub fn list_watch(
        &self,
        filter: R::Filter,
    ) -> impl Stream<Item = Result<ListWatchEvent<R>>> + 'static {
        let api = self.clone();
        async_stream::stream! {
            let mut backoff = ws::backoff();
            'outer: loop {
                let (items, as_of) = match api.snapshot(filter.clone()).await {
                    Ok(snapshot) => snapshot,
                    Err(e) if e.is_transient() => {
                        tracing::warn!(error = %e, "list failed; retrying");
                        backoff.sleep().await;
                        continue;
                    }
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };
                backoff.reset();
                yield Ok(ListWatchEvent::Snapshot { items, as_of });
                let mut watch = api.watch(filter.clone(), Some(as_of));
                while let Some(ev) = watch.next().await {
                    match ev {
                        Ok(ev) => yield Ok(ListWatchEvent::Event(ev)),
                        Err(e @ Error::ResyncRequired { .. }) => {
                            tracing::warn!(error = %e, "watch fell behind; re-listing");
                            continue 'outer;
                        }
                        Err(e) => {
                            yield Err(e);
                            return;
                        }
                    }
                }
                return;
            }
        }
    }
}
