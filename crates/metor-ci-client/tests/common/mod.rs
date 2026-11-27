#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use metor_ci_types::api::ApiError;
use metor_ci_types::{Code, Job, Object, Runner};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};

pub const TOKEN: &str = "tok";

pub fn job(id: i64, version: i64, state: Value) -> Object<Job> {
    serde_json::from_value(json!({
        "id": id, "name": "ci", "version": version,
        "created_at": "2026-11-26T22:00:00Z", "updated_at": "2026-11-26T22:00:00Z",
        "tasks": [{"id": "build", "cmds": ["make"]}],
        "state": state,
    }))
    .unwrap()
}

pub fn runner(id: i64, version: i64, metadata: Value) -> Object<Runner> {
    serde_json::from_value(json!({
        "id": id, "name": "gpu-box-1", "version": version,
        "created_at": "2026-11-26T22:00:00Z", "updated_at": "2026-11-26T22:00:00Z",
        "metadata": metadata, "last_seen": "2026-11-26T22:00:00Z",
        "derived": {"online": true},
    }))
    .unwrap()
}

pub fn api_error(code: Code, details: Value) -> Value {
    serde_json::to_value(ApiError::new(code, code.name()).with_details(details)).unwrap()
}

/// What the scripted server does with one connection.
pub enum Reply {
    /// A plain HTTP response.
    Http(u16, Value),
    /// Upgrade, send these frames, then drop the TCP connection without a close frame.
    WsDrop(Vec<Value>),
    /// Upgrade, send these frames, then stay open (silent) until the test ends.
    WsHold(Vec<Value>),
    /// Upgrade, send these frames, then close normally.
    WsClose(Vec<Value>),
}

/// A recorded request: the request target and the Authorization header.
#[derive(Debug, Clone)]
pub struct Seen {
    pub target: String,
    pub auth: Option<String>,
}

/// A one-request-per-connection server that plays `script` in order and records requests.
pub struct Scripted {
    pub url: String,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl Scripted {
    pub async fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let rec = seen.clone();
        tokio::spawn(async move {
            for reply in script {
                let (stream, _) = listener.accept().await.unwrap();
                let rec = rec.clone();
                tokio::spawn(serve(stream, reply, rec));
            }
        });
        Self { url, seen }
    }

    pub fn targets(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.target.clone())
            .collect()
    }
}

async fn serve(mut stream: TcpStream, reply: Reply, seen: Arc<Mutex<Vec<Seen>>>) {
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        if stream.read(&mut byte).await.unwrap() == 0 {
            return;
        }
        buf.push(byte[0]);
    }
    let head = String::from_utf8(buf).unwrap();
    let mut lines = head.lines();
    let target = lines.next().unwrap().split(' ').nth(1).unwrap().to_string();
    let header = |name: &str| {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };
    seen.lock().unwrap().push(Seen {
        target,
        auth: header("authorization"),
    });
    let (frames, end) = match reply {
        Reply::Http(status, body) => {
            let body = body.to_string();
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            return;
        }
        Reply::WsDrop(f) => (f, 0),
        Reply::WsHold(f) => (f, 1),
        Reply::WsClose(f) => (f, 2),
    };
    let accept = derive_accept_key(header("sec-websocket-key").unwrap().as_bytes());
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await.unwrap();
    let mut ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    use futures_util::SinkExt;
    for f in frames {
        ws.send(Message::Text(Utf8Bytes::from(f.to_string())))
            .await
            .unwrap();
    }
    match end {
        0 => drop(ws),
        1 => {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        _ => {
            let _ = ws.close(None).await;
        }
    }
}
