//! WebSocket plumbing shared by watches and log tails.
//!
//! The transport is chosen by target: tokio-tungstenite natively, the browser's
//! `WebSocket` on wasm. Both backends turn a socket into a stream of [`Frame`]s; reading,
//! silence detection and the reconnect policy live here and are shared.

#[cfg(target_family = "wasm")]
mod browser;
#[cfg(not(target_family = "wasm"))]
mod native;

use std::time::Duration;

use futures_util::{Stream, StreamExt};
use metor_ci_types::Code;
use metor_ci_types::api::watch::CLIENT_SILENCE_SECS;
use url::Url;

#[cfg(target_family = "wasm")]
use self::browser as backend;
#[cfg(not(target_family = "wasm"))]
use self::native as backend;
use crate::backoff::Backoff;
use crate::{Client, Error, Result, time};

pub(crate) use backend::Socket;

const SILENCE: Duration = Duration::from_secs(CLIENT_SILENCE_SECS);

/// One item read from a socket, whatever the backend.
#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Text(String),
    /// The socket closed or failed; carries a human-readable reason.
    Closed(String),
    /// A frame the client ignores: binary, ping or pong.
    Other,
}

/// What a stream handler asks [`drive`] to do after reading a text frame.
pub(crate) enum Step<T> {
    /// Keep reading from the current socket.
    Continue,
    /// Reset reconnect backoff and keep reading.
    Reset,
    /// Yield an item and keep reading.
    Yield(T),
    /// Reset reconnect backoff, yield an item, and keep reading.
    YieldReset(T),
    /// Drop the current socket and reconnect with the given reason.
    Reconnect(String),
    /// End the stream cleanly.
    Stop,
    /// Yield a terminal error and end the stream.
    Fail(Error),
}

/// Protocol hooks for [`drive`], shared by watches and log tails.
pub(crate) trait Handler {
    type Item;

    fn url(&mut self) -> Result<Url>;

    fn map_connect_err(&mut self, e: Error) -> Error {
        e
    }

    fn on_text(&mut self, text: &str) -> Step<Self::Item>;

    fn on_lost(&mut self, _reason: String) -> Option<Self::Item> {
        None
    }
}

/// Drives a reconnecting WebSocket stream with exponential backoff, silence detection, and
/// browser upgrade-rejection probing.
pub(crate) fn drive<H: Handler>(
    client: Client,
    kind: &'static str,
    mut handler: H,
) -> impl Stream<Item = Result<H::Item>> {
    async_stream::stream! {
        let mut backoff = Backoff::default();
        loop {
            let mut socket = match connect(&client, handler.url()).await {
                Ok(s) => s,
                Err(e) => {
                    let e = handler.map_connect_err(e);
                    if is_terminal(&e) {
                        yield Err(e);
                        return;
                    }
                    tracing::warn!(kind, error = %e, "stream connect failed; retrying");
                    if let Some(item) = handler.on_lost(e.to_string()) {
                        yield Ok(item);
                    }
                    backoff.sleep().await;
                    continue;
                }
            };
            let mut heard = false;
            let reason = loop {
                let text = match read(&mut socket).await {
                    Read::Text(t) => {
                        heard = true;
                        t
                    }
                    Read::Lost(reason) => break reason,
                };
                match handler.on_text(&text) {
                    Step::Continue => {}
                    Step::Reset => backoff.reset(),
                    Step::Yield(item) => yield Ok(item),
                    Step::YieldReset(item) => {
                        backoff.reset();
                        yield Ok(item);
                    }
                    Step::Reconnect(reason) => break reason,
                    Step::Stop => return,
                    Step::Fail(e) => {
                        yield Err(e);
                        return;
                    }
                }
            };
            if !heard && let Some(e) = rejected(&client).await {
                yield Err(e);
                return;
            }
            tracing::warn!(kind, %reason, "stream disconnected; reconnecting");
            if let Some(item) = handler.on_lost(reason) {
                yield Ok(item);
            }
            backoff.sleep().await;
        }
    }
}

