use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::task::{Context, Poll};

use futures_util::{Stream, StreamExt};
use metor_ci_types::api::{Order, Ref, Resource, WatchFrame, WatchParams, routes};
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

/// A resuming watch: a stream of events that survives disconnects.
///
/// The cursor advances on every event, `caught_up` and heartbeat. On close, error or 45 s of
/// silence it reconnects with `since = cursor`, backing off from 250 ms to 30 s. 400/401/403/404
/// and resync errors are yielded once and end the stream.
pub struct WatchStream<R: Spec> {
    inner: Pin<Box<dyn Stream<Item = Result<Event<R>>> + Send>>,
    cursor: Arc<AtomicI64>,
}

const NO_CURSOR: i64 = i64::MIN;

impl<R: Spec> WatchStream<R> {
    /// The resume cursor: the last seq seen, or the initial `since`.
    pub fn seq(&self) -> Option<i64> {
        load(&self.cursor)
    }

    fn new(
        client: Client,
        since: Option<i64>,
        url: impl Fn(Option<i64>) -> Result<Url> + Send + 'static,
    ) -> Self {
        let cursor = Arc::new(AtomicI64::new(since.unwrap_or(NO_CURSOR)));
        Self {
            inner: Box::pin(run(client, cursor.clone(), url)),
            cursor,
        }
    }

    fn failed(e: Error, since: Option<i64>) -> Self {
        Self {
            inner: Box::pin(futures_util::stream::once(async { Err(e) })),
            cursor: Arc::new(AtomicI64::new(since.unwrap_or(NO_CURSOR))),
        }
    }
}

impl<R: Spec> Stream for WatchStream<R> {
    type Item = Result<Event<R>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

impl<R: Spec> std::fmt::Debug for WatchStream<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchStream")
            .field("seq", &self.seq())
            .finish_non_exhaustive()
    }
}

fn load(cursor: &AtomicI64) -> Option<i64> {
    Some(cursor.load(Ordering::Relaxed)).filter(|&c| c != NO_CURSOR)
}

/// Turns a `resync_required` API error into [`Error::ResyncRequired`].
pub(crate) fn resync(e: Error, since: Option<i64>) -> Error {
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

fn run<R: Spec>(
    client: Client,
    cursor: Arc<AtomicI64>,
    url: impl Fn(Option<i64>) -> Result<Url> + Send + 'static,
) -> impl Stream<Item = Result<Event<R>>> + Send {
    async_stream::stream! {
        let mut backoff = ws::backoff();
        loop {
            let since = load(&cursor);
            let connected = match url(since) {
                Ok(u) => ws::connect(&client, u).await,
                Err(e) => Err(e),
            };
            let mut socket = match connected {
                Ok(s) => s,
                Err(e) => {
                    let e = resync(e, since);
                    if ws::is_terminal(&e) {
                        yield Err(e);
                        return;
                    }
                    tracing::warn!(error = %e, ?since, "watch connect failed; retrying");
                    backoff.sleep().await;
                    continue;
                }
            };
            let reason = loop {
                let text = match ws::read(&mut socket).await {
                    Read::Text(t) => t,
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
                        cursor.fetch_max(seq, Ordering::Relaxed);
                        backoff.reset();
                    }
                    WatchFrame::Heartbeat { seq } => {
                        cursor.fetch_max(seq, Ordering::Relaxed);
                    }
                    WatchFrame::Event { event } => {
                        let seq = event.seq();
                        if load(&cursor).is_some_and(|c| seq <= c) {
                            tracing::debug!(seq, "dropping replayed watch event");
                            continue;
                        }
                        cursor.store(seq, Ordering::Relaxed);
                        yield Ok(event);
                    }
                    WatchFrame::ResyncRequired { oldest_seq } => {
                        yield Err(Error::ResyncRequired { since: load(&cursor), oldest_seq });
                        return;
                    }
                    WatchFrame::Error { error } => {
                        let e = resync(Error::Api { status: error.http_status(), error }, load(&cursor));
                        if ws::is_terminal(&e) {
                            yield Err(e);
                            return;
                        }
                        break e.to_string();
                    }
                }
            };
            tracing::warn!(%reason, since = ?load(&cursor), "watch disconnected; reconnecting");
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
        WatchStream::new(self.client.clone(), since, move |since| {
            client.url_with_query(
                &routes::collection_watch::<R>(),
                &[&WatchParams { since }, &filter],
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

    /// Lists every match (ascending), yields a [`ListWatchEvent::Snapshot`], then watches from
    /// the list's `as_of`. On a resync it starts over with a fresh snapshot.
    pub fn list_watch(
        &self,
        filter: R::Filter,
    ) -> impl Stream<Item = Result<ListWatchEvent<R>>> + Send + 'static {
        let api = self.clone();
        async_stream::stream! {
            let mut backoff = ws::backoff();
            'outer: loop {
                let mut items = Vec::new();
                let mut as_of = None;
                let mut failed = None;
                let mut pages = pin!(api.pages(filter.clone(), Order::Asc));
                while let Some(page) = pages.next().await {
                    match page {
                        Ok(p) => {
                            as_of.get_or_insert(p.as_of);
                            items.extend(p.items);
                        }
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
                match failed {
                    Some(e) if e.is_transient() => {
                        tracing::warn!(error = %e, "list failed; retrying");
                        backoff.sleep().await;
                        continue;
                    }
                    Some(e) => {
                        yield Err(e);
                        return;
                    }
                    None => backoff.reset(),
                }
                let as_of = as_of.unwrap_or_default();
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
