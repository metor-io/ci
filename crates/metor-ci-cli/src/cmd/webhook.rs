//! `webhook` commands.

use std::collections::BTreeMap;
use std::io::Read;

use chrono::Utc;
use hmac::{Hmac, Mac};
use metor_ci_client::{Client, Mutate};
use metor_ci_types::api::{CreateWebhook, PageParams, Ref, WebhookFilter};
use metor_ci_types::template::{DeliveryInfo, HookContext, HookInfo};
use metor_ci_types::validate::validate_webhook_create;
use metor_ci_types::webhook::Scheme;
use metor_ci_types::{DeliveryId, Object, Verify, Webhook, WebhookId};
use sha2::Sha256;

use super::{list_page, watch};
use crate::args::{SecretCmd, WebhookCmd};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::input::{self, parse_kv};
use crate::output::HookRun;
use crate::output::{
    DeliveryListOut, DeliveryView, HookPreview, HookSent, WebhookList, WebhookView,
};
use crate::style::OK;

pub async fn run(ctx: &Ctx, cmd: WebhookCmd) -> Result<u8> {
    match cmd {
        WebhookCmd::List { name, paging } => {
            let client = ctx.client()?;
            let sp = ctx.p.spinner("listing webhooks");
            let hooks = list_page(
                &ctx.in_project(&client).webhooks(),
                WebhookFilter {
                    name,
                    ..WebhookFilter::default()
                },
                &paging,
            )
            .await?;
            drop(sp);
            ctx.p.print(&WebhookList(hooks))?;
            Ok(0)
        }
        WebhookCmd::Get { webhook } => {
            let client = ctx.client()?;
            let hook = ctx
                .in_project(&client)
                .webhooks()
                .get(Ref::parse(&webhook))
                .await?;
            show(ctx, &client, hook)
        }
        WebhookCmd::Create { file, format } => {
            let body: CreateWebhook = input::parse_doc(&file, input::read_source(&file)?, format)?;
            check_local(ctx, &body)?;
            let client = ctx.client()?;
            let hook = ctx.in_project(&client).webhooks().create(&body).await?;
            show(ctx, &client, hook)
        }
        WebhookCmd::Update {
            webhook,
            file,
            format,
        } => update(ctx, &webhook, &file, format).await,
        WebhookCmd::Delete { webhooks, yes } => delete(ctx, &webhooks, yes).await,
        WebhookCmd::Secret(SecretCmd::Set {
            webhook,
            generate,
            stdin,
        }) => set_secret(ctx, &webhook, generate, stdin).await,
        WebhookCmd::Secret(SecretCmd::Clear { webhook }) => {
            let client = ctx.client()?;
            let hook = ctx
                .in_project(&client)
                .webhooks()
                .clear_secret(Ref::parse(&webhook))
                .await?;
            show(ctx, &client, hook)
        }
        WebhookCmd::Deliveries { webhook, limit } => {
            let page = PageParams {
                limit,
                ..Default::default()
            };
            let list = ctx
                .in_project(&ctx.client()?)
                .webhooks()
                .deliveries(Ref::parse(&webhook), &page)
                .await?;
            ctx.p.print(&DeliveryListOut(list.items))?;
            Ok(0)
        }
        WebhookCmd::Delivery { webhook, id, body } => {
            let d = ctx
                .in_project(&ctx.client()?)
                .webhooks()
                .delivery(Ref::parse(&webhook), id)
                .await?;
            if body {
                match &d.body {
                    Some(b) => println!("{b}"),
                    None => ctx.p.warn("delivery body was not stored"),
                }
                return Ok(0);
            }
            ctx.p.print(&DeliveryView(d))?;
            Ok(0)
        }
        WebhookCmd::Test {
            webhook,
            file,
            headers,
            query,
            send,
            secret,
        } => {
            test(
                ctx,
                &webhook,
                &file,
                &headers,
                &query,
                send,
                secret.as_deref(),
            )
            .await
        }
        WebhookCmd::Watch { webhook, since } => watch::webhooks(ctx, webhook, since).await,
    }
}

