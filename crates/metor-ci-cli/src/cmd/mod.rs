mod auth;
mod job;
pub mod runner;
mod watch;

use chrono::Utc;

use crate::args::{Command, ConfigCmd};
use crate::ctx::{Ctx, Source};
use crate::error::Result;
use crate::output::VersionOut;

pub async fn run(ctx: &Ctx, cmd: Command) -> Result<u8> {
    match cmd {
        Command::Job(c) => job::run(ctx, c).await,
        Command::Auth(c) => auth::run(ctx, c),
        Command::Config(c) => config(ctx, c),
        Command::Version => version(ctx).await,
    }
}

/// Asks for confirmation when interactive; non-interactive runs proceed.
pub(crate) fn confirm(ctx: &Ctx, yes: bool, prompt: &str) -> Result<bool> {
    if yes || !ctx.interactive() {
        return Ok(true);
    }
    Ok(cliclack::confirm(prompt).initial_value(false).interact()?)
}

async fn version(ctx: &Ctx) -> Result<u8> {
    let client = ctx.client()?;
    let sp = ctx.p.spinner("contacting server");
    let info = client.info().await;
    drop(sp);
    let mut out = VersionOut {
        client_version: env!("CARGO_PKG_VERSION").into(),
        server: None,
        skew_secs: None,
    };
    match info {
        Ok(i) => {
            if i.api_version != metor_ci_types::api::API_VERSION {
                ctx.p.warn(format!(
                    "server speaks api v{}, this client v{}",
                    i.api_version,
                    metor_ci_types::api::API_VERSION
                ));
            }
            out.skew_secs = Some((i.now - Utc::now()).num_milliseconds() as f64 / 1000.0);
            out.server = Some(i);
        }
        Err(e) => ctx.p.warn(format!("server unreachable: {e}")),
    }
    ctx.p.print(&out)?;
    Ok(0)
}

fn config(ctx: &Ctx, c: ConfigCmd) -> Result<u8> {
    match c {
        ConfigCmd::Path => {
            let path = ctx
                .config_path
                .clone()
                .unwrap_or_else(|| crate::config::config_dir().join("config.toml"));
            let exists = if path.is_file() { "exists" } else { "missing" };
            ctx.p.line(format!("{}\t{exists}", path.display()))?;
        }
        ConfigCmd::Show => {
            let (url, url_src) = ctx.api_url()?;
            let (tpath, tpath_src) = ctx.token_path();
            let token = match ctx.token()? {
                Some((t, src)) => {
                    let tail: String = t
                        .chars()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    (format!("…{tail}"), src)
                }
                None => ("-".into(), Source::Default),
            };
            let fmt = ctx
                .global
                .explicit_format(&ctx.cfg)
                .map_or("auto".into(), |f| format!("{f:?}").to_lowercase());
            for (k, v, s) in [
                ("api_url", url.to_string(), url_src.as_str()),
                (
                    "token_path",
                    tpath.display().to_string(),
                    tpath_src.as_str(),
                ),
                ("token", token.0, token.1.as_str()),
                ("output", fmt, ""),
            ] {
                ctx.p.line(format!("{k}\t{v}\t{s}"))?;
            }
        }
    }
    Ok(0)
}
