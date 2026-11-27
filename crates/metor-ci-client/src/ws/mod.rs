//! WebSocket plumbing shared by watches and log tails.
//!
//! The transport is chosen by target (D68): tokio-tungstenite natively, the browser's
//! `WebSocket` on wasm. Both backends turn a socket into a stream of [`Frame`]s; reading,
//! silence detection and the reconnect policy live here and are shared.

#[cfg(target_family = "wasm")]
mod browser;
#[cfg(not(target_family = "wasm"))]
mod native;

use std::time::Duration;

use futures_util::StreamExt;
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

/// Reconnect backoff: 250 ms to 30 s with jitter.
pub(crate) fn backoff() -> Backoff {
    Backoff::new(Duration::from_millis(250), Duration::from_secs(30))
}

/// Opens a socket to `url` (an `http(s)` URL, or an error from building one), authenticating with
/// the client's token.
pub(crate) async fn connect(client: &Client, url: Result<Url>) -> Result<Socket> {
    let mut url = url?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let _ = url.set_scheme(scheme);
    backend::connect(url, client.token()).await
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
        Error::ResyncRequired { .. } | Error::Decode(_) | Error::Url(_) => true,
        _ => false,
    }
}
