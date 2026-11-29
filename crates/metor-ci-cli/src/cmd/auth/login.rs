//! `auth login` and `auth logout` (plan 10 §6, D112): sign in through the browser with a
//! loopback redirect, and keep the session token in the state directory.

use std::collections::HashMap;
use std::time::Duration;

use metor_ci_client::Client;
use metor_ci_types::api::{ApiError, CallerInfo};
use metor_ci_types::codes::Code;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::write_secret;
use crate::config::session_token_path;
use crate::ctx::{Ctx, Source};
use crate::error::{CliError, Result};
use crate::style::{ACCENT, DIM, OK};

/// How long the browser has to finish signing in.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// The largest request the loopback listener reads.
const MAX_REQUEST: usize = 64 * 1024;

/// The page the server redirects the browser to. The token is in the fragment, which only the
/// page can read; it posts it back to the listener and clears it from the address bar.
const DONE_PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>metor-ci</title>
<body style="font-family:sans-serif;margin:3em"><p id=m>Finishing sign-in…</p><script>
const h = location.hash.slice(1);
history.replaceState(null, "", location.pathname);
fetch("/result", {method: "POST", body: h}).then(() => {
  const p = new URLSearchParams(h);
  document.getElementById("m").textContent = p.has("token")
    ? "Signed in. You can close this tab and go back to the terminal."
    : "Sign-in failed: " + (p.get("message") || p.get("error"));
});
</script>"#;

pub async fn login(ctx: &Ctx, provider: Option<String>, no_browser: bool) -> Result<u8> {
    let p = &ctx.p;
    let client = ctx.anonymous_client()?;
    let offer = client.auth_providers().await?;
    if !offer.sign_in {
        return Err(CliError::Usage(
            "this server has no sign-in set up; use a minted token (auth save-token)".into(),
        ));
    }
    let name = match (provider, offer.providers.as_slice()) {
        (Some(name), _) => name,
        (None, []) => {
            return Err(CliError::Usage(
                "the server offers no identity providers".into(),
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
                "pick a provider: {}",
                names.join(", ")
            )));
        }
    };

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let url = client.login_url(&name, &format!("http://127.0.0.1:{port}/done"));
    // Always on stderr, whatever the output format: without it there is no way to sign in.
    eprintln!(
        "{} open this URL to sign in:\n  {url}",
        p.paint_err(ACCENT, "→")
    );
    if !no_browser && let Err(e) = open_browser(&url) {
        p.warn(format!(
            "couldn't open a browser ({e}); open the URL yourself"
        ));
    }
    let pairs = tokio::time::timeout(LOGIN_TIMEOUT, receive(&listener))
        .await
        .map_err(|_| CliError::LoginTimeout)??;
    let Some(token) = pairs.get("token") else {
        return Err(refused(&pairs));
    };

    let path = session_token_path();
    write_secret(&path, token)?;
    let me = Client::builder(ctx.api_url().0.as_str())
        .token(token.clone())
        .build()?
        .info()
        .await?;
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
    if let Ok(Some((_, src))) = ctx.token()
        && src != Source::Session
    {
        p.warn(format!(
            "a token from {} takes precedence over this session; unset it to use the session",
            src.as_str()
        ));
    }
    p.status(p.paint_err(DIM, format!("saved to {}", path.display())));
    Ok(0)
}

pub async fn logout(ctx: &Ctx) -> Result<u8> {
    let p = &ctx.p;
    let path = session_token_path();
    let token = match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return Err(CliError::Usage("not signed in (no session token)".into())),
    };
    let client = Client::builder(ctx.api_url().0.as_str())
        .token(token)
        .build()?;
    // An ended session is already signed out.
    match client.sign_out().await {
        Ok(()) => {}
        Err(metor_ci_client::Error::Api { status: 401, .. }) => {}
        Err(e) => return Err(e.into()),
    }
    std::fs::remove_file(&path)?;
    p.status(format!(" {} signed out", p.paint_err(OK, "✓")));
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
async fn receive(listener: &TcpListener) -> Result<HashMap<String, String>> {
    loop {
        let (mut conn, _) = listener.accept().await?;
        let Ok((head, body)) = read_request(&mut conn).await else {
            continue;
        };
        let line = head.lines().next().unwrap_or_default();
        if line.starts_with("GET /done") {
            respond(&mut conn, "200 OK", "text/html; charset=utf-8", DONE_PAGE).await;
        } else if line.starts_with("POST /result") {
            respond(&mut conn, "204 No Content", "text/plain", "").await;
            let pairs: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            if pairs.contains_key("token") || pairs.contains_key("error") {
                return Ok(pairs);
            }
        } else {
            respond(&mut conn, "404 Not Found", "text/plain", "not found").await;
        }
    }
}

/// The request head and body, the body read to its `Content-Length`.
async fn read_request(conn: &mut TcpStream) -> std::io::Result<(String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = conn.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_REQUEST {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if body.len() >= len {
                return Ok((head.to_string(), body[..len].to_string()));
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