fn show(ctx: &Ctx, client: &Client, hook: Object<Webhook>) -> Result<u8> {
    let url = client.hook_url(&ctx.project().0, &hook.name);
    ctx.p.print(&WebhookView { hook, url })?;
    Ok(0)
}

/// The server's checks, run locally, plus warnings about webhooks anyone can trigger and
/// commands that interpolate without quoting.
fn check_local(ctx: &Ctx, body: &CreateWebhook) -> Result<()> {
    let (name, hook) = body.clone().into_parts();
    validate_webhook_create(&name, &hook)?;
    if hook.verify == Verify::None {
        ctx.p.warn(
            "verification is disabled; anyone with the URL can trigger this webhook",
        );
    }
    for expr in [&hook.when, &hook.args].into_iter().flatten() {
        metor_ci_starlark::check_expr(expr)?;
    }
    Ok(())
}

async fn update(
    ctx: &Ctx,
    webhook: &str,
    file: &str,
    format: Option<crate::args::FileFormat>,
) -> Result<u8> {
    let body: CreateWebhook = input::parse_doc(file, input::read_source(file)?, format)?;
    check_local(ctx, &body)?;
    let client = ctx.client()?;
    let current = ctx
        .in_project(&client)
        .webhooks()
        .get(Ref::parse(webhook))
        .await?;
    if body.name != current.name {
        return Err(CliError::Usage(format!(
            "file specifies webhook {:?}, expected {:?}; webhook names cannot be changed",
            body.name, current.name
        )));
    }
    let (_, spec) = body.into_parts();
    let hook = ctx
        .in_project(&client)
        .webhooks()
        .retry_on_conflict_from(current, |h| {
            let next = Webhook {
                secret_set_at: h.spec.secret_set_at,
                ..spec.clone()
            };
            if next == h.spec {
                return Ok(Mutate::Skip);
            }
            h.spec = next;
            Ok(Mutate::Write)
        })
        .await?;
    show(ctx, &client, hook)
}

async fn delete(ctx: &Ctx, refs: &[String], yes: bool) -> Result<u8> {
    let client = ctx.client()?;
    super::delete_named(
        ctx,
        &ctx.in_project(&client).webhooks(),
        refs,
        yes,
        "webhook",
        |h| {
            format!(
                "Delete webhook {} (#{}) along with its secret and delivery history?",
                h.name, h.id
            )
        },
    )
    .await
}

async fn set_secret(ctx: &Ctx, webhook: &str, generate: bool, stdin: bool) -> Result<u8> {
    let secret = if generate {
        hex::encode(rand::random::<[u8; 32]>())
    } else if stdin {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s.trim_end_matches(['\r', '\n']).to_string()
    } else if ctx.interactive() {
        cliclack::password("Webhook secret").mask('•').interact()?
    } else {
        return Err(CliError::Usage(
            "pass --generate or --stdin in non-interactive mode".into(),
        ));
    };
    let client = ctx.client()?;
    let hook = ctx
        .in_project(&client)
        .webhooks()
        .set_secret(Ref::parse(webhook), &secret)
        .await?;
    if !generate {
        return show(ctx, &client, hook);
    }
    let pretty = format!(
        " {} secret set for {}. Copy it now; it will not be shown again:\n{secret}",
        ctx.p.paint_out(OK, "✓"),
        hook.name
    );
    ctx.p
        .object_line(&serde_json::json!({ "secret": secret }), pretty, &secret)?;
    Ok(0)
}

