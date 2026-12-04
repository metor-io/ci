//! `context`: list, switch, show and remove the servers the CLI knows (D195, D199).

use metor_ci_auth::TokenInfo;

use crate::args::ContextCmd;
use crate::config::{ConfigEdit, ContextConfig, expand_tilde};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{ContextList, ContextOut};
use crate::style::OK;

pub async fn run(ctx: &Ctx, cmd: ContextCmd) -> Result<u8> {
    let p = &ctx.p;
    let current = ctx.cfg.context.as_deref();
    let get = |name: &str| {
        ctx.cfg
            .contexts
            .get(name)
            .ok_or_else(|| crate::config::ConfigError::ContextNotFound(name.to_owned()))
    };
    match cmd {
        ContextCmd::List => {
            let list = ctx
                .cfg
                .contexts
                .iter()
                .map(|(name, c)| out(name, c, current == Some(name.as_str())))
                .collect();
            p.print(&ContextList(list))?;
        }
        ContextCmd::Use { name } => {
            get(&name)?;
            let mut edit = ConfigEdit::open(&ctx.write_path())?;
            edit.set_current(&name);
            edit.save()?;
            p.status(format!(" {} using {name}", p.paint_err(OK, "✓")));
        }
        ContextCmd::Show { name } => {
            let name = match name.as_deref().or(current) {
                Some(name) => name.to_owned(),
                None => return Err(CliError::Usage("no current context; name one".into())),
            };
            let context = get(&name)?;
            p.print(&out(&name, context, current == Some(name.as_str())))?;
        }
        ContextCmd::Remove { name, sign_out } => {
            let context = get(&name)?.clone();
            if sign_out && context.token.is_some() {
                let client = Ctx::client_for(
                    &context.api_url,
                    context.ca_certs()?,
                    context.token.clone(),
                )?;
                // An ended session is already signed out.
                match client.sign_out().await {
                    Ok(()) | Err(metor_ci_client::Error::Api { status: 401, .. }) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let mut edit = ConfigEdit::open(&ctx.write_path())?;
            edit.remove_context(&name);
            edit.save()?;
            p.status(format!(" {} removed {name}", p.paint_err(OK, "✓")));
        }
    }
    Ok(0)
}

/// `context` as listed: the token described, never shown.
fn out(name: &str, context: &ContextConfig, current: bool) -> ContextOut {
    let token = match (&context.token, &context.token_path) {
        (Some(t), _) => Some(describe_token(t)),
        (None, Some(path)) => Some(format!("file {}", expand_tilde(path).display())),
        (None, None) => None,
    };
    let ca = match (&context.ca_fingerprint, &context.ca_cert_pem, &context.ca_cert) {
        (Some(f), _, _) => Some(f.clone()),
        (None, Some(_), _) => Some("inline PEM".into()),
        (None, None, Some(path)) => Some(format!("file {}", path.display())),
        (None, None, None) => None,
    };
    ContextOut {
        name: name.to_owned(),
        current,
        api_url: context.api_url.to_string(),
        project: context.project.clone(),
        token,
        ca,
    }
}

/// A token's kind and expiry, such as `session (github), expires 2026-12-05 10:00`.
fn describe_token(token: &str) -> String {
    let Ok(info) = TokenInfo::inspect(token) else {
        return "unreadable token".into();
    };
    let kind = match (&info.session, info.role) {
        (Some(s), _) => format!("session ({})", s.provider),
        (None, Some(role)) => format!("{} token", role.as_str()),
        (None, None) => "token".into(),
    };
    match info.expires_at {
        Some(at) => format!(
            "{kind}, expires {}",
            crate::style::ts(chrono::DateTime::<chrono::Utc>::from(at))
        ),
        None => kind,
    }
}