/// Opens a socket to `url` (an `http(s)` URL, or an error from building one), authenticating with
/// the client's token.
pub(crate) async fn connect(client: &Client, url: Result<Url>) -> Result<Socket> {
    let mut url = url?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let _ = url.set_scheme(scheme);
    #[cfg(target_family = "wasm")]
    return backend::connect(url, client.token()).await;
    #[cfg(not(target_family = "wasm"))]
    backend::connect(url, client.token(), client.inner.ws_tls.clone()).await
}

/// What the next read from a socket produced.
pub(crate) enum Read {
    Text(String),
    /// Closed, failed, or silent for 45 s; the caller should reconnect.
    Lost(String),
}

/// Reads the next text frame, skipping the others.
pub(crate) async fn read(socket: &mut Socket) -> Read {
    loop {
        match time::timeout(SILENCE, socket.next()).await {
            Err(time::Elapsed) => {
                return Read::Lost(format!("no frame for {CLIENT_SILENCE_SECS}s"));
            }
            Ok(None) => return Read::Lost("connection closed".into()),
            Ok(Some(Frame::Text(t))) => return Read::Text(t),
            Ok(Some(Frame::Closed(reason))) => return Read::Lost(reason),
            Ok(Some(Frame::Other)) => {}
        }
    }
}

/// The error that ends a watch or tail whose connection was lost before its first frame, if the
/// server rejected it; `None` keeps the reconnect policy.
///
/// Natively a rejected upgrade is already an HTTP error from [`connect`]. Browsers hide the
/// upgrade's status, so on wasm the client asks `GET /info` and classifies the answer with
/// [`rejection`].
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn rejected(_client: &Client) -> Option<Error> {
    None
}

/// The error that ends a watch or tail whose connection was lost before its first frame, if the
/// server rejected it; `None` keeps the reconnect policy.
///
/// Browsers hide the upgrade's HTTP status, so the client asks `GET /info` and classifies the
/// answer with [`rejection`].
#[cfg(target_family = "wasm")]
pub(crate) async fn rejected(client: &Client) -> Option<Error> {
    rejection(client.info().await.map(drop))
}

/// Classifies a `GET /info` probe: a 401 is the real reason the socket failed and ends the
/// stream; anything else, success or another error, is left to the backoff.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) fn rejection(probe: Result<()>) -> Option<Error> {
    match probe {
        Err(e @ Error::Api { status: 401, .. }) => Some(e),
        _ => None,
    }
}

/// The reason text of a close frame.
fn close_reason(code: u16, reason: &str) -> String {
    format!("closed ({code}): {reason}")
}

/// Whether `e` ends a watch or tail instead of triggering a reconnect.
pub(crate) fn is_terminal(e: &Error) -> bool {
    match e {
        Error::Api { status, error } => {
            matches!(status, 400 | 401 | 403 | 404 | 410) || error.code == Code::ResyncRequired
        }
        Error::Unexpected { status, .. } => matches!(status, 400 | 401 | 403 | 404),
        Error::ResyncRequired { .. }
        | Error::Decode(_)
        | Error::Url(_)
        | Error::UntrustedCert(_)
        | Error::BadCa(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::api::ApiError;

    use super::*;

    fn api(status: u16, code: Code) -> Error {
        Error::Api {
            status,
            error: ApiError::new(code, "x"),
        }
    }

    #[test]
    fn only_a_401_probe_ends_the_stream() {
        let e = rejection(Err(api(401, Code::Unauthenticated))).expect("401 ends");
        assert!(e.is(Code::Unauthenticated));
        assert!(rejection(Err(api(401, Code::TokenExpired))).is_some());
        assert!(rejection(Ok(())).is_none());
        assert!(rejection(Err(api(403, Code::Forbidden))).is_none());
        assert!(rejection(Err(api(503, Code::Unavailable))).is_none());
        let other = Error::Unexpected {
            status: 502,
            body: String::new(),
        };
        assert!(rejection(Err(other)).is_none());
    }
}
