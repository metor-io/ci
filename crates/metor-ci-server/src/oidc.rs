//! Provider adapters for sign-in: the authorization redirect and the code exchange
//! for OIDC (generic and Entra) and GitHub, each ending in a normalized [`Identity`].
//!
//! OIDC goes through the `openidconnect` crate, which checks the ID token's signature, issuer,
//! audience, expiry and nonce. GitHub has no OIDC for people, so it is OAuth2 plus its REST API.
//! Every request goes through one reqwest client with redirects off.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use metor_ci_types::codes::Code;
use metor_ci_types::{Identity, IdentityProvider, Object, ProviderKind};
use oauth2::basic::BasicClient;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenUrl, http,
};
use serde_json::Value;

use crate::error::{Result, ServerError};

/// How long a provider's discovery document is reused.
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);
/// Requests to providers give up after this long.
const TIMEOUT: Duration = Duration::from_secs(15);
/// The most GitHub orgs and teams read, and Graph groups kept.
const MAX_GROUPS: usize = 500;
const GITHUB_PAGE: usize = 100;
const ENTRA_AUTHORITY: &str = "https://login.microsoftonline.com";
const GRAPH: &str = "https://graph.microsoft.com";

/// The HTTP client and discovery cache shared by every sign-in.
pub struct Flows {
    http: reqwest::Client,
    discovered: Mutex<HashMap<String, (Instant, CoreProviderMetadata)>>,
}

impl Default for Flows {
    fn default() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .user_agent(concat!("metor-ci/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("a reqwest client with static settings");
        Self {
            http,
            discovered: Mutex::new(HashMap::new()),
        }
    }
}

/// A started sign-in: where to send the browser, and what the callback must match.
pub struct Begun {
    pub redirect: String,
    pub state: String,
    /// Only for OIDC kinds.
    pub nonce: Option<String>,
    pub pkce_verifier: String,
}

impl std::fmt::Debug for Begun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Begun")
            .field("redirect", &self.redirect)
            .field("has_nonce", &self.nonce.is_some())
            .finish_non_exhaustive()
    }
}

/// What a sign-in's callback brings back, plus what [`Flows::begin`] stored.
pub struct Callback<'a> {
    pub code: &'a str,
    pub nonce: Option<&'a str>,
    pub pkce_verifier: &'a str,
}

impl std::fmt::Debug for Callback<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Callback")
            .field("has_nonce", &self.nonce.is_some())
            .finish_non_exhaustive()
    }
}

/// The client credentials and redirect URI of one provider.
pub struct Registration<'a> {
    pub provider: &'a Object<IdentityProvider>,
    pub secret: &'a str,
    pub redirect_uri: &'a str,
}

impl std::fmt::Debug for Registration<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registration")
            .field("provider", &self.provider.name)
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

fn unreachable(e: impl std::fmt::Display) -> ServerError {
    ServerError::api(Code::ProviderUnreachable, e.to_string())
}

fn failed(e: impl std::fmt::Display) -> ServerError {
    ServerError::api(Code::LoginFailed, e.to_string())
}

/// What the HTTP adapter returns for one request.
type HttpFuture = std::pin::Pin<
    Box<dyn Future<Output = std::result::Result<http::Response<Vec<u8>>, HttpError>> + Send>,
>;

/// An error from the HTTP adapter.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct HttpError(String);

impl Flows {
    /// The adapter `openidconnect` and `oauth2` send requests through.
    fn client(&self) -> impl Fn(http::Request<Vec<u8>>) -> HttpFuture + use<> {
        let client = self.http.clone();
        move |req| {
            let client = client.clone();
            Box::pin(async move {
                let req = reqwest::Request::try_from(req).map_err(|e| HttpError(e.to_string()))?;
                let resp = client
                    .execute(req)
                    .await
                    .map_err(|e| HttpError(e.to_string()))?;
                let mut out = http::Response::builder().status(resp.status());
                for (k, v) in resp.headers() {
                    out = out.header(k, v);
                }
                let body = resp.bytes().await.map_err(|e| HttpError(e.to_string()))?;
                out.body(body.to_vec())
                    .map_err(|e| HttpError(e.to_string()))
            })
        }
    }

