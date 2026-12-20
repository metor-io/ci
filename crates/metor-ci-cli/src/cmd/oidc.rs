//! `oidc` commands (plan 23): a job's ID tokens, from inside its tasks, and the issuer's keys.

use std::path::{Path, PathBuf};

use metor_ci_types::api::CreateIdToken;
use metor_ci_types::id_token::{Jwks, OidcDiscovery};
use metor_ci_types::{JobId, TaskKey};

use crate::args::OidcCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{IdTokenOut, IdTokenRecords, JwksOut, OidcExportOut};

/// The environment variable naming the task a process runs in.
const ENV_TASK_KEY: &str = "METOR_CI_TASK_KEY";

pub async fn run(ctx: &Ctx, cmd: OidcCmd) -> Result<u8> {
    match cmd {
        OidcCmd::Token { audience, lifetime } => {
            let job = ctx.ambient_job().ok_or_else(|| {
                CliError::Usage(
                    "ID tokens can only be requested inside a running task using its METOR_CI_TOKEN"
                        .into(),
                )
            })?;
            let lifetime_secs = lifetime
                .map(|d| u32::try_from(d.as_secs()))
                .transpose()
                .map_err(|_| CliError::Usage("--lifetime is too long".into()))?;
            let req = CreateIdToken {
                audience,
                lifetime_secs,
                task: std::env::var(ENV_TASK_KEY)
                    .ok()
                    .and_then(|k| TaskKey::new(&k).ok()),
            };
            let issued = ctx.client()?.jobs().id_token(job, &req).await?;
            let (_, claims) = metor_ci_auth::decode_id_token(&issued.token)?;
            ctx.p.print(&IdTokenOut {
                token: issued.token,
                jti: issued.jti,
                expires_at: issued.expires_at,
                claims,
            })?;
        }
        OidcCmd::List { job } => {
            let job = match job {
                Some(id) => JobId(id),
                None => ctx.ambient_job().ok_or_else(|| {
                    CliError::Usage("specify a job with --job, or run inside a task".into())
                })?,
            };
            let list = ctx.client()?.jobs().id_tokens(job).await?;
            ctx.p.print(&IdTokenRecords {
                items: list.items,
                section: false,
            })?;
        }
        OidcCmd::Jwks { keys } => {
            let jwks = match load_jwks(&keys)? {
                Some(jwks) => jwks,
                None => ctx.anonymous_client()?.jwks().await?,
            };
            ctx.p.print(&JwksOut(jwks))?;
        }
        OidcCmd::Export { out, issuer, keys } => {
            let issuer = match issuer {
                Some(url) if url.starts_with("https://") || url.starts_with("http://") => url,
                Some(_) => {
                    return Err(CliError::Usage(
                        "--issuer must start with https:// or http://".into(),
                    ));
                }
                None => ctx.anonymous_client()?.openid_configuration().await?.issuer,
            };
            let jwks = match load_jwks(&keys)? {
                Some(jwks) => jwks,
                None => ctx.anonymous_client()?.jwks().await?,
            };
            let discovery = OidcDiscovery::new(&issuer);
            let files = vec![
                write_json(
                    &out,
                    metor_ci_types::api::routes::OPENID_CONFIGURATION,
                    &discovery,
                )?,
                write_json(&out, metor_ci_types::api::routes::JWKS, &jwks)?,
            ];
            ctx.p.print(&OidcExportOut {
                issuer: discovery.issuer,
                kids: jwks.keys.into_iter().map(|k| k.kid).collect(),
                files,
            })?;
        }
    }
    Ok(0)
}

/// The key set of `keys`, the current key first, or `None` when there are none, to ask the
/// server instead.
fn load_jwks(keys: &[PathBuf]) -> Result<Option<Jwks>> {
    let Some((current, previous)) = keys.split_first() else {
        return Ok(None);
    };
    let keys = metor_ci_auth::OidcKeys {
        current: metor_ci_auth::OidcKey::load(current)?,
        previous: previous
            .iter()
            .map(metor_ci_auth::OidcKey::load)
            .collect::<std::result::Result<_, _>>()?,
    };
    Ok(Some(keys.jwks()))
}

/// Writes `value` as JSON at `route`, such as `/.well-known/jwks`, under `dir`.
fn write_json(dir: &Path, route: &str, value: &impl serde::Serialize) -> Result<PathBuf> {
    let path = dir.join(route.trim_start_matches('/'));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut json = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    json.push(b'\n');
    std::fs::write(&path, json)?;
    Ok(path)
}
