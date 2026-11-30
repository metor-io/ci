//! WebSocket watch endpoints (plan 03 §7.5) and the shared socket pump.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind};
use metor_ci_types::api::headers::WS_PROTOCOL;
use metor_ci_types::api::{
    IdentityProviderFilter, JobFilter, QueueFilter, Ref, Resource, RoleBindingFilter, RunnerFilter,
    WatchParams, WebhookFilter,
};
use metor_ci_types::{IdentityProvider, Job, Queue, RoleBinding, Runner, Webhook};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval};
use tokio_util::sync::CancellationToken;

use super::{ApiQuery, job_id};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::ObjectQueries;
use crate::error::Result;
use crate::hub::{Out, WatchFilter};
use crate::model;

/// The largest frame a client may send on a watch or tail socket.
const MAX_CLIENT_MESSAGE: usize = 64 << 10;
const PING_EVERY: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(90);

/// Upgrades to a socket that forwards `rx`. Selects [`WS_PROTOCOL`] when the client offered it;
/// a `bearer.*` entry is never selected (D67).
pub(super) fn upgrade(ws: WebSocketUpgrade, s: &AppState, rx: mpsc::Receiver<Out>) -> Response {
    let shutdown = s.shutdown.clone();
    ws.protocols([WS_PROTOCOL])
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |sock| pump(sock, rx, shutdown))
}

pub async fn watch_jobs(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(mut f): ApiQuery<JobFilter>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::Job, Target::default())?;
    f.meta = metor_ci_types::metadata::MetaFilter::from_query(raw.as_deref().unwrap_or(""));
    Job::check_watch_filter(&f)?;
    let sub = s.hub.subscribe(WatchFilter::jobs(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_job(
    State(s): State<AppState>,
    authed: Authed,
    Path(id): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let id = job_id(&id)?;
    authed.authorize(Operation::Watch, ResourceKind::Job, Target::object(id.0))?;
    s.db.get::<Job>(id).await?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Job>(Some(id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_runners(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<RunnerFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::Runner, Target::default())?;
    Runner::check_watch_filter(&f)?;
    let sub = s.hub.subscribe(WatchFilter::runners(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_runner(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let runner = model::runner::get(&s.db, &Ref::<Runner>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::Runner,
        Target::runner(&runner),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Runner>(Some(runner.id.0)), q.since)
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

pub async fn watch_queues(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<QueueFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::Queue, Target::default())?;
    let sub = s.hub.subscribe(WatchFilter::queues(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_queue(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let queue = s.db.get_ref(&Ref::<Queue>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::Queue,
        Target::object(queue.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Queue>(Some(queue.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_webhooks(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<WebhookFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::Webhook, Target::default())?;
    let sub = s.hub.subscribe(WatchFilter::webhooks(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_webhook(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let hook = s.db.get_ref(&Ref::<Webhook>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::Webhook,
        Target::object(hook.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<Webhook>(Some(hook.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_job_specs(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<metor_ci_types::api::JobSpecFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(Operation::Watch, ResourceKind::JobSpec, Target::default())?;
    let sub = s.hub.subscribe(WatchFilter::job_specs(&f), q.since).await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_job_spec(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    use metor_ci_types::spec::JobSpec;
    let spec = s.db.get_ref(&Ref::<JobSpec>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::JobSpec,
        Target::object(spec.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<JobSpec>(Some(spec.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_identity_providers(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<IdentityProviderFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(
        Operation::Watch,
        ResourceKind::IdentityProvider,
        Target::default(),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::identity_providers(&f), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_identity_provider(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let p = s.db.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::IdentityProvider,
        Target::object(p.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<IdentityProvider>(Some(p.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_role_bindings(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(q): ApiQuery<WatchParams>,
    ApiQuery(f): ApiQuery<RoleBindingFilter>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    authed.authorize(
        Operation::Watch,
        ResourceKind::RoleBinding,
        Target::default(),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::role_bindings(&f), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}

pub async fn watch_role_binding(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(q): ApiQuery<WatchParams>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let b = s.db.get_ref(&Ref::<RoleBinding>::parse(&r)).await?;
    authed.authorize(
        Operation::Watch,
        ResourceKind::RoleBinding,
        Target::object(b.id.0),
    )?;
    let sub = s
        .hub
        .subscribe(WatchFilter::all::<RoleBinding>(Some(b.id.0)), q.since)
        .await?;
    Ok(upgrade(ws, &s, sub.into_inner()))
}