    /// The provider's discovery document, from cache when it is under an hour old.
    async fn discover(&self, issuer: &str, force_refresh: bool) -> Result<CoreProviderMetadata> {
        if !force_refresh
            && let Some((at, meta)) = self
                .discovered
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(issuer)
            && at.elapsed() < DISCOVERY_TTL
        {
            return Ok(meta.clone());
        }
        let url = IssuerUrl::new(issuer.to_string()).map_err(unreachable)?;
        let meta = CoreProviderMetadata::discover_async(url, &self.client())
            .await
            .map_err(|e| unreachable(format!("discovery at {issuer}: {e}")))?;
        self.discovered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(issuer.to_string(), (Instant::now(), meta.clone()));
        Ok(meta)
    }

    /// Starts a sign-in: the provider's authorization URL with a fresh state, nonce and PKCE
    /// challenge.
    pub async fn begin(&self, reg: &Registration<'_>) -> Result<Begun> {
        let p = &reg.provider.spec;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let redirect = RedirectUrl::new(reg.redirect_uri.to_string()).map_err(unreachable)?;
        let scopes = scopes(&p.kind)
            .into_iter()
            .chain(p.extra_scopes.iter().cloned());
        if let ProviderKind::Github { api_url } = &p.kind {
            let (web, _) = github_urls(api_url.as_deref());
            let client = github_client(reg, &web)?.set_redirect_uri(redirect);
            let (url, state) = client
                .authorize_url(CsrfToken::new_random)
                .add_scopes(scopes.map(Scope::new))
                .set_pkce_challenge(challenge)
                .url();
            return Ok(Begun {
                redirect: url.to_string(),
                state: state.secret().clone(),
                nonce: None,
                pkce_verifier: verifier.secret().clone(),
            });
        }
        let meta = self.discover(&issuer(&p.kind), false).await?;
        let client = CoreClient::from_provider_metadata(
            meta,
            ClientId::new(p.client_id.clone()),
            Some(ClientSecret::new(reg.secret.to_string())),
        )
        .set_redirect_uri(redirect);
        let (url, state, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scopes(scopes.map(Scope::new))
            .set_pkce_challenge(challenge)
            .url();
        Ok(Begun {
            redirect: url.to_string(),
            state: state.secret().clone(),
            nonce: Some(nonce.secret().clone()),
            pkce_verifier: verifier.secret().clone(),
        })
    }

    /// Finishes a sign-in: exchanges the code, verifies what came back and reads the identity.
    pub async fn finish(&self, reg: &Registration<'_>, cb: &Callback<'_>) -> Result<Identity> {
        match &reg.provider.spec.kind {
            ProviderKind::Github { api_url } => {
                self.finish_github(reg, cb, api_url.as_deref()).await
            }
            kind => self.finish_oidc(reg, cb, kind).await,
        }
    }

    async fn finish_oidc(
        &self,
        reg: &Registration<'_>,
        cb: &Callback<'_>,
        kind: &ProviderKind,
    ) -> Result<Identity> {
        let p = &reg.provider.spec;
        let iss = issuer(kind);
        let redirect = RedirectUrl::new(reg.redirect_uri.to_string()).map_err(unreachable)?;
        let meta = self.discover(&iss, false).await?;
        let make_client = |meta: CoreProviderMetadata| {
            CoreClient::from_provider_metadata(
                meta,
                ClientId::new(p.client_id.clone()),
                Some(ClientSecret::new(reg.secret.to_string())),
            )
            .set_redirect_uri(redirect.clone())
        };
        let client = make_client(meta);
        let token = client
            .exchange_code(AuthorizationCode::new(cb.code.to_string()))
            .map_err(unreachable)?
            .set_pkce_verifier(PkceCodeVerifier::new(cb.pkce_verifier.to_string()))
            .request_async(&self.client())
            .await
            .map_err(|e| failed(format!("code exchange: {e}")))?;
        let id_token = token
            .extra_fields()
            .id_token()
            .ok_or_else(|| failed("the provider returned no ID token"))?;
        let raw_nonce = cb
            .nonce
            .filter(|n| !n.is_empty())
            .ok_or_else(|| failed("missing OIDC nonce"))?;
        let nonce = Nonce::new(raw_nonce.to_string());
        let claims = match id_token.claims(&client.id_token_verifier(), &nonce) {
            Ok(c) => c.clone(),
            Err(_) => {
                // Retry once with refreshed discovery/JWKS in case the provider rotated keys.
                let fresh = self.discover(&iss, true).await?;
                let fresh_client = make_client(fresh);
                id_token
                    .claims(&fresh_client.id_token_verifier(), &nonce)
                    .map_err(|e| failed(format!("ID token: {e}")))?
                    .clone()
            }
        };
        // The token checked out, so its payload can be read as plain JSON for the claims the
        // core types don't model (`oid`, `tid`, `groups`, ...).
        let raw = jwt_payload(&id_token.to_string())?;
        let subject = claims.subject().to_string();
        let name = str_claim(&raw, "name")
            .or_else(|| str_claim(&raw, "preferred_username"))
            .unwrap_or_else(|| subject.clone());
        match kind {
            ProviderKind::Entra {
                tenant, graph_url, ..
            } => {
                if str_claim(&raw, "tid").as_deref() != Some(tenant.as_str()) {
                    return Err(failed("the ID token is from another tenant"));
                }
                let subject = str_claim(&raw, "oid")
                    .ok_or_else(|| failed("the ID token has no oid claim"))?;
                // Entra marks an email verified only through the optional `xms_edov` claim.
                let email = (raw["xms_edov"] == Value::Bool(true))
                    .then(|| str_claim(&raw, "email"))
                    .flatten();
                let overage = raw["_claim_names"].get("groups").is_some();
                let groups = if overage {
                    let graph = graph_url.as_deref().unwrap_or(GRAPH);
                    self.graph_groups(graph, token.access_token().secret())
                        .await?
                } else {
                    strings(&raw["groups"])
                };
                Ok(Identity {
                    subject,
                    email,
                    name,
                    groups,
                    claims: raw,
                })
            }
            ProviderKind::Oidc { groups_claim, .. } => {
                let verified = matches!(&raw["email_verified"], Value::Bool(true))
                    || raw["email_verified"] == "true";
                let email = verified.then(|| str_claim(&raw, "email")).flatten();
                let groups = groups_claim
                    .as_deref()
                    .map(|c| strings(&raw[c]))
                    .unwrap_or_default();
                Ok(Identity {
                    subject,
                    email,
                    name,
                    groups,
                    claims: raw,
                })
            }
            ProviderKind::Github { .. } => unreachable!("handled by finish_github"),
        }
    }

    /// Every group the user is a member of, through Graph's `getMemberObjects`.
    async fn graph_groups(&self, graph: &str, access_token: &str) -> Result<Vec<String>> {
        let graph = graph.trim_end_matches('/');
        let resp = self
            .http
            .post(format!("{graph}/v1.0/me/getMemberObjects"))
            .bearer_auth(access_token)
            .json(&serde_json::json!({ "securityEnabledOnly": false }))
            .send()
            .await
            .map_err(unreachable)?;
        if !resp.status().is_success() {
            return Err(failed(format!(
                "Microsoft Graph refused the group lookup ({}); grant the app \
                 GroupMember.Read.All and add it to extra_scopes",
                resp.status()
            )));
        }
        let body: Value = resp.json().await.map_err(unreachable)?;
        let mut groups = strings(&body["value"]);
        groups.truncate(MAX_GROUPS);
        Ok(groups)
    }

    async fn finish_github(
        &self,
        reg: &Registration<'_>,
        cb: &Callback<'_>,
        api_url: Option<&str>,
    ) -> Result<Identity> {
        let (web, api) = github_urls(api_url);
        let client = github_client(reg, &web)?
            .set_redirect_uri(RedirectUrl::new(reg.redirect_uri.to_string()).map_err(unreachable)?);
        let token = client
            .exchange_code(AuthorizationCode::new(cb.code.to_string()))
            .set_pkce_verifier(PkceCodeVerifier::new(cb.pkce_verifier.to_string()))
            .request_async(&self.client())
            .await
            .map_err(|e| failed(format!("code exchange: {e}")))?;
        let bearer = token.access_token().secret();
        let user = self.github_get(&api, "/user", bearer).await?;
        let id = user["id"]
            .as_i64()
            .ok_or_else(|| failed("GitHub's /user has no id"))?;
        let login = str_claim(&user, "login").unwrap_or_default();
        let emails = self.github_get(&api, "/user/emails", bearer).await?;
        let email = emails.as_array().and_then(|list| {
            list.iter()
                .find(|e| e["primary"] == true && e["verified"] == true)
                .and_then(|e| str_claim(e, "email"))
        });
        let mut groups = Vec::new();
        for org in self.github_pages(&api, "/user/orgs", bearer).await? {
            groups.extend(str_claim(&org, "login"));
        }
        for team in self.github_pages(&api, "/user/teams", bearer).await? {
            if let (Some(org), Some(slug)) = (
                str_claim(&team["organization"], "login"),
                str_claim(&team, "slug"),
            ) {
                groups.push(format!("{org}/{slug}"));
            }
        }
        groups.sort();
        groups.dedup();
        groups.truncate(MAX_GROUPS);
        Ok(Identity {
            subject: id.to_string(),
            email,
            name: str_claim(&user, "name").unwrap_or(login),
            groups,
            claims: user,
        })
    }

    /// The numeric id and canonical login of the GitHub user `login`, or `None` if there is
    /// none. Unauthenticated, so it counts against GitHub's per-IP rate limit; it runs only when
    /// an admin saves a binding.
    pub async fn github_user(
        &self,
        api_url: Option<&str>,
        login: &str,
    ) -> Result<Option<(String, String)>> {
        let (_, api) = github_urls(api_url);
        let resp = self
            .http
            .get(format!("{api}/users/{login}"))
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(unreachable)?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(unreachable(format!(
                "GitHub /users/{login}: {}",
                resp.status()
            )));
        }
        let user: Value = resp.json().await.map_err(unreachable)?;
        let id = user["id"]
            .as_i64()
            .ok_or_else(|| unreachable(format!("GitHub /users/{login} has no id")))?;
        let login = str_claim(&user, "login").unwrap_or_else(|| login.to_string());
        Ok(Some((id.to_string(), login)))
    }

