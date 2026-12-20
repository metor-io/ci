//! The sign-in flow: starting a redirect, and turning a callback into a session or
//! a recorded refusal.

use metor_ci_types::api::{ApiError, LoginOutcome, PageParams, Ref, RoleBindingFilter};
use metor_ci_types::codes::Code;
use metor_ci_types::{GrantResolution, Identity, IdentityProvider, Object, SessionId};
use serde_json::{Value, json};

use crate::AppState;
use crate::db::{ObjectQueries, sql};
use crate::error::{Result, ServerError};
use crate::model::{identity, list};
use crate::oidc::{Callback, Registration};

/// Where the browser goes when a sign-in starts without `return_to`: the GUI's sign-in page.
pub const DEFAULT_RETURN_TO: &str = "/login";

/// Checks `return_to`: a path on this server, or a loopback URL with a port for the CLI.
/// Anything else would make the server an open redirect.
pub fn check_return_to(return_to: &str) -> Result<()> {
    let bad = || {
        ServerError::api(
            Code::BadRequest,
            "return_to must be a path on this server or http://127.0.0.1:<port>/…",
        )
    };
    if return_to.contains(['#', '\\']) || return_to.chars().any(char::is_control) {
        return Err(bad());
    }
    if return_to.starts_with('/') && !return_to.starts_with("//") {
        return Ok(());
    }
    let url = url::Url::parse(return_to).map_err(|_| bad())?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        || url.host_str() == Some("localhost");
    if url.scheme() == "http" && loopback && url.port().is_some() && url.username().is_empty() {
        return Ok(());
    }
    Err(bad())
}

/// `return_to` with the outcome in its fragment, which never reaches server logs.
pub fn with_fragment(return_to: &str, pairs: &[(&str, &str)]) -> String {
    let mut f = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        f.append_pair(k, v);
    }
    format!("{return_to}#{}", f.finish())
}

/// A sign-in that failed after the redirect, to send back to `return_to`.
#[derive(Debug)]
pub struct Refused {
    pub return_to: String,
    pub error: ServerError,
}

/// The enabled provider named `name`, its secret, and the redirect URI it calls back to.
async fn registration(
    s: &AppState,
    name: &str,
) -> Result<(Object<IdentityProvider>, String, String)> {
    let Some(public_url) = s.cfg.public_url.as_deref().filter(|_| s.signer.is_some()) else {
        return Err(ServerError::api(
            Code::LoginFailed,
            "sign-in is not configured on this server",
        ));
    };
    let provider = s
        .pool
        .get_ref(&Ref::<IdentityProvider>::Name(name.to_string()))
        .await?;
    if !provider.spec.enabled {
        return Err(ServerError::api(
            Code::LoginFailed,
            format!("identity provider {name} is disabled"),
        ));
    }
    let secret = identity::secret(&s.pool, provider.id)
        .await?
        .ok_or_else(|| {
            ServerError::api(
                Code::ProviderSecretMissing,
                format!("identity provider {name} has no client secret"),
            )
        })?;
    let redirect_uri = format!(
        "{public_url}{}",
        IdentityProvider::callback_path(&provider.name)
    );
    Ok((provider, secret, redirect_uri))
}

/// `GET /auth/{provider}/login`: records a pending attempt and returns the provider's URL.
pub async fn begin(s: &AppState, name: &str, return_to: &str) -> Result<(String, String)> {
    let (provider, secret, redirect_uri) = registration(s, name).await?;
    let reg = Registration {
        provider: &provider,
        secret: &secret,
        redirect_uri: &redirect_uri,
    };
    let begun = s.oidc.begin(&reg).await?;
    sqlx::query(sql::ATTEMPT_BEGIN)
        .bind(provider.id.0)
        .bind(&begun.state)
        .bind(&begun.nonce)
        .bind(&begun.pkce_verifier)
        .bind(return_to)
        .execute(&s.pool)
        .await?;
    Ok((begun.redirect, begun.state))
}

/// What the provider sent to the callback.
pub struct CallbackParams {
    pub state: String,
    pub code: Option<String>,
    /// Set when the user declined or the provider failed.
    pub error: Option<String>,
    pub error_description: Option<String>,
}

impl std::fmt::Debug for CallbackParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackParams")
            .field("has_code", &self.code.is_some())
            .field("error", &self.error)
            .field("error_description", &self.error_description)
            .finish_non_exhaustive()
    }
}

#[derive(sqlx::FromRow)]
struct Taken {
    id: i64,
    nonce: Option<String>,
    pkce_verifier: Option<String>,
    return_to: Option<String>,
}

/// `GET /auth/{provider}/callback`: returns `return_to` with the session token in its fragment,
/// or a [`Refused`] to send back with the error. An unknown or replayed `state` has nowhere
/// safe to go and is a plain error.
pub async fn finish(
    s: &AppState,
    name: &str,
    params: CallbackParams,
) -> Result<std::result::Result<String, Refused>> {
    let provider = s
        .pool
        .get_ref(&Ref::<IdentityProvider>::Name(name.to_string()))
        .await?;
    let taken: Option<Taken> = sqlx::query_as(sql::ATTEMPT_TAKE)
        .bind(&params.state)
        .bind(provider.id.0)
        .fetch_optional(&s.pool)
        .await?;
    let Some(taken) = taken else {
        return Err(ServerError::api(
            Code::LoginFailed,
            "sign-in request expired or was already completed; start again",
        ));
    };
    let return_to = taken
        .return_to
        .clone()
        .unwrap_or_else(|| DEFAULT_RETURN_TO.into());
    let refuse = |error: ServerError| Refused {
        return_to: return_to.clone(),
        error,
    };
    match signed_in(s, name, &params, &taken).await {
        Ok(Signed::In(session, token)) => {
            record(
                s,
                taken.id,
                &LoginOutcome::SignedIn,
                Some(&session.1),
                Some(session.0),
            )
            .await;
            Ok(Ok(with_fragment(&return_to, &[("token", &token)])))
        }
        Ok(Signed::Refused(outcome, identity, error)) => {
            record(s, taken.id, &outcome, Some(&identity), None).await;
            Ok(Err(refuse(error)))
        }
        Err(e) => {
            let (code, message) = error_pairs(&e);
            let outcome = LoginOutcome::Failed { code, message };
            record(s, taken.id, &outcome, None, None).await;
            Ok(Err(refuse(e)))
        }
    }
}

