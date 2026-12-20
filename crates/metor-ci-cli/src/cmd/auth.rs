//! `auth` commands: local root/session key and token management, plus browser sign-in/sign-out.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use metor_ci_auth::{Delegation, KeyPair, MintSpec, Role, TokenInfo};
use metor_ci_types::GrantRole;

use crate::args::{AuthCmd, MaxRoleArg, RoleArg};
use crate::config::config_dir;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::input::read_source;
use crate::output::{DelegateOut, KeygenOut, MintOut, OidcKeygenOut, TokenOut};
use crate::style::{DIM, OK};

mod login;
mod trust;

pub async fn run(ctx: &Ctx, cmd: AuthCmd) -> Result<u8> {
    let p = &ctx.p;
    match cmd {
        AuthCmd::Login {
            provider,
            no_browser,
            trust_ca,
        } => return login::login(ctx, provider, no_browser, trust_ca).await,
        AuthCmd::Logout => return login::logout(ctx).await,
        AuthCmd::Keygen {
            out_dir,
            force,
            oidc: true,
            ..
        } => {
            let dir = out_dir.unwrap_or_else(config_dir);
            let key = metor_ci_auth::OidcKey::generate()?;
            let private_key_path = metor_ci_auth::write_oidc(&key, &dir, force)?;
            let hint = format!(
                "set [server.oidc] key_path = {:?}; the issuer is [server] public_url unless [server.oidc] issuer is set",
                private_key_path.display().to_string()
            );
            p.print(&OidcKeygenOut {
                private_key_path,
                kid: key.kid().to_owned(),
            })?;
            p.status(p.paint_err(DIM, hint));
        }
        AuthCmd::Keygen {
            out_dir,
            force,
            session,
            oidc: false,
        } => {
            let dir = out_dir.unwrap_or_else(config_dir);
            let kp = KeyPair::new();
            let write = if session {
                metor_ci_auth::write_session
            } else {
                metor_ci_auth::write_root
            };
            let (private_key_path, public_key_path) = write(&kp, &dir, force)?;
            let hint = if session {
                format!(
                    "next: metor-ci auth delegate --session-pub {:?} --max-role user > session.cert, \
                     then set [server].session_key_path and session_cert_path",
                    public_key_path.display().to_string()
                )
            } else {
                format!(
                    "set [server].root_public_key_path = {:?}; the server needs only the public key",
                    public_key_path.display().to_string()
                )
            };
            p.print(&KeygenOut {
                private_key_path,
                public_key_path,
                public_key: kp.public().to_string(),
            })?;
            p.status(p.paint_err(DIM, hint));
        }
        AuthCmd::Delegate {
            session_pub,
            max_role,
            ttl,
            private_key,
        } => {
            let key_path = private_key.unwrap_or_else(|| config_dir().join("root.key"));
            let root = KeyPair::from(&metor_ci_auth::load_private_key(&key_path)?);
            let session_key = metor_ci_auth::load_public_key(&session_pub)?;
            let max_role = match max_role {
                MaxRoleArg::Admin => GrantRole::Admin,
                MaxRoleArg::User => GrantRole::User,
            };
            let delegation = Delegation::new(session_key, max_role, SystemTime::now(), ttl)?;
            p.print(&DelegateOut {
                certificate: delegation.issue(&root)?,
                session_key: session_key.to_string(),
                max_role: max_role.as_str(),
                expires_at: DateTime::<Utc>::from(delegation.expires_at),
            })?;
            p.status(p.paint_err(
                DIM,
                "save it next to session.key and set [server].session_cert_path",
            ));
        }
        AuthCmd::Mint {
            role,
            runner_name,
            ttl,
            private_key,
        } => {
            let key_path = private_key.unwrap_or_else(|| config_dir().join("root.key"));
            let root = KeyPair::from(&metor_ci_auth::load_private_key(&key_path)?);
            let role = match role {
                RoleArg::Admin => Role::Admin,
                RoleArg::Runner => Role::Runner,
                RoleArg::User => Role::User,
            };
            let now = SystemTime::now();
            let spec = MintSpec {
                role,
                runner_name: runner_name.clone(),
                ttl,
            };
            let token = spec.mint(&root, now)?;
            p.print(&MintOut {
                token,
                role: role.as_str(),
                runner_name,
                expires_at: ttl
                    .and_then(|t| now.checked_add(t))
                    .map(DateTime::<Utc>::from),
            })?;
            p.status(p.paint_err(DIM, "pipe to: metor-ci auth save-token -"));
        }
        AuthCmd::Inspect { token, public_key } => {
            let token = match token {
                Some(t) => read_token_arg(&t)?,
                None => ctx
                    .token()?
                    .map(|(t, _)| t)
                    .ok_or_else(|| {
                        CliError::Usage(
                            "no token configured; pass a token argument or - for stdin".into(),
                        )
                    })?,
            };
            let (info, verified) = match &public_key {
                Some(k) => (
                    TokenInfo::inspect_verified(&token, &metor_ci_auth::load_public_key(k)?)?,
                    true,
                ),
                None => (TokenInfo::inspect(&token)?, false),
            };
            p.print(&TokenOut {
                role: info.role.map(Role::as_str),
                runner_name: info.runner_name,
                session: info.session.map(|s| (s.id, s.provider, s.subject)),
                rights: info.rights,
                delegation: info.delegation,
                job_scope: info.job_scope,
                expires_at: info.expires_at.map(DateTime::<Utc>::from),
                blocks: info.blocks,
                verified,
            })?;
        }
        AuthCmd::SaveToken { token, trust_ca } => {
            let token = read_token_arg(token.as_deref().unwrap_or("-"))?;
            TokenInfo::inspect(&token)?;
            let (name, mut context) = ctx.login_target()?;
            trust::ensure(ctx, &mut context, trust_ca.as_deref()).await?;
            context.token = Some(token);
            context.token_path = None;
            let path = ctx.save_context(&name, &context)?;
            login::warn_overridden(ctx);
            p.status(format!(
                " {} saved token to context {name} in {}",
                p.paint_err(OK, "✓"),
                path.display()
            ));
        }
    }
    Ok(0)
}

/// A token argument: the text itself, or stdin for `-`, trimmed.
fn read_token_arg(t: &str) -> Result<String> {
    let t = if t == "-" {
        read_source("-")?
    } else {
        t.into()
    };
    Ok(t.trim().to_string())
}