/// Renders the payload locally, or with `send` POSTs it to `/hooks/{name}`.
async fn test(
    ctx: &Ctx,
    webhook: &str,
    file: &str,
    headers: &[String],
    query: &[String],
    send: bool,
    secret: Option<&str>,
) -> Result<u8> {
    let body = input::read_source(file)?.into_bytes();
    let mut headers: BTreeMap<String, String> = headers
        .iter()
        .map(|h| parse_kv(h).map(|(k, v)| (k.to_ascii_lowercase(), v)))
        .collect::<Result<_>>()?;
    headers
        .entry("content-type".into())
        .or_insert_with(|| "application/json".into());
    let query: BTreeMap<String, String> =
        query.iter().map(|q| parse_kv(q)).collect::<Result<_>>()?;
    let client = ctx.client()?;
    let hook = ctx
        .in_project(&client)
        .webhooks()
        .get(Ref::parse(webhook))
        .await?;

    if send {
        if let (Some(secret), Some(scheme)) = (secret, hook.spec.verify.scheme()) {
            let (name, value) = sign(&scheme, secret, &body);
            headers.insert(name, value);
        }
        let headers: Vec<(String, String)> = headers.into_iter().collect();
        let query: Vec<(String, String)> = query.into_iter().collect();
        let resp = ctx
            .in_project(&client)
            .webhooks()
            .deliver(&ctx.project().0, &hook.name, &query, body, &headers)
            .await?;
        ctx.p.print(&HookSent(resp))?;
        return Ok(0);
    }

    let content_type = headers.get("content-type").map(String::as_str);
    let parsed = hook.spec.body_format.parse(content_type, &body)?;
    if let Some(h) = hook.spec.verify.header() {
        headers.remove(&h);
    }
    let ctx_value = HookContext {
        body: parsed,
        query,
        headers,
        webhook: HookInfo {
            id: WebhookId(hook.id.0),
            name: hook.name.clone(),
        },
        delivery: DeliveryInfo {
            id: DeliveryId(0),
            received_at: Utc::now(),
        },
    };
    let vars = match serde_json::to_value(&ctx_value) {
        Ok(serde_json::Value::Object(vars)) => vars,
        _ => serde_json::Map::new(),
    };
    if let Some(when) = &hook.spec.when
        && !metor_ci_starlark::eval_when(when, &vars)?
    {
        ctx.p.print(&HookPreview(None))?;
        return Ok(0);
    }
    let args = match &hook.spec.args {
        Some(a) => metor_ci_starlark::eval_args(a, &vars)?,
        None => serde_json::Map::new(),
    };
    // The spec runs here as it would on the server, with a placeholder run number.
    let spec = client
        .api::<metor_ci_types::spec::JobSpec>()
        .get(hook.spec.spec.clone())
        .await?;
    let run_ctx = serde_json::json!({
        "spec": {"name": spec.name, "revision": spec.spec.revision},
        "run": {"number": 0},
        "trigger": {"kind": "webhook", "webhook_id": hook.id, "delivery_id": 0},
    });
    let run = metor_ci_starlark::Program::new(&spec.spec.program).run(&args, &run_ctx)?;
    ctx.p.print(&HookPreview(Some(HookRun {
        spec: spec.name,
        args: run.args,
        output: run.output,
    })))?;
    Ok(0)
}

/// The header that proves knowledge of `secret` under `scheme`.
fn sign(scheme: &Scheme, secret: &str, body: &[u8]) -> (String, String) {
    match scheme {
        Scheme::Token { header } => (header.clone(), secret.to_string()),
        Scheme::HmacSha256 { header, prefix } => {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
                .expect("HMAC takes keys of any length");
            mac.update(body);
            let sig = hex::encode(mac.finalize().into_bytes());
            (header.clone(), format!("{prefix}{sig}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_like_github() {
        let scheme = Verify::Github.scheme().unwrap();
        let (h, v) = sign(&scheme, "It's a Secret to Everybody", b"Hello, World!");
        assert_eq!(h, "x-hub-signature-256");
        assert_eq!(
            v,
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
        );
    }
}
