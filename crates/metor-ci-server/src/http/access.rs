//! Identity providers, role bindings, sessions and sign-in history.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use metor_ci_auth::{Operation, ResourceKind, Role};
use metor_ci_types::api::{
    AuthProviders, CreateIdentityProvider, CreateRoleBinding, IdentityProviderFilter,
    LoginAttemptList, PageParams, ProviderButton, Put, Ref, RoleBindingFilter, SessionFilter,
    SessionList, SetSecret,
};
use metor_ci_types::codes::Code;
use metor_ci_types::validate::{ValidationError, Violation, validate_subject};
use metor_ci_types::{IdentityProvider, ProviderKind, RoleBinding, SessionId, Subject};

use super::objects::{DeleteParams, check_put, expected_version, list_response, object_response};
use super::{ApiJson, ApiQuery};
use crate::AppState;
use crate::auth::{Authed, Target};
use crate::db::{ObjectQueries, Tx, with_retry};
use crate::error::{Result, ServerError};
use crate::model;

fn admin_only(authed: &Authed, what: &str) -> Result<()> {
    if authed.role() == Role::Admin {
        return Ok(());
    }
    Err(ServerError::api(
        Code::Forbidden,
        format!("only admins can see {what}"),
    ))
}

// ---------- the sign-in page ----------

/// `GET /api/v1/auth/providers`, unauthenticated: the enabled providers, for sign-in buttons.
pub async fn auth_providers(State(s): State<AppState>) -> Result<Json<AuthProviders>> {
    let page = PageParams {
        limit: Some(metor_ci_types::api::list::MAX_LIMIT),
        ..PageParams::default()
    };
    let list = model::list::identity_providers(
        &s.pool,
        &IdentityProviderFilter::default(),
        &page,
        s.hub.head(),
    )
    .await?;
    let mut providers: Vec<ProviderButton> = list
        .items
        .into_iter()
        .filter(|p| p.spec.enabled)
        .map(|p| ProviderButton {
            kind: p.spec.kind.as_str().to_string(),
            display_name: p.spec.display_name,
            name: p.name,
        })
        .collect();
    providers.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(Json(AuthProviders {
        sign_in: s.signer.is_some() && s.cfg.public_url.is_some(),
        providers,
    }))
}

// ---------- providers ----------

pub async fn list_providers(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<IdentityProviderFilter>,
) -> Result<Response> {
    authed.authorize(
        Operation::Read,
        ResourceKind::IdentityProvider,
        Target::default(),
    )?;
    let list = model::list::identity_providers(&s.pool, &filter, &page, s.hub.head()).await?;
    Ok(list_response(&s, list))
}

pub async fn create_provider(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<CreateIdentityProvider>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::IdentityProvider,
        Target {
            object_name: Some(req.name.clone()),
            ..Target::default()
        },
    )?;
    let p = model::identity::create_provider(Tx::begin(&s.pool).await?, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, p))
}

pub async fn get_provider(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let p = s.pool.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::IdentityProvider,
        Target::named(&p),
    )?;
    Ok(object_response(&s, StatusCode::OK, p))
}

pub async fn put_provider(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiJson(put): ApiJson<Put<IdentityProvider>>,
) -> Result<Response> {
    let current = s.pool.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::IdentityProvider,
        Target::named(&current),
    )?;
    let actor = authed.actor()?;
    let p = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::identity::update_provider(tx, &actor, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<IdentityProvider>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, p))
}

