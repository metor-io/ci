//! A fake identity provider for sign-in tests (plan 10 §9): OIDC discovery, authorize, token and
//! JWKS endpoints that sign real RS256 ID tokens, GitHub's OAuth, `/user*` and `/users/{login}`
//! routes, and Graph's
//! `getMemberObjects`.
//!
//! `/authorize` signs the user in at once and redirects to the callback, so a test drives the
//! whole flow with three GETs and no browser.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Json, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use openidconnect::core::{CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

/// A test-only RSA key. It signs nothing outside tests.
const KEY_PEM: &str = include_str!("mock_idp_key.pem");
const KID: &str = "mock";

/// A running fake provider on 127.0.0.1; stops when dropped.
pub struct MockIdp {
    /// The base URL, such as `http://127.0.0.1:41234`.
    pub url: String,
    state: Arc<Mutex<Mock>>,
    _guard: DropGuard,
}

/// What the provider says about the signed-in user.
#[derive(Default)]
struct Mock {
    /// Claims merged into every ID token (`sub`, `email`, `groups`, `oid`, `tid`, ...).
    claims: Value,
    /// The issuer of the last discovery document served.
    issuer: String,
    github_user: Value,
    github_emails: Value,
    github_orgs: Value,
    github_teams: Value,
    graph_groups: Vec<String>,
    /// Authorization codes not yet exchanged.
    codes: HashMap<String, Pending>,
    access_tokens: Vec<String>,
}

struct Pending {
    client_id: String,
    nonce: Option<String>,
    challenge: Option<String>,
}

impl MockIdp {
    /// Starts the provider with a default user: subject `user-1`, verified email.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(Mock {
            claims: json!({"sub": "user-1", "name": "Ada", "email": "ada@example.com",
                           "email_verified": true}),
            github_user: json!({"id": 583231, "login": "ada", "name": "Ada"}),
            github_emails: json!([{"email": "ada@example.com", "primary": true, "verified": true}]),
            github_orgs: json!([{"login": "metor-io"}]),
            github_teams: json!([{"slug": "core", "organization": {"login": "metor-io"}}]),
            ..Mock::default()
        }));
        let app = Router::new().fallback(route).with_state(state.clone());
        let shutdown = CancellationToken::new();
        let token = shutdown.clone();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move { token.cancelled().await })
                .await
                .ok();
        });
        Self {
            url: format!("http://{addr}"),
            state,
            _guard: shutdown.drop_guard(),
        }
    }

    /// Replaces the claims put in ID tokens.
    pub fn set_claims(&self, claims: Value) {
        self.state.lock().unwrap().claims = claims;
    }

    /// Replaces GitHub's `/user`, orgs and teams.
    pub fn set_github(&self, user: Value, orgs: Value, teams: Value) {
        let mut m = self.state.lock().unwrap();
        m.github_user = user;
        m.github_orgs = orgs;
        m.github_teams = teams;
    }

    /// The groups Graph's `getMemberObjects` returns.
    pub fn set_graph_groups(&self, groups: &[&str]) {
        self.state.lock().unwrap().graph_groups = groups.iter().map(|g| g.to_string()).collect();
    }
}

type Shared = State<Arc<Mutex<Mock>>>;

