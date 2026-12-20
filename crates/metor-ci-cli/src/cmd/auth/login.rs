//! `auth login` and `auth logout`: sign in through the browser with a loopback redirect, and
//! keep the session token in a context (D197).

use std::collections::HashMap;
use std::time::Duration;

use metor_ci_types::api::{ApiError, CallerInfo};
use metor_ci_types::codes::Code;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::trust;
use crate::ctx::{Ctx, Source};
use crate::error::{CliError, Result};
use crate::style::{ACCENT, DIM, OK};

/// How long the browser has to finish signing in.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// The largest request the loopback listener reads.
const MAX_REQUEST: usize = 64 * 1024;

/// Maximum time spent reading a single loopback HTTP request (prevents browser preconnect stalls).
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Renders the loopback landing page with a per-invocation CSRF nonce embedded in the POST header.
fn done_page(nonce: &str) -> String {
    format!(
        r#"<!doctype html><meta charset=utf-8><title>metor-ci</title>
<body style="font-family:sans-serif;margin:3em"><p id=m>Completing sign-in</p><script>
const h = location.hash.slice(1);
history.replaceState(null, "", location.pathname);
fetch("/result", {{method: "POST", headers: {{"x-metor-nonce": "{nonce}"}}, body: h}}).then(() => {{
  const p = new URLSearchParams(h);
  document.getElementById("m").textContent = p.has("token")
    ? "Signed in. You can close this tab and return to the terminal."
    : "Sign-in failed: " + (p.get("message") || p.get("error"));
}});
</script>"#
    )
}

pub async fn login(
    ctx: &Ctx,
    provider: Option<String>,
    no_browser: bool,
    trust_ca: Option<String>,
) -> Result<u8> {
    let p = &ctx.p;
    let (context_name, mut context) = ctx.login_target()?;
    let ca = trust::ensure(ctx, &mut context, trust_ca.as_deref()).await?;
    let client = Ctx::client_for(&context.api_url, ca.clone(), None)?;
    let offer = client.auth_providers().await?;
    if !offer.sign_in {
        return Err(CliError::Usage(
            "interactive sign-in is not enabled on this server; save a token with `metor-ci auth save-token`".into(),
        ));
    }
    let name = match (provider, offer.providers.as_slice()) {
        (Some(name), _) => name,
        (None, []) => {
            return Err(CliError::Usage(
                "no identity providers are configured on this server".into(),
            ));
        }
        (None, [one]) => one.name.clone(),
        (None, many) if ctx.interactive() => {
            let mut select = cliclack::select("Sign in with");
            for b in many {
                select = select.item(b.name.clone(), &b.display_name, &b.kind);
            }
            select.interact()?
        }
        (None, many) => {
            let names: Vec<&str> = many.iter().map(|b| b.name.as_str()).collect();
            return Err(CliError::Usage(format!(
                "specify a provider: {}",
                names.join(", ")
            )));
        }
    };

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let origin = format!("http://127.0.0.1:{port}");
    let url = client.login_url(&name, &format!("{origin}/done"));
    // Always on stderr, whatever the output format: without it there is no way to sign in.
    eprintln!(
        "{} open this URL to sign in:\n  {url}",
        p.paint_err(ACCENT, "→")
    );
    if !no_browser && let Err(e) = open_browser(&url) {
        p.warn(format!(
            "could not open browser ({e}); open the URL manually"
        ));
    }
    let pairs = tokio::time::timeout(LOGIN_TIMEOUT, receive(&listener, &nonce, &origin))
        .await
        .map_err(|_| CliError::LoginTimeout)??;
    let Some(token) = pairs.get("token") else {
        return Err(refused(&pairs));
    };

    // Verify the token before saving it over the context's.
    let me = Ctx::client_for(&context.api_url, ca, Some(token.clone()))?
        .info()
        .await?;
    context.token = Some(token.clone());
    context.token_path = None;
    let path = ctx.save_context(&context_name, &context)?;
    let who = match &me.caller {
        CallerInfo::Session { name, provider, .. } => format!("{name} with {provider}"),
        _ => "a non-session token".into(),
    };
    let expires = me
        .token_expires_at
        .map(|t| format!("; expires {}", crate::style::ts(t)))
        .unwrap_or_default();
    let pretty = format!(" {} signed in as {who}{expires}", p.paint_out(OK, "✓"));
    p.object_line(&me.caller, pretty, &who)?;
    warn_overridden(ctx);
    p.status(p.paint_err(
        DIM,
        format!("saved to context {context_name} in {}", path.display()),
    ));
    Ok(0)
}