    async fn github_get(&self, api: &str, path: &str, bearer: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{api}{path}"))
            .bearer_auth(bearer)
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(unreachable)?;
        if !resp.status().is_success() {
            return Err(failed(format!("GitHub {path}: {}", resp.status())));
        }
        resp.json().await.map_err(unreachable)
    }

    /// Up to [`MAX_GROUPS`] items of a paged GitHub list.
    async fn github_pages(&self, api: &str, path: &str, bearer: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1..=MAX_GROUPS.div_ceil(GITHUB_PAGE) {
            let path = format!("{path}?per_page={GITHUB_PAGE}&page={page}");
            let items = match self.github_get(api, &path, bearer).await? {
                Value::Array(a) => a,
                _ => return Err(failed(format!("GitHub {path}: not a list"))),
            };
            let last = items.len() < GITHUB_PAGE;
            all.extend(items);
            if last {
                break;
            }
        }
        Ok(all)
    }
}

/// The issuer URL of an OIDC kind.
fn issuer(kind: &ProviderKind) -> String {
    match kind {
        ProviderKind::Oidc { issuer, .. } => issuer.clone(),
        ProviderKind::Entra {
            tenant, authority, ..
        } => format!(
            "{}/{tenant}/v2.0",
            authority
                .as_deref()
                .unwrap_or(ENTRA_AUTHORITY)
                .trim_end_matches('/')
        ),
        ProviderKind::Github { .. } => String::new(),
    }
}

