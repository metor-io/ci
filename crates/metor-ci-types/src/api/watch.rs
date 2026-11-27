use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::event::Event;
use crate::object::Spec;

/// Interval between heartbeat frames on idle watches and log tails.
pub const HEARTBEAT_SECS: u64 = 15;
/// Clients reconnect after this long without any frame.
pub const CLIENT_SILENCE_SECS: u64 = 45;
/// WebSocket close code sent after `resync_required`.
pub const CLOSE_RESYNC: u16 = 4410;

#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WatchParams {
    /// Resume after this seq; omit to start live from the head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

/// Server-to-client frames. Seqs strictly increase per connection and are gap-free (D25).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", bound = "")]
pub enum WatchFrame<T: Spec> {
    /// Sent once after the backlog (events with seq > since) has been replayed.
    CaughtUp {
        seq: i64,
    },
    Event {
        event: Event<T>,
    },
    /// Every [`HEARTBEAT_SECS`]; `seq` is the hub head, safe to resume from.
    Heartbeat {
        seq: i64,
    },
    /// `since` is older than retained events; the server closes with [`CLOSE_RESYNC`].
    ResyncRequired {
        oldest_seq: i64,
    },
    /// Fatal; the server closes the socket.
    Error {
        error: ApiError,
    },
}
