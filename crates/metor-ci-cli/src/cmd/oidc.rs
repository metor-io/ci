//! `oidc` commands (plan 23): a job's ID tokens, from inside its tasks, and the issuer's keys.

use metor_ci_types::api::CreateIdToken;
use metor_ci_types::{JobId, TaskKey};

use crate::args::OidcCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{IdTokenOut, IdTokenRecords, JwksOut};

/// The environment variable naming the task a process runs in.
const ENV_TASK_KEY: &str = "METOR_CI_TASK_KEY";

pub async fn run(ctx: &Ctx, cmd: OidcCmd) -> Result<u8> {
    match cmd {
        OidcCmd::Token { audience, lifetime } => {
            let job = ctx.ambient_job().ok_or_else(|| {
                CliError::Usage(
                    "ID tokens are for jobs: run this inside a task, with its METOR_CI_TOKEN"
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
                    CliError::Usage("name a job with --job, or run inside a task".into())
                })?,
            };
            let list = ctx.client()?.jobs().id_tokens(job).await?;
            ctx.p.print(&IdTokenRecords {
                items: list.items,
                section: false,
            })?;
        }
        OidcCmd::Jwks { keys } => {
            let jwks = match keys.split_first() {
                Some((current, previous)) => metor_ci_auth::OidcKeys {
                    current: metor_ci_auth::OidcKey::load(current)?,
                    previous: previous
                        .iter()
                        .map(metor_ci_auth::OidcKey::load)
                        .collect::<std::result::Result<_, _>>()?,
                }
                .jwks(),
                None => ctx.anonymous_client()?.jwks().await?,
            };
            ctx.p.print(&JwksOut(jwks))?;
        }
    }
    Ok(0)
}
