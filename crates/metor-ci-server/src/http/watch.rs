//! WebSocket watch endpoints and the shared socket pump.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::headers::WS_PROTOCOL;
use metor_ci_types::api::{NameAddressable, Ref, Resource, WatchParams};
use metor_ci_types::{Job, Project};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval};
use tokio_util::sync::CancellationToken;

use super::extract::{Item, Scope};
use super::{ApiQuery, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::ObjectQueries;
use crate::error::Result;
use crate::hub::{Out, WatchFilter};

/// The largest frame a client may send on a watch or tail socket.
const MAX_CLIENT_MESSAGE: usize = 64 << 10;
const PING_EVERY: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(90);

/// Upgrades to a socket that forwards `rx`. Selects [`WS_PROTOCOL`] when the client offered it;
/// a `bearer.*` entry is never selected.
pub(super) fn upgrade(ws: WebSocketUpgrade, s: &AppState, rx: mpsc::Receiver<Out>) -> Response {
    let shutdown = s.shutdown.clone();
    ws.protocols([WS_PROTOCOL])
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |sock| pump(sock, rx, shutdown))
}

/// Watches jobs, parsing `meta.*` query entries alongside the typed filter.
pub async fn watch_jobs(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(mut f): ApiQuery<metor_ci_types::api::JobFilter>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::Job, Target::default())?;
    f.meta = metor_ci_types::metadata::MetaFilter::from_query(raw.as_deref().unwrap_or(""));
    scope.narrow::<Job>(&mut f);
    Job::check_watch_filter(&f)?;
    let sub = s.hub.subscribe(WatchFilter::jobs(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

/// Watches a collection of `R`.
pub async fn watch_collection<R>(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(mut f): ApiQuery<R::Filter>,
    ws: WebSocketUpgrade,
) -> Result<Response>
where
    R: Resource,
    for<'a> &'a R::Filter: Into<WatchFilter>,
{
    authed.authorize(Operation::Watch, R::TYPE, Target::default())?;
    scope.narrow::<R>(&mut f);
    R::check_watch_filter(&f)?;
    let sub = s.hub.subscribe((&f).into(), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

/// Watches one job by numeric id.
pub async fn watch_job(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id }): Path<Item>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let id = job_id(&id)?;
    authed.authorize(Operation::Watch, ResourceKind::Job, Target::object(id.0))?;
    s.pool.get::<Job>(id).await?;
    scope.holds::<Job>(&s.pool, id).await?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Job>(Some(id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

/// Watches one named resource by id or name.
pub async fn watch_named<R: NameAddressable>(
    State(s): State<AppState>,
    authed: Authed,
    scope: Scope,
    Path(Item { id: r }): Path<Item>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let obj = scope.get::<R>(&s.pool, &r).await?;
    authed.authorize(Operation::Watch, R::TYPE, Target::named(&obj))?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<R>(Some(obj.id.into())), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

async fn close(sock: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = sock.send(Message::Close(Some(frame))).await;
}

/// Forwards frames to the socket. Pings every 30 s and gives up after 90 s of silence; on
/// shutdown it sends Close 1001 explicitly (axum 0.8 has no `WebSocket::close`).
pub(crate) async fn pump(
    mut sock: WebSocket,
    mut rx: mpsc::Receiver<Out>,
    shutdown: CancellationToken,
) {
    let mut ping = interval(PING_EVERY);
    ping.reset();
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                close(&mut sock, 1001, "server shutting down").await;
                return;
            }
            out = rx.recv() => match out {
                Some(Out::Text(t)) => {
                    if sock.send(Message::Text(t)).await.is_err() {
                        return;
                    }
                }
                Some(Out::Close(code, reason)) => {
                    close(&mut sock, code, reason).await;
                    return;
                }
                None => {
                    close(&mut sock, 1011, "internal error").await;
                    return;
                }
            },
            msg = sock.recv() => match msg {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => heard = Instant::now(),
            },
            _ = ping.tick() => {
                if heard.elapsed() > PONG_TIMEOUT {
                    close(&mut sock, 1001, "no pong").await;
                    return;
                }
                if sock.send(Message::Ping(Default::default())).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// `GET /projects/{project}/watch`: one project's events. Its path segment names the project
/// itself, not a scope.
pub async fn watch_project(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let obj = s.pool.get_ref(&Ref::<Project>::parse(&r)).await?;
    authed.authorize(Operation::Watch, ResourceKind::Project, Target::named(&obj))?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Project>(Some(obj.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}
