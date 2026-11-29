//! `identity-provider`, `role-binding` and `session` commands (plan 10 §6).

use futures_util::TryStreamExt;
use metor_ci_client::{Client, Mutate};
use metor_ci_types::api::{
    CreateIdentityProvider, CreateRoleBinding, IdentityProviderFilter, Order, PageParams, Ref,
    RoleBindingFilter, SessionFilter,
};
use metor_ci_types::validate::{validate_identity_provider_create, validate_role_binding_create};
use metor_ci_types::{
    GrantResolution, Identity, IdentityProvider, IdentityProviderId, Object, RoleBinding, SessionId,
};

use super::{confirm, list_page};
use crate::args::{FileFormat, IdentityProviderCmd, ProviderSecretCmd, RoleBindingCmd, SessionCmd};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::input;
use crate::output::{
    AttemptListOut, BindingList, BindingView, ProviderList, ProviderView, ResolutionOut,
    SessionListOut,
};
use crate::style::OK;

// ---------- identity providers ----------

pub async fn providers(ctx: &Ctx, cmd: IdentityProviderCmd) -> Result<u8> {
    match cmd {
        IdentityProviderCmd::List { paging } => {
            let client = ctx.client()?;
            let list = list_page(
                &client.identity_providers(),
                IdentityProviderFilter::default(),
                &paging,
            )
            .await?;
            ctx.p.print(&ProviderList(list))?;
            Ok(0)
        }
        IdentityProviderCmd::Get { provider } => {
            let client = ctx.client()?;
            let p = client
                .identity_providers()
                .get(Ref::parse(&provider))
                .await?;
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Create { file, format } => {
            let body: CreateIdentityProvider = read(&file, format)?;
            let (name, spec) = body.clone().into_parts();
            validate_identity_provider_create(&name, &spec)?;
            let client = ctx.client()?;
            let p = client.identity_providers().create(&body).await?;
            if p.spec.secret_set_at.is_none() {
                ctx.p.warn(format!(
                    "set the client secret next: metor-ci identity-provider secret set {}",
                    p.name
                ));
            }
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Update {
            provider,
            file,
            format,
        } => {
            let body: CreateIdentityProvider = read(&file, format)?;
            let (name, spec) = body.into_parts();
            validate_identity_provider_create(&name, &spec)?;
            let client = ctx.client()?;
            let current = client
                .identity_providers()
                .get(Ref::parse(&provider))
                .await?;
            check_name(&name, &current.name)?;
            let p = client
                .identity_providers()
                .retry_on_conflict_from(current, |p| {
                    let next = IdentityProvider {
                        secret_set_at: p.spec.secret_set_at,
                        ..spec.clone()
                    };
                    if next == p.spec {
                        return Ok(Mutate::Skip);
                    }
                    p.spec = next;
                    Ok(Mutate::Write)
                })
                .await?;
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Enable { provider, off } => {
            let client = ctx.client()?;
            let p = client
                .identity_providers()
                .retry_on_conflict(Ref::parse(&provider), |p| {
                    if p.spec.enabled == !off {
                        return Ok(Mutate::Skip);
                    }
                    p.spec.enabled = !off;
                    Ok(Mutate::Write)
                })
                .await?;
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Delete { providers, yes } => {
            let client = ctx.client()?;
            for r in providers {
                let p = client.identity_providers().get(Ref::parse(&r)).await?;
                let prompt = format!(
                    "delete identity provider {} (#{})? its sessions end now",
                    p.name, p.id
                );
                if !confirm(ctx, yes, &prompt)? {
                    continue;
                }
                client.identity_providers().delete_if(&p).await?;
                let pretty = format!(
                    " {} deleted identity provider {} (#{})",
                    ctx.p.paint_out(OK, "✓"),
                    p.name,
                    p.id
                );
                ctx.p.object_line(&p, pretty, p.id)?;
            }
            Ok(0)
        }
        IdentityProviderCmd::Secret(ProviderSecretCmd::Set { provider, stdin }) => {
            let secret = if stdin {
                input::read_source("-")?
                    .trim_end_matches(['\r', '\n'])
                    .to_string()
            } else if ctx.interactive() {
                cliclack::password("client secret").mask('•').interact()?
            } else {
                return Err(CliError::Usage(
                    "pass --stdin when not on a terminal".into(),
                ));
            };
            let client = ctx.client()?;
            let p = client
                .identity_providers()
                .set_secret(Ref::parse(&provider), &secret)
                .await?;
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Secret(ProviderSecretCmd::Clear { provider }) => {
            let client = ctx.client()?;
            let p = client
                .identity_providers()
                .clear_secret(Ref::parse(&provider))
                .await?;
            show_provider(ctx, &client, p).await
        }
        IdentityProviderCmd::Attempts { provider, limit } => {
            let page = PageParams {
                limit,
                ..PageParams::default()
            };
            let list = ctx
                .client()?
                .identity_providers()
                .attempts(Ref::parse(&provider), &page)
                .await?;
            ctx.p.print(&AttemptListOut(list.items))?;
            Ok(0)
        }
    }
}

async fn show_provider(
    ctx: &Ctx,
    client: &Client,
    provider: Object<IdentityProvider>,
) -> Result<u8> {
    let public_url = client.info().await.ok().and_then(|i| i.public_url);
    let callback_url =
        public_url.map(|u| format!("{u}{}", IdentityProvider::callback_path(&provider.name)));
    ctx.p.print(&ProviderView {
        provider,
        callback_url,
    })?;
    Ok(0)
}

fn read<T: serde::de::DeserializeOwned>(file: &str, format: Option<FileFormat>) -> Result<T> {
    input::parse_doc(file, input::read_source(file)?, format)
}

fn check_name(file_name: &str, current: &str) -> Result<()> {
    if file_name == current {
        return Ok(());
    }
    Err(CliError::Usage(format!(
        "the file names {file_name:?}, not {current:?}; names can't change"
    )))
}

// ---------- role bindings ----------

/// Provider names by id, for tables.
async fn provider_names(client: &Client) -> Result<Vec<(IdentityProviderId, String)>> {
    Ok(client
        .identity_providers()
        .list_all(IdentityProviderFilter::default(), Order::Asc)
        .map_ok(|p| (p.id, p.name))
        .try_collect()
        .await?)
}

pub async fn bindings(ctx: &Ctx, cmd: RoleBindingCmd) -> Result<u8> {
    match cmd {
        RoleBindingCmd::List { provider, paging } => {
            let client = ctx.client()?;
            let provider = match provider {
                Some(r) => Some(client.identity_providers().get(Ref::parse(&r)).await?.id),
                None => None,
            };
            let filter = RoleBindingFilter {
                name: None,
                provider,
            };
            let items = list_page(&client.role_bindings(), filter, &paging).await?;
            let providers = provider_names(&client).await?;
            ctx.p.print(&BindingList { items, providers })?;
            Ok(0)
        }
        RoleBindingCmd::Get { binding } => {
            let client = ctx.client()?;
            let b = client.role_bindings().get(Ref::parse(&binding)).await?;
            show_binding(ctx, &client, b).await
        }
        RoleBindingCmd::Create { file, format } => {
            let body: CreateRoleBinding = read(&file, format)?;
            let (name, spec) = body.clone().into_parts();
            validate_role_binding_create(&name, &spec)?;
            let client = ctx.client()?;
            let b = client.role_bindings().create(&body).await?;
            show_binding(ctx, &client, b).await
        }
        RoleBindingCmd::Update {
            binding,
            file,
            format,
        } => {
            let body: CreateRoleBinding = read(&file, format)?;
            let (name, spec) = body.into_parts();
            validate_role_binding_create(&name, &spec)?;
            let client = ctx.client()?;
            let current = client.role_bindings().get(Ref::parse(&binding)).await?;
            check_name(&name, &current.name)?;
            let b = client
                .role_bindings()
                .retry_on_conflict_from(current, |b| {
                    // The provider is pinned; the server stores it as an id.
                    let next = RoleBinding {
                        provider: b.spec.provider.clone(),
                        ..spec.clone()
                    };
                    if next == b.spec {
                        return Ok(Mutate::Skip);
                    }
                    b.spec = next;
                    Ok(Mutate::Write)
                })
                .await?;
            ctx.p.warn(
                "live sessions keep the grant they signed in with; revoke them to apply this now",
            );
            show_binding(ctx, &client, b).await
        }
        RoleBindingCmd::Delete { bindings, yes } => {
            let client = ctx.client()?;
            for r in bindings {
                let b = client.role_bindings().get(Ref::parse(&r)).await?;
                let prompt = format!("delete role binding {} (#{})?", b.name, b.id);
                if !confirm(ctx, yes, &prompt)? {
                    continue;
                }
                client.role_bindings().delete_if(&b).await?;
                let pretty = format!(
                    " {} deleted role binding {} (#{})",
                    ctx.p.paint_out(OK, "✓"),
                    b.name,
                    b.id
                );
                ctx.p.object_line(&b, pretty, b.id)?;
            }
            Ok(0)
        }
        RoleBindingCmd::Test {
            provider,
            file,
            attempt,
        } => test(ctx, &provider, file.as_deref(), attempt).await,
    }
}

async fn show_binding(ctx: &Ctx, client: &Client, binding: Object<RoleBinding>) -> Result<u8> {
    let providers = provider_names(client).await?;
    ctx.p.print(&BindingView { binding, providers })?;
    Ok(0)
}

/// Resolves the grant an identity would get, with the server's bindings and the same code the
/// server runs (§4.3).
async fn test(ctx: &Ctx, provider: &str, file: Option<&str>, attempt: Option<i64>) -> Result<u8> {
    let client = ctx.client()?;
    let p = client
        .identity_providers()
        .get(Ref::parse(provider))
        .await?;
    let identity: Identity = match (file, attempt) {
        (Some(f), _) => read(f, None)?,
        (None, Some(id)) => {
            let page = PageParams {
                limit: Some(metor_ci_types::api::list::MAX_LIMIT),
                ..PageParams::default()
            };
            let a = client
                .identity_providers()
                .attempts(Ref::Id(p.id), &page)
                .await?
                .items
                .into_iter()
                .find(|a| a.id.0 == id)
                .ok_or_else(|| CliError::Usage(format!("no recent attempt {id} for {}", p.name)))?;
            let subject = a.subject.ok_or_else(|| {
                CliError::Usage(format!(
                    "attempt {id} failed before the provider named anyone"
                ))
            })?;
            Identity {
                name: a.name.unwrap_or_else(|| subject.clone()),
                subject,
                email: a.email,
                groups: a.groups,
                claims: serde_json::Value::Null,
            }
        }
        (None, None) => {
            return Err(CliError::Usage(
                "pass an identity with -f, or --attempt ID".into(),
            ));
        }
    };
    let filter = RoleBindingFilter {
        name: None,
        provider: Some(p.id),
    };
    let bindings: Vec<Object<RoleBinding>> = client
        .role_bindings()
        .list_all(filter, Order::Asc)
        .try_collect()
        .await?;
    let resolution = GrantResolution::resolve(
        &p,
        &bindings,
        &identity,
        metor_ci_starlark::eval_identity_when,
    );
    let empty = resolution.grant.is_empty();
    ctx.p.print(&ResolutionOut(resolution))?;
    Ok(if empty { 1 } else { 0 })
}

// ---------- sessions ----------

pub async fn sessions(ctx: &Ctx, cmd: SessionCmd) -> Result<u8> {
    let client = ctx.client()?;
    match cmd {
        SessionCmd::List {
            provider,
            subject,
            all,
            limit,
        } => {
            let provider = match provider {
                Some(r) => Some(client.identity_providers().get(Ref::parse(&r)).await?.id),
                None => None,
            };
            let f = SessionFilter {
                provider,
                subject,
                all,
            };
            let page = PageParams {
                limit,
                ..PageParams::default()
            };
            let list = client.sessions(&f, &page).await?;
            ctx.p.print(&SessionListOut(list.items))?;
            Ok(0)
        }
        SessionCmd::Revoke { ids } => {
            for id in ids {
                client.revoke_session(SessionId(id)).await?;
                let pretty = format!(" {} revoked session {id}", ctx.p.paint_out(OK, "✓"));
                ctx.p
                    .object_line(&serde_json::json!({ "revoked": id }), pretty, id)?;
            }
            Ok(0)
        }
    }
}