enum Signed {
    In((SessionId, Identity), String),
    Refused(LoginOutcome, Identity, ServerError),
}

async fn signed_in(
    s: &AppState,
    name: &str,
    params: &CallbackParams,
    taken: &Taken,
) -> Result<Signed> {
    if let Some(e) = &params.error {
        let detail = params.error_description.as_deref().unwrap_or(e);
        return Err(ServerError::api(
            Code::LoginFailed,
            format!("identity provider error: {detail}"),
        ));
    }
    let code = params.code.as_deref().ok_or_else(|| {
        ServerError::api(Code::LoginFailed, "missing authorization code in callback")
    })?;
    let (provider, secret, redirect_uri) = registration(s, name).await?;
    let reg = Registration {
        provider: &provider,
        secret: &secret,
        redirect_uri: &redirect_uri,
    };
    let cb = Callback {
        code,
        nonce: taken.nonce.as_deref(),
        pkce_verifier: taken.pkce_verifier.as_deref().unwrap_or_default(),
    };
    let identity = s.oidc.finish(&reg, &cb).await?;

    let filter = RoleBindingFilter {
        name: None,
        provider: Some(provider.id),
    };
    let as_of = s.hub.head();
    let mut all_bindings = Vec::new();
    let mut after = None;
    loop {
        let page = PageParams {
            limit: Some(metor_ci_types::api::list::MAX_LIMIT),
            after,
            ..PageParams::default()
        };
        let chunk = list::role_bindings(&s.pool, &filter, &page, as_of).await?;
        all_bindings.extend(chunk.items);
        match chunk.next_after {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    let resolution = GrantResolution::resolve(
        &provider,
        &all_bindings,
        &identity,
        metor_ci_starlark::eval_identity_when,
    );
    if resolution.grant.is_empty() {
        let e = ServerError::api(
            Code::LoginNoAccess,
            format!(
                "{} signed in with {name}, but no role binding grants access",
                identity.name
            ),
        );
        return Ok(Signed::Refused(LoginOutcome::NoAccess, identity, e));
    }
    let signer = s
        .signer
        .as_ref()
        .ok_or_else(|| ServerError::api(Code::LoginFailed, "sign-in is not configured"))?;
    if resolution.grant.role > Some(signer.delegation.max_role) {
        let e = ServerError::api(
            Code::GrantExceedsDelegation,
            "role bindings exceed the server delegation limit; contact an administrator",
        );
        return Ok(Signed::Refused(
            LoginOutcome::ExceedsDelegation,
            identity,
            e,
        ));
    }
    let (session, token) = signer
        .start(
            &s.pool,
            &provider,
            &identity,
            &resolution.grant,
            s.cfg.session_ttl(),
        )
        .await?;
    Ok(Signed::In((session.id, identity), token))
}

/// Records how an attempt ended. A failure to record is logged, never shown to the user.
async fn record(
    s: &AppState,
    id: i64,
    outcome: &LoginOutcome,
    identity: Option<&Identity>,
    session: Option<SessionId>,
) {
    let res = sqlx::query(sql::ATTEMPT_FINISH)
        .bind(id)
        .bind(serde_json::to_value(outcome).unwrap_or(Value::Null))
        .bind(identity.map(|i| i.subject.clone()))
        .bind(identity.map(|i| i.name.clone()))
        .bind(identity.and_then(|i| i.email.clone()))
        .bind(identity.map_or(json!([]), |i| json!(i.groups)))
        .bind(session.map(|s| s.0))
        .execute(&s.pool)
        .await;
    if let Err(e) = res {
        tracing::warn!(attempt = id, error = %e, "cannot record a sign-in attempt");
    }
}

/// The error body a refused sign-in carries in its fragment.
pub fn error_pairs(e: &ServerError) -> (String, String) {
    let body: ApiError = e.to_api();
    (body.code.as_str().to_string(), body.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_is_local_or_loopback() {
        for ok in [
            "/login",
            "/jobs?x=1",
            "http://127.0.0.1:53124/done",
            "http://localhost:9000/",
            "http://[::1]:9000/x",
        ] {
            assert!(check_return_to(ok).is_ok(), "{ok}");
        }
        for bad in [
            "//evil.example.com",
            "https://evil.example.com/",
            "http://127.0.0.1/no-port",
            "http://user@127.0.0.1:1/",
            "/a#b",
            "/a\\b",
            "http://127.0.0.2.evil.com:1/",
        ] {
            assert!(check_return_to(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fragments_are_encoded() {
        assert_eq!(
            with_fragment(
                "/login",
                &[("error", "MCI-2015"), ("message", "no & access")]
            ),
            "/login#error=MCI-2015&message=no+%26+access"
        );
    }
}