/// The scopes every sign-in of `kind` asks for; `openid` is implied for OIDC kinds.
fn scopes(kind: &ProviderKind) -> Vec<String> {
    let s: &[&str] = match kind {
        ProviderKind::Github { .. } => &["read:user", "user:email", "read:org"],
        _ => &["profile", "email"],
    };
    s.iter().map(|s| s.to_string()).collect()
}

/// GitHub's web and API roots: github.com, or a GitHub Enterprise Server whose API lives at
/// `{web}/api/v3`.
fn github_urls(api_url: Option<&str>) -> (String, String) {
    match api_url {
        None => ("https://github.com".into(), "https://api.github.com".into()),
        Some(api) => {
            let api = api.trim_end_matches('/');
            let web = api.strip_suffix("/api/v3").unwrap_or(api);
            (web.to_string(), api.to_string())
        }
    }
}

type GithubClient = BasicClient<
    oauth2::EndpointSet,
    oauth2::EndpointNotSet,
    oauth2::EndpointNotSet,
    oauth2::EndpointNotSet,
    oauth2::EndpointSet,
>;

fn github_client(reg: &Registration<'_>, web: &str) -> Result<GithubClient> {
    let auth = AuthUrl::new(format!("{web}/login/oauth/authorize")).map_err(unreachable)?;
    let token = TokenUrl::new(format!("{web}/login/oauth/access_token")).map_err(unreachable)?;
    Ok(
        BasicClient::new(ClientId::new(reg.provider.spec.client_id.clone()))
            .set_client_secret(ClientSecret::new(reg.secret.to_string()))
            .set_auth_uri(auth)
            .set_token_uri(token),
    )
}

