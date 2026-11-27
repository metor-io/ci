//! The browser transport: `web_sys::WebSocket`, with the token in the subprotocol list (D67).
//!
//! Browsers can't set `Authorization` on a WebSocket, so the socket offers
//! `["metor-ci.v1", "bearer.<token>"]`. A rejected upgrade is only a failed connection here, not
//! an HTTP status, so it surfaces as [`Frame::Closed`]; the caller then probes `GET /info` to
//! tell a bad token from a network failure (see [`super::rejected`]).
//!
//! This backend is not covered by the native test suite; everything above the [`Frame`] stream
//! is shared with the native one.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_channel::mpsc;
use futures_util::{Stream, StreamExt};
use metor_ci_types::api::headers::{WS_PROTOCOL, bearer_protocol};
use url::Url;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{CloseEvent, MessageEvent, WebSocket};

use super::{Frame, close_reason};
use crate::{Error, Result};

/// An open browser socket, read as [`Frame`]s. Dropping it closes the socket.
pub(crate) struct Socket {
    ws: WebSocket,
    rx: mpsc::UnboundedReceiver<Frame>,
    // Kept alive for as long as the socket may call them.
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

/// Opens a socket offering [`WS_PROTOCOL`] and the token's bearer entry.
pub(super) async fn connect(url: Url, token: Option<&str>) -> Result<Socket> {
    let protocols = js_sys::Array::of1(&WS_PROTOCOL.into());
    if let Some(t) = token {
        protocols.push(&bearer_protocol(t).into());
    }
    let ws = WebSocket::new_with_str_sequence(url.as_str(), &protocols)
        .map_err(|e| Error::WebSocket(format!("cannot open {url}: {e:?}").into()))?;
    let (tx, rx) = mpsc::unbounded();

    let on_message = {
        let tx = tx.clone();
        Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let frame = e.data().as_string().map_or(Frame::Other, Frame::Text);
            let _ = tx.unbounded_send(frame);
        })
    };
    // A failed connection fires `error` and then `close` (1006), so `close` alone is enough.
    let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |e: CloseEvent| {
        let _ = tx.unbounded_send(Frame::Closed(close_reason(e.code(), &e.reason())));
        tx.close_channel();
    });
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    Ok(Socket {
        ws,
        rx,
        _on_message: on_message,
        _on_close: on_close,
    })
}

impl Stream for Socket {
    type Item = Frame;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Frame>> {
        self.rx.poll_next_unpin(cx)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}
