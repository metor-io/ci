//! Custom headers and the `ETag`/`If-Match` encoding of object versions.

use super::ApiError;
use crate::codes::Code;

/// The event high-water mark at read time, sent on list responses. Mirrors
/// [`ListResponse::as_of`](super::ListResponse::as_of).
pub const X_METOR_SEQ: &str = "x-metor-seq";

/// The WebSocket subprotocol of watch and log-tail sockets. The server echoes it when offered.
pub const WS_PROTOCOL: &str = "metor-ci.v1";

const BEARER_PROTOCOL_PREFIX: &str = "bearer.";

/// The `Sec-WebSocket-Protocol` entry that carries `token` for clients that can't set
/// `Authorization` on a WebSocket, such as browsers. Offer it next to [`WS_PROTOCOL`].
///
/// A subprotocol must be an HTTP token, so the base64 `=` padding is dropped.
pub fn bearer_protocol(token: &str) -> String {
    format!("{BEARER_PROTOCOL_PREFIX}{}", token.trim_end_matches('='))
}

/// The token in a [`bearer_protocol`] entry, with its padding restored; `None` for any other
/// entry.
pub fn token_from_protocol(entry: &str) -> Option<String> {
    let t = entry.strip_prefix(BEARER_PROTOCOL_PREFIX)?;
    let pad = (4 - t.len() % 4) % 4;
    Some(format!("{t}{}", "=".repeat(pad)))
}

/// The `ETag` value for an object version: a concurrency token, not a content hash.
pub fn etag(version: i64) -> String {
    format!("\"{version}\"")
}

/// Parses `If-Match: "<version>"`; the quotes are optional. `*` and weak tags are rejected.
pub fn parse_if_match(v: &str) -> Result<i64, ApiError> {
    let v = v.trim();
    let bad = || {
        ApiError::new(
            Code::IfMatchMismatch,
            format!("If-Match must be a single version, got {v:?}"),
        )
    };
    if v.starts_with("W/") || v == "*" {
        return Err(bad());
    }
    let inner = match (v.starts_with('"'), v.ends_with('"')) {
        (true, true) if v.len() >= 2 => &v[1..v.len() - 1],
        (false, false) => v,
        _ => return Err(bad()),
    };
    inner.parse().map_err(|_| bad())
}