/// The payload of a compact JWT, as JSON. Only for tokens already verified.
fn jwt_payload(jwt: &str) -> Result<Value> {
    let part = jwt
        .split('.')
        .nth(1)
        .ok_or_else(|| failed("the ID token isn't a JWT"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(part.trim_end_matches('='))
        .map_err(failed)?;
    serde_json::from_slice(&bytes).map_err(failed)
}

fn str_claim(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A claim that is a string or a list of strings.
fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_enterprise_urls() {
        assert_eq!(
            github_urls(None),
            ("https://github.com".into(), "https://api.github.com".into())
        );
        assert_eq!(
            github_urls(Some("https://ghe.example.com/api/v3/")),
            (
                "https://ghe.example.com".into(),
                "https://ghe.example.com/api/v3".into()
            )
        );
    }

    #[test]
    fn entra_issuer_is_per_tenant() {
        let kind = ProviderKind::Entra {
            tenant: "9188040d-6c67-4c5b-b112-36a304b66dad".into(),
            authority: None,
            graph_url: None,
        };
        assert_eq!(
            issuer(&kind),
            "https://login.microsoftonline.com/9188040d-6c67-4c5b-b112-36a304b66dad/v2.0"
        );
    }

    #[test]
    fn claims_read_strings_and_lists() {
        let v = serde_json::json!({"a": "x", "b": ["y", 1, "z"], "c": ""});
        assert_eq!(strings(&v["a"]), ["x"]);
        assert_eq!(strings(&v["b"]), ["y", "z"]);
        assert_eq!(str_claim(&v, "c"), None);
    }
}