/// Warns when a token from a flag or the environment will win over the one just saved.
pub(super) fn warn_overridden(ctx: &Ctx) {
    if let Ok(Some((_, src @ (Source::Flag | Source::Env)))) = ctx.token() {
        ctx.p.warn(format!(
            "a token from {} overrides the saved context token; unset it to use the context",
            src.as_str()
        ));
    }
}

pub async fn logout(ctx: &Ctx) -> Result<u8> {
    let p = &ctx.p;
    let (name, mut context) = match ctx.context() {
        Some((name, context, _)) if context.token.is_some() => (name.to_owned(), context.clone()),
        _ => {
            return Err(CliError::Usage(
                "not signed in (active context has no token)".into(),
            ));
        }
    };
    let client = Ctx::client_for(&context.api_url, context.ca_certs()?, context.token.clone())?;
    // An ended session is already signed out.
    match client.sign_out().await {
        Ok(()) => {}
        Err(metor_ci_client::Error::Api { status: 401, .. }) => {}
        Err(e) => return Err(e.into()),
    }
    context.token = None;
    ctx.save_context(&name, &context)?;
    p.status(format!(" {} signed out of {name}", p.paint_err(OK, "✓")));
    Ok(0)
}

/// The server's refusal, carried in the fragment, as the error it would have answered.
fn refused(pairs: &HashMap<String, String>) -> CliError {
    let code = pairs
        .get("error")
        .and_then(|c| Code::parse(c))
        .unwrap_or(Code::LoginFailed);
    let message = pairs
        .get("message")
        .cloned()
        .unwrap_or_else(|| "sign-in failed".into());
    CliError::Client(metor_ci_client::Error::Api {
        status: code.http_status_opt().unwrap_or(401),
        error: ApiError::new(code, message),
    })
}

/// Serves the loopback redirect until the page posts the outcome back.
async fn receive(
    listener: &TcpListener,
    nonce: &str,
    expected_origin: &str,
) -> Result<HashMap<String, String>> {
    let page = done_page(nonce);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<HashMap<String, String>>(1);
    loop {
        tokio::select! {
            Some(pairs) = rx.recv() => return Ok(pairs),
            accepted = listener.accept() => {
                let (mut conn, _) = accepted?;
                let page = page.clone();
                let nonce = nonce.to_owned();
                let origin = expected_origin.to_owned();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(Ok((head, body))) =
                        tokio::time::timeout(READ_TIMEOUT, read_request(&mut conn)).await
                    else {
                        return;
                    };
                    let line = head.lines().next().unwrap_or_default();
                    if line.starts_with("GET /done") {
                        respond(&mut conn, "200 OK", "text/html; charset=utf-8", &page).await;
                    } else if line.starts_with("POST /result") {
                        let req_nonce = header_value(&head, "x-metor-nonce");
                        let req_origin = header_value(&head, "origin");
                        if req_nonce != Some(nonce.as_str())
                            || req_origin.is_some_and(|o| o != origin)
                        {
                            respond(&mut conn, "403 Forbidden", "text/plain", "forbidden").await;
                            return;
                        }
                        respond(&mut conn, "204 No Content", "text/plain", "").await;
                        let pairs: HashMap<String, String> =
                            url::form_urlencoded::parse(&body).into_owned().collect();
                        if pairs.contains_key("token") || pairs.contains_key("error") {
                            let _ = tx.send(pairs).await;
                        }
                    } else {
                        respond(&mut conn, "404 Not Found", "text/plain", "not found").await;
                    }
                });
            }
        }
    }
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// The request head and raw body bytes, read to `Content-Length`.
async fn read_request(conn: &mut TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = conn.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_REQUEST {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).into_owned();
            let len = header_value(&head, "content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let body_start = sep + 4;
            if len > MAX_REQUEST || body_start.saturating_add(len) > MAX_REQUEST {
                return Err(std::io::Error::other("request too large"));
            }
            if buf.len() >= body_start + len {
                return Ok((head, buf[body_start..body_start + len].to_vec()));
            }
        }
    }
    Err(std::io::Error::other("incomplete request"))
}

async fn respond(conn: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
         cache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = conn.write_all(msg.as_bytes()).await;
    let _ = conn.shutdown().await;
}

/// Opens `url` in the default browser.
fn open_browser(url: &str) -> std::io::Result<()> {
    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}