async fn route(
    State(state): Shared,
    uri: Uri,
    method: axum::http::Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let base = format!(
        "http://{}",
        headers
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
    );
    let path = uri.path();
    let form: HashMap<String, String> = form_urlencoded::parse(&body).into_owned().collect();
    match (method.as_str(), path) {
        ("GET", p) if p.ends_with("/.well-known/openid-configuration") => {
            let issuer = format!(
                "{base}{}",
                p.trim_end_matches("/.well-known/openid-configuration")
            );
            state.lock().unwrap().issuer = issuer.clone();
            Json(json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "jwks_uri": format!("{base}/jwks"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            }))
            .into_response()
        }
        ("GET", "/jwks") => {
            let key = signing_key();
            Json(json!({ "keys": [key.as_verification_key()] })).into_response()
        }
        ("GET", "/authorize" | "/login/oauth/authorize") => authorize(&state, &q),
        ("POST", "/token") => token(&state, &headers, &form, true),
        ("POST", "/login/oauth/access_token") => token(&state, &headers, &form, false),
        ("GET", p) if p.starts_with("/api/v3/users/") => {
            let user = state.lock().unwrap().github_user.clone();
            let login = p.trim_start_matches("/api/v3/users/");
            if user["login"]
                .as_str()
                .is_some_and(|l| l.eq_ignore_ascii_case(login))
            {
                Json(user).into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        ("GET", p) if p.starts_with("/api/v3/") => github(&state, &headers, p),
        ("POST", "/v1.0/me/getMemberObjects") => {
            if !authorized(&state, &headers) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(json!({ "value": state.lock().unwrap().graph_groups })).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn signing_key() -> CoreRsaPrivateSigningKey {
    CoreRsaPrivateSigningKey::from_pem(KEY_PEM, Some(JsonWebKeyId::new(KID.into())))
        .expect("the mock key parses")
}

/// Signs the user in at once and redirects back with a code.
fn authorize(state: &Arc<Mutex<Mock>>, q: &HashMap<String, String>) -> Response {
    let (Some(redirect), Some(st), Some(client_id)) =
        (q.get("redirect_uri"), q.get("state"), q.get("client_id"))
    else {
        return (
            StatusCode::BAD_REQUEST,
            "missing redirect_uri, state or client_id",
        )
            .into_response();
    };
    let code = format!("code-{}", rand::random::<u64>());
    state.lock().unwrap().codes.insert(
        code.clone(),
        Pending {
            client_id: client_id.clone(),
            nonce: q.get("nonce").cloned(),
            challenge: q.get("code_challenge").cloned(),
        },
    );
    let mut url = url::Url::parse(redirect).expect("redirect_uri is a URL");
    url.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", st);
    Redirect::to(url.as_str()).into_response()
}

/// Exchanges a code: checks PKCE, then answers with an access token and, for OIDC, an ID token.
fn token(
    state: &Arc<Mutex<Mock>>,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
    oidc: bool,
) -> Response {
    let bad = |m: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant", "error_description": m})),
        )
            .into_response()
    };
    let mut m = state.lock().unwrap();
    let Some(pending) = form.get("code").and_then(|c| m.codes.remove(c)) else {
        return bad("unknown or used code");
    };
    if headers.get("authorization").is_none() && form.get("client_secret").is_none() {
        return bad("no client authentication");
    }
    if let Some(challenge) = &pending.challenge {
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        if &computed != challenge {
            return bad("PKCE verifier doesn't match");
        }
    }
    let access = format!("at-{}", rand::random::<u64>());
    m.access_tokens.push(access.clone());
    let mut body = json!({"access_token": access, "token_type": "bearer", "expires_in": 300});
    if oidc {
        let now = Utc::now().timestamp();
        let mut claims = m.claims.clone();
        claims["iss"] = json!(m.issuer);
        claims["aud"] = json!(pending.client_id);
        claims["iat"] = json!(now);
        claims["exp"] = json!(now + 300);
        if let Some(n) = pending.nonce {
            claims["nonce"] = json!(n);
        }
        body["id_token"] = json!(jwt(&claims));
    }
    Json(body).into_response()
}

/// A compact RS256 JWT of `claims`.
fn jwt(claims: &Value) -> String {
    let header = json!({"alg": "RS256", "typ": "JWT", "kid": KID});
    let enc = |v: &Value| URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap());
    let input = format!("{}.{}", enc(&header), enc(claims));
    let sig = signing_key()
        .sign(
            &CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
            input.as_bytes(),
        )
        .expect("sign");
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

fn authorized(state: &Arc<Mutex<Mock>>, headers: &HeaderMap) -> bool {
    let bearer = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or_default();
    state
        .lock()
        .unwrap()
        .access_tokens
        .iter()
        .any(|t| t == bearer)
}

/// GitHub's `/user`, `/user/emails`, `/user/orgs` and `/user/teams`, one page each.
fn github(state: &Arc<Mutex<Mock>>, headers: &HeaderMap, path: &str) -> Response {
    if !authorized(state, headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let m = state.lock().unwrap();
    let body = match path {
        "/api/v3/user" => m.github_user.clone(),
        "/api/v3/user/emails" => m.github_emails.clone(),
        "/api/v3/user/orgs" => m.github_orgs.clone(),
        "/api/v3/user/teams" => m.github_teams.clone(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(body).into_response()
}
