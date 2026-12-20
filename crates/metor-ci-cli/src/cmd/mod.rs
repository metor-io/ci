//! Command implementations, one module per noun, plus `version` and `config`.

mod access;
mod action;
mod annotate;
mod artifact;
mod auth;
mod context;
mod gate;
mod job;
mod meta;
mod oidc;
mod project;
mod queue;
pub mod runner;
mod spec;
mod watch;
mod webhook;

use chrono::Utc;
use futures_util::TryStreamExt;
use metor_ci_client::Api;
use metor_ci_types::Object;
use metor_ci_types::api::{NameAddressable, PageParams, Ref, Resource};

use crate::args::{Command, ConfigCmd, Paging};
use crate::ctx::{Ctx, Source};
use crate::error::Result;
use crate::output::VersionOut;
use crate::style::OK;

pub async fn run(ctx: &Ctx, cmd: Command) -> Result<u8> {
    match cmd {
        Command::Job(c) => job::run(ctx, c).await,
        Command::Queue(c) => queue::run(ctx, c).await,
        Command::Project(c) => project::run(ctx, c).await,
        Command::Webhook(c) => webhook::run(ctx, c).await,
        Command::Spec(c) => spec::run(ctx, c).await,
        Command::Meta(c) => meta::run(ctx, c).await,
        Command::Artifact(c) => artifact::run(ctx, c).await,
        Command::Annotate(a) => annotate::run(ctx, a).await,
        Command::Gate(c) => gate::run(ctx, c).await,
        Command::Action(c) => action::run(ctx, c).await,
        Command::Auth(c) => auth::run(ctx, c).await,
        Command::Oidc(c) => oidc::run(ctx, c).await,
        Command::IdentityProvider(c) => access::providers(ctx, c).await,
        Command::RoleBinding(c) => access::bindings(ctx, c).await,
        Command::Session(c) => access::sessions(ctx, c).await,
        Command::Config(c) => config(ctx, c),
        Command::Context(c) => context::run(ctx, c).await,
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

/// Resolves a resource reference to an id; digits are ids, anything else looks up the name.
pub(crate) async fn resolve_id<R: NameAddressable>(api: &Api<R>, r: &str) -> Result<R::Id> {
    Ok(match Ref::<R>::parse(r) {
        Ref::Id(id) => id,
        name => api.get(name).await?.id,
    })
}

/// Deletes each named object in `refs` after optional confirmation and prints the deletion line.
pub(crate) async fn delete_named<R: NameAddressable>(
    ctx: &Ctx,
    api: &Api<R>,
    refs: &[String],
    yes: bool,
    what: &str,
    prompt: impl Fn(&Object<R>) -> String,
) -> Result<u8> {
    for r in refs {
        let obj = api.get(Ref::<R>::parse(r)).await?;
        if !confirm(ctx, yes, &prompt(&obj))? {
            continue;
        }
        api.delete_if(&obj).await?;
        let pretty = format!(
            " {} deleted {what} {} (#{})",
            ctx.p.paint_out(OK, "✓"),
            obj.name,
            obj.id
        );
        ctx.p.object_line(&obj, pretty, obj.id)?;
    }
    Ok(0)
}

/// The objects a `list` command shows: every page with `--all`, else one page of `--limit`.
pub(crate) async fn list_page<R: Resource>(
    api: &Api<R>,
    filter: R::Filter,
    paging: &Paging,
) -> Result<Vec<Object<R>>> {
    let order = paging.order();
    if paging.all {
        return Ok(api.list_all(filter, order).try_collect().await?);
    }
    let page = PageParams {
        limit: paging.limit,
        after: None,
        order: Some(order),
    };
    Ok(api.list(&filter, &page).await?.items)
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
            let (url, url_src) = ctx.api_url();
            let (project, project_src) = ctx.project();
            // Only the last six characters of the token, which identify it without leaking it.
            let token = match ctx.token()? {
                Some((t, src)) => {
                    let tail = t
                        .char_indices()
                        .nth_back(5)
                        .map_or(t.as_str(), |(i, _)| &t[i..]);
                    (format!("…{tail}"), src)
                }
                None => ("-".into(), Source::Default),
            };
            let fmt = ctx
                .global
                .explicit_format(&ctx.cfg)
                .map_or("auto", |f| f.as_str());
            let (context, context_src) = ctx
                .context()
                .map_or(("-".to_owned(), Source::Default), |(name, _, src)| {
                    (name.to_owned(), src)
                });
            let (ca, ca_src) = ctx.ca_certs()?;
            let ca = match ca.as_slice() {
                [] => "system".to_owned(),
                [one] => metor_ci_client::tls::fingerprint(one),
                many => format!("{} CAs", many.len()),
            };
            for (k, v, s) in [
                ("context", context, context_src.as_str()),
                ("api_url", url.to_string(), url_src.as_str()),
                ("token", token.0, token.1.as_str()),
                ("ca", ca, ca_src.as_str()),
                ("project", project, project_src.as_str()),
                ("output", fmt.to_string(), ""),
            ] {
                ctx.p.line(format!("{k}\t{v}\t{s}"))?;
            }
        }
    }
    Ok(0)
}
