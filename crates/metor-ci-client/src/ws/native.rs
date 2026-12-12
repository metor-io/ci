//! The native transport: tokio-tungstenite, with the token in `Authorization`.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::Map;
use reqwest::StatusCode;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use super::{Frame, close_reason};
use crate::{Error, Result};

const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

type Raw = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// An open socket, read as [`Frame`]s.
pub(crate) type Socket = Map<Raw, fn(Result<Message, tungstenite::Error>) -> Frame>;

/// Opens a socket, sending the token as `Authorization: Bearer`. Pre-upgrade HTTP errors are
/// decoded into [`Error::Api`] where possible.
pub(super) async fn connect(
    url: Url,
    token: Option<&str>,
    tls: Arc<rustls::ClientConfig>,
) -> Result<Socket> {
    let mut req = url.as_str().into_client_request().map_err(ws_error)?;
    if let Some(token) = token {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| ws_error(tungstenite::Error::HttpFormat(e.into())))?;
        req.headers_mut().insert("authorization", value);
    }
    let connected = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(
            req,
            None,
            false,
            Some(tokio_tungstenite::Connector::Rustls(tls)),
        ),
    )
        .await
        .map_err(|_| {
            ws_error(tungstenite::Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "websocket connect timed out",
            )))
        })?;
    match connected {
        Ok((socket, _)) => Ok(socket.map(frame as fn(_) -> _)),
        Err(tungstenite::Error::Http(resp)) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            Err(Error::from_response(
                status,
                resp.body().as_deref().unwrap_or_default(),
            ))
        }
        Err(e) => Err(ws_error(e)),
    }
}

fn ws_error(e: tungstenite::Error) -> Error {
    match crate::tls::cert_error(&e) {
        Some(reason) => Error::UntrustedCert(reason),
        None => Error::WebSocket(Box::new(e)),
    }
}

fn frame(m: Result<Message, tungstenite::Error>) -> Frame {
    match m {
        Ok(Message::Text(t)) => Frame::Text(t.as_str().to_owned()),
        Ok(Message::Close(Some(f))) => Frame::Closed(close_reason(f.code.into(), &f.reason)),
        Ok(Message::Close(None)) => Frame::Closed("closed".into()),
        Ok(_) => Frame::Other,
        Err(e) => Frame::Closed(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use super::*;

    #[test]
    fn frames() {
        assert_eq!(frame(Ok(Message::text("hi"))), Frame::Text("hi".into()));
        assert_eq!(frame(Ok(Message::Ping(Default::default()))), Frame::Other);
        let close = CloseFrame {
            code: CloseCode::from(4410),
            reason: "resync required".into(),
        };
        assert_eq!(
            frame(Ok(Message::Close(Some(close)))),
            Frame::Closed("closed (4410): resync required".into())
        );
        assert!(matches!(
            frame(Err(tungstenite::Error::ConnectionClosed)),
            Frame::Closed(_)
        ));
    }
}
