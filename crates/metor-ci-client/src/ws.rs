//! WebSocket plumbing shared by watches and log tails.

use std::time::Duration;

use futures_util::StreamExt;
use metor_ci_types::Code;
use metor_ci_types::api::watch::CLIENT_SILENCE_SECS;
use reqwest::StatusCode;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use crate::backoff::Backoff;
use crate::{Client, Error, Result};

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const SILENCE: Duration = Duration::from_secs(CLIENT_SILENCE_SECS);

/// Reconnect backoff: 250 ms to 30 s with jitter.
pub(crate) fn backoff() -> Backoff {
    Backoff::new(Duration::from_millis(250), Duration::from_secs(30))
}

/// Opens a socket to `url` (an `http(s)` URL, or an error from building one), sending the bearer
/// token on the upgrade. Pre-upgrade HTTP errors are decoded into [`Error::Api`] where possible.
pub(crate) async fn connect(client: &Client, url: Result<Url>) -> Result<Socket> {
    let mut url = url?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let _ = url.set_scheme(scheme);
    let mut req = url.as_str().into_client_request()?;
    if let Some(token) = client.token() {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| tungstenite::Error::HttpFormat(e.into()))?;
        req.headers_mut().insert("authorization", value);
    }
    match tokio_tungstenite::connect_async(req).await {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::Error::Http(resp)) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            Err(Error::from_response(
                status,
                resp.body().as_deref().unwrap_or_default(),
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// What the next read from a socket produced.
pub(crate) enum Read {
    Text(String),
    /// Closed, failed, or silent for 45 s; the caller should reconnect.
    Lost(String),
}

/// Reads the next text frame, skipping control and binary frames.
pub(crate) async fn read(socket: &mut Socket) -> Read {
    loop {
        match tokio::time::timeout(SILENCE, socket.next()).await {
            Err(_) => return Read::Lost(format!("no frame for {CLIENT_SILENCE_SECS}s")),
            Ok(None) => return Read::Lost("connection closed".into()),
            Ok(Some(Err(e))) => return Read::Lost(e.to_string()),
            Ok(Some(Ok(Message::Text(t)))) => return Read::Text(t.as_str().to_owned()),
            Ok(Some(Ok(Message::Close(frame)))) => {
                return Read::Lost(match frame {
                    Some(f) => format!("closed ({}): {}", u16::from(f.code), f.reason),
                    None => "closed".into(),
                });
            }
            Ok(Some(Ok(_))) => {}
        }
    }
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