pub async fn delete_provider(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = s.pool.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::IdentityProvider,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| {
        model::identity::delete_provider(tx, current.id, expected)
    })
    .await
    .map_err(|e| e.with_derived_current::<IdentityProvider>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /identity_providers/{ref}/secret`: admins only; answers with the provider.
pub async fn put_provider_secret(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiJson(body): ApiJson<SetSecret>,
) -> Result<Response> {
    provider_secret(s, authed, r, Some(body.secret)).await
}

/// `DELETE /identity_providers/{ref}/secret`.
pub async fn delete_provider_secret(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    provider_secret(s, authed, r, None).await
}

async fn provider_secret(
    s: AppState,
    authed: Authed,
    r: String,
    secret: Option<String>,
) -> Result<Response> {
    let current = s.pool.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    authed.authorize(
        Operation::Update,
        ResourceKind::IdentityProvider,
        Target::named(&current),
    )?;
    let p = with_retry(&s.pool, |tx| {
        let secret = secret.clone();
        async move { model::identity::set_secret(tx, current.id, secret.as_deref()).await }
    })
    .await?;
    Ok(object_response(&s, StatusCode::OK, p))
}

/// `GET /identity_providers/{ref}/attempts`: admins only, since attempts name people.
pub async fn list_attempts(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    ApiQuery(page): ApiQuery<PageParams>,
) -> Result<Json<LoginAttemptList>> {
    let p = s.pool.get_ref(&Ref::<IdentityProvider>::parse(&r)).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::IdentityProvider,
        Target::named(&p),
    )?;
    admin_only(&authed, "sign-in attempts")?;
    Ok(Json(model::identity::attempts(&s.pool, p.id, &page).await?))
}

// ---------- role bindings ----------

pub async fn list_bindings(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<RoleBindingFilter>,
) -> Result<Response> {
    authed.authorize(
        Operation::Read,
        ResourceKind::RoleBinding,
        Target::default(),
    )?;
    let list = model::list::role_bindings(&s.pool, &filter, &page, s.hub.head()).await?;
    Ok(list_response(&s, list))
}

/// Fills in the id of a user subject that names a GitHub login. This calls GitHub, so it runs
/// before the binding's transaction starts.
async fn resolve_login(
    s: &AppState,
    provider: &Ref<IdentityProvider>,
    subject: &mut Subject,
) -> Result<()> {
    // Checked before the login goes into a GitHub URL.
    validate_subject(subject)?;
    let Subject::User {
        id,
        login: Some(login),
    } = subject
    else {
        return Ok(());
    };
    let bad = |msg: String| -> ServerError {
        ValidationError::from(Violation::new("/subject/login", Code::BadSubject, msg)).into()
    };
    // A missing provider is reported by the model, as for any binding.
    let Some(p) = s.pool.find_ref(provider).await? else {
        return Ok(());
    };
    let ProviderKind::Github { api_url } = &p.spec.kind else {
        return Err(bad(format!(
            "logins name GitHub users, and {} isn't a GitHub provider; give the user id",
            p.name
        )));
    };
    if !id.is_empty() {
        return Ok(());
    }
    match s.oidc.github_user(api_url.as_deref(), login).await? {
        Some((found, canonical)) => {
            *id = found;
            *login = canonical;
            Ok(())
        }
        None => Err(bad(format!("GitHub has no user {login}"))),
    }
}

pub async fn create_binding(
    State(s): State<AppState>,
    authed: Authed,
    ApiJson(mut req): ApiJson<CreateRoleBinding>,
) -> Result<Response> {
    authed.authorize(
        Operation::Create,
        ResourceKind::RoleBinding,
        Target {
            object_name: Some(req.name.clone()),
            ..Target::default()
        },
    )?;
    resolve_login(&s, &req.provider, &mut req.subject).await?;
    let b = model::identity::create_binding(Tx::begin(&s.pool).await?, req).await?;
    Ok(object_response(&s, StatusCode::CREATED, b))
}

pub async fn get_binding(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
) -> Result<Response> {
    let b = s.pool.get_ref(&Ref::<RoleBinding>::parse(&r)).await?;
    authed.authorize(
        Operation::Read,
        ResourceKind::RoleBinding,
        Target::named(&b),
    )?;
    Ok(object_response(&s, StatusCode::OK, b))
}

pub async fn put_binding(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiJson(mut put): ApiJson<Put<RoleBinding>>,
) -> Result<Response> {
    let current = s.pool.get_ref(&Ref::<RoleBinding>::parse(&r)).await?;
    check_put(&headers, &put, current.id)?;
    authed.authorize(
        Operation::Update,
        ResourceKind::RoleBinding,
        Target::named(&current),
    )?;
    resolve_login(&s, &put.spec.provider, &mut put.spec.subject).await?;
    let actor = authed.actor()?;
    let b = with_retry(&s.pool, |tx| {
        let put = put.clone();
        async move { model::identity::update_binding(tx, &actor, current.id, put).await }
    })
    .await
    .map_err(|e| e.with_derived_current::<RoleBinding>(&s.derive_ctx()))?;
    Ok(object_response(&s, StatusCode::OK, b))
}

pub async fn delete_binding(
    State(s): State<AppState>,
    authed: Authed,
    Path(r): Path<String>,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<DeleteParams>,
) -> Result<StatusCode> {
    let current = s.pool.get_ref(&Ref::<RoleBinding>::parse(&r)).await?;
    authed.authorize(
        Operation::Delete,
        ResourceKind::RoleBinding,
        Target::named(&current),
    )?;
    let expected = expected_version(&headers, q.version)?;
    with_retry(&s.pool, |tx| {
        model::identity::delete_binding(tx, current.id, expected)
    })
    .await
    .map_err(|e| e.with_derived_current::<RoleBinding>(&s.derive_ctx()))?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- sessions ----------

/// `GET /sessions`: admins see every session, a signed-in caller their own, and other tokens
/// none.
pub async fn list_sessions(
    State(s): State<AppState>,
    authed: Authed,
    ApiQuery(page): ApiQuery<PageParams>,
    ApiQuery(filter): ApiQuery<SessionFilter>,
) -> Result<Json<SessionList>> {
    let only = if authed.role() == Role::Admin {
        authed.authorize(
            Operation::Read,
            ResourceKind::IdentityProvider,
            Target::default(),
        )?;
        None
    } else if let Some(me) = &authed.session {
        authed.check_session_op(Operation::Read)?;
        Some((me.provider_id, me.subject.as_str()))
    } else {
        authed.check_session_op(Operation::Read)?;
        return Ok(Json(SessionList {
            items: vec![],
            next_after: None,
        }));
    };
    Ok(Json(
        model::session::list(&s.pool, &filter, only, &page).await?,
    ))
}

/// `DELETE /sessions/{id}`: admins revoke any session, a signed-in caller their own.
pub async fn revoke_session(
    State(s): State<AppState>,
    authed: Authed,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    let is_admin = authed.role() == Role::Admin
        && authed
            .authorize(
                Operation::Delete,
                ResourceKind::IdentityProvider,
                Target::default(),
            )
            .is_ok();
    if !is_admin {
        if authed.session.is_none() {
            return Err(ServerError::api(
                Code::Forbidden,
                "only admins can revoke other people's sessions",
            ));
        }
        authed.check_session_op(Operation::Delete)?;
    }
    let target = model::session::get(&s.pool, SessionId(id)).await?;
    let own = authed
        .session
        .as_ref()
        .is_some_and(|me| me.provider_id == target.provider_id && me.subject == target.subject);
    if !own && !is_admin {
        return Err(ServerError::api(
            Code::Forbidden,
            "only admins can revoke other people's sessions",
        ));
    }
    model::session::revoke(&s.pool, target.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /sessions/self`: signs the caller out.
pub async fn sign_out(State(s): State<AppState>, authed: Authed) -> Result<StatusCode> {
    let Some(me) = &authed.session else {
        return Err(ServerError::api(
            Code::BadRequest,
            "this token isn't a session; minted tokens can't be signed out",
        ));
    };
    authed.check_session_op(Operation::Delete)?;
    model::session::revoke(&s.pool, me.id).await?;
    Ok(StatusCode::NO_CONTENT)
}
