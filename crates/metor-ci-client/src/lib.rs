//! Typed client for the metor-ci HTTP and WebSocket API.
//!
//! Wire types live in [`metor_ci_types::api`]; this crate only moves them. A [`Client`] is a
//! cheap handle to one server; [`Client::jobs`] and [`Client::runners`] give typed collection
//! access ([`Api`]), [`Client::logs`] the log endpoints of one task ([`LogsApi`]).
#![forbid(unsafe_code)]

mod api;
mod backoff;
mod error;
mod logs;
mod time;
#[cfg(not(target_family = "wasm"))]
pub mod tls;
#[cfg(not(target_family = "wasm"))]
mod upload;
mod watch;
mod ws;

use std::sync::Arc;
use std::time::Duration;

use metor_ci_types::api::{
    AuthProviders, PageParams, Ref, Resource, ServerInfo, SessionFilter, SessionList, routes,
};
use metor_ci_types::{
    IdentityProvider, Job, JobId, Queue, RoleBinding, Runner, SessionId, TaskKey, Webhook,
};
use reqwest::{Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use url::Url;

pub use api::{Api, CreateJobOutcome, EntryOutcome, Mutate, ProjectApi};
pub use backoff::Backoff;
pub use error::{Error, Result};
pub use logs::LogsApi;
pub use watch::{ListWatchEvent, WatchStream, WatchUpdate};

/// Environment variable holding the server URL for [`Client::from_env`].
pub const ENV_API_URL: &str = "METOR_CI_API_URL";
/// Environment variable holding the bearer token for [`Client::from_env`].
pub const ENV_TOKEN: &str = "METOR_CI_TOKEN";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(target_family = "wasm"))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A cheap-to-clone handle to one metor-ci server.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    /// The server URL including the `/api/v1` prefix, without a trailing slash.
    base: String,
    token: Option<String>,
    /// Set on wasm, whose HTTP client has no timeout of its own.
    request_timeout: Option<Duration>,
    /// The websocket's TLS: the platform's roots and the extra CAs (D194).
    #[cfg(not(target_family = "wasm"))]
    ws_tls: Arc<rustls::ClientConfig>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.inner.base)
            .finish_non_exhaustive()
    }
}

/// Configures a [`Client`]; see [`Client::builder`].
pub struct ClientBuilder {
    base_url: String,
    token: Option<String>,
    timeout: Duration,
    user_agent: String,
    http: Option<reqwest::Client>,
    /// CAs to trust besides the platform's.
    #[cfg(not(target_family = "wasm"))]
    ca_certs: Vec<tls::Certificate>,
}

impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("base_url", &self.base_url)
            .field("has_token", &self.token.is_some())
            .field("timeout", &self.timeout)
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

impl ClientBuilder {
    /// Sets the bearer token (a base64 biscuit) sent on every request and WebSocket upgrade.
    #[must_use]
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Sets the per-request timeout for plain HTTP calls (default 30 s). Ignored with
    /// [`Self::http_client`].
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the `User-Agent` header. Ignored with [`Self::http_client`].
    #[must_use]
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = ua.into();
        self
    }

    /// Trusts `certs` besides the platform's roots, for plain requests and websockets alike
    /// (D193). A preconfigured [`Self::http_client`] keeps its own trust for plain requests.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn ca_certs(mut self, certs: impl IntoIterator<Item = tls::Certificate>) -> Self {
        self.ca_certs.extend(certs);
        self
    }

    /// Uses a preconfigured reqwest client instead of building one.
    #[must_use]
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = Some(http);
        self
    }

    /// Validates the URL and builds the client.
    pub fn build(self) -> Result<Client> {
        #[cfg(not(target_family = "wasm"))]
        install_crypto_provider();
        let mut url = Url::parse(&self.base_url)?;
        url.set_query(None);
        url.set_fragment(None);
        let mut base = url.as_str().trim_end_matches('/').to_string();
        if !base.ends_with(routes::PREFIX) {
            base.push_str(routes::PREFIX);
        }
        // The browser's fetch has no client-wide timeout, so wasm builds set it per request.
        let (http, request_timeout) = match self.http {
            Some(h) => (h, None),
            #[cfg(not(target_family = "wasm"))]
            None => (
                default_http(self.timeout, self.user_agent, &self.ca_certs)?,
                None,
            ),
            #[cfg(target_family = "wasm")]
            None => (
                default_http(self.timeout, self.user_agent)?,
                Some(self.timeout),
            ),
        };
        #[cfg(not(target_family = "wasm"))]
        let ws_tls = tls::ws_config(&self.ca_certs)?;
        Ok(Client {
            inner: Arc::new(Inner {
                http,
                base,
                token: self.token,
                request_timeout,
                #[cfg(not(target_family = "wasm"))]
                ws_tls,
            }),
        })
    }
}

/// The HTTP client [`ClientBuilder::build`] makes when none is given.
#[cfg(not(target_family = "wasm"))]
fn default_http(
    timeout: Duration,
    user_agent: String,
    ca_certs: &[tls::Certificate],
) -> Result<reqwest::Client> {
    install_crypto_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(user_agent);
    if !ca_certs.is_empty() {
        let certs = ca_certs
            .iter()
            .map(|c| reqwest::Certificate::from_der(c.as_ref()))
            .collect::<reqwest::Result<Vec<_>>>()
            .map_err(|e| Error::BadCa(e.to_string()))?;
        builder = builder.tls_certs_merge(certs);
    }
    Ok(builder.build()?)
}

/// The HTTP client [`ClientBuilder::build`] makes when none is given. Timeouts are set per
/// request; see [`Client::request`].
#[cfg(target_family = "wasm")]
fn default_http(_timeout: Duration, user_agent: String) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().user_agent(user_agent).build()
}

/// Installs aws-lc-rs as the process rustls provider, so the first `wss://` connect cannot panic
/// when several providers are compiled in.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn install_crypto_provider() {
    use std::sync::Once;

    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

impl Client {
    /// A client for `base_url` (the server root, or `…/api/v1`) authenticating with `token`.
    pub fn new(base_url: impl AsRef<str>, token: impl Into<String>) -> Result<Self> {
        Self::builder(base_url).token(token).build()
    }

    /// Starts configuring a client.
    pub fn builder(base_url: impl AsRef<str>) -> ClientBuilder {
        ClientBuilder {
            base_url: base_url.as_ref().to_string(),
            token: None,
            timeout: DEFAULT_TIMEOUT,
            user_agent: concat!("metor-ci-client/", env!("CARGO_PKG_VERSION")).into(),
            http: None,
            #[cfg(not(target_family = "wasm"))]
            ca_certs: Vec::new(),
        }
    }

    /// The same server and connection pool, authenticating with `token` instead. The runner
    /// uploads a task's outputs with the task's job token this way.
    #[must_use]
    pub fn with_token(&self, token: impl Into<String>) -> Self {
        let i = &self.inner;
        Client {
            inner: Arc::new(Inner {
                http: i.http.clone(),
                base: i.base.clone(),
                token: Some(token.into()),
                request_timeout: i.request_timeout,
                #[cfg(not(target_family = "wasm"))]
                ws_tls: i.ws_tls.clone(),
            }),
        }
    }

    /// Builds a client from [`ENV_API_URL`] and [`ENV_TOKEN`]. Job scope travels in the token.
    pub fn from_env() -> Result<Self> {
        let var = |k: &'static str| std::env::var(k).map_err(|_| Error::MissingEnv(k));
        Self::new(var(ENV_API_URL)?, var(ENV_TOKEN)?)
    }

    /// One project's jobs, specs, webhooks and queues, on its nested routes (D165). Creates and
    /// lookups by name go through here.
    pub fn project(&self, name: &str) -> ProjectApi {
        ProjectApi {
            client: self.clone(),
            prefix: routes::project_prefix(name),
        }
    }

    /// The projects collection.
    pub fn projects(&self) -> Api<metor_ci_types::Project> {
        self.api()
    }

    /// Every project's jobs, by id or in lists that span projects. Creating a job takes a
    /// [`project`](Self::project).
    pub fn jobs(&self) -> Api<Job> {
        self.api()
    }

    /// The artifacts collection: files, test reports and annotations (plan 20).
    pub fn artifacts(&self) -> Api<metor_ci_types::Artifact> {
        self.api()
    }

    /// The runners collection.
    pub fn runners(&self) -> Api<Runner> {
        self.api()
    }

    /// The queues collection.
    pub fn queues(&self) -> Api<Queue> {
        self.api()
    }

    /// The webhooks collection.
    pub fn webhooks(&self) -> Api<Webhook> {
        self.api()
    }

    /// The JobSpecs collection.
    pub fn job_specs(&self) -> Api<metor_ci_types::spec::JobSpec> {
        self.api()
    }

    /// The identity providers collection.
    pub fn identity_providers(&self) -> Api<IdentityProvider> {
        self.api()
    }

    /// The role bindings collection.
    pub fn role_bindings(&self) -> Api<RoleBinding> {
        self.api()
    }

    /// The server root, without the API prefix.
    pub fn root_url(&self) -> &str {
        self.inner
            .base
            .strip_suffix(routes::PREFIX)
            .unwrap_or(&self.inner.base)
    }

    /// The URL outside services post deliveries to: `/hooks/{project}/{name}` at the server
    /// root.
    pub fn hook_url(&self, project: &str, name: &str) -> String {
        format!("{}{}", self.root_url(), routes::hook_path(project, name))
    }

    /// Returns the URL where a browser starts signing in through `provider`, returning to
    /// `return_to`.
    pub fn login_url(&self, provider: &str, return_to: &str) -> String {
        let mut url = format!(
            "{}/auth/{}/login",
            self.root_url(),
            Ref::<IdentityProvider>::Name(provider.into())
        );
        url.push_str("?return_to=");
        url.extend(url::form_urlencoded::byte_serialize(return_to.as_bytes()));
        url
    }

    /// `GET /.well-known/openid-configuration` at the server root, without a token: the ID token
    /// issuer's discovery document (plan 23).
    pub async fn openid_configuration(&self) -> Result<metor_ci_types::id_token::OidcDiscovery> {
        let url = format!("{}{}", self.root_url(), routes::OPENID_CONFIGURATION);
        self.send(self.unauthenticated(Method::GET, &url)).await
    }

    /// `GET /.well-known/jwks` at the server root, without a token: the keys ID tokens are
    /// signed with.
    pub async fn jwks(&self) -> Result<metor_ci_types::id_token::Jwks> {
        let url = format!("{}{}", self.root_url(), routes::JWKS);
        self.send(self.unauthenticated(Method::GET, &url)).await
    }

    /// `GET /auth/providers`, without a token: what the sign-in page offers.
    pub async fn auth_providers(&self) -> Result<AuthProviders> {
        let req = self.unauthenticated(Method::GET, &self.url("/auth/providers"));
        self.send(req).await
    }

    /// `GET /sessions`: every session for admins, the caller's own otherwise.
    pub async fn sessions(&self, f: &SessionFilter, page: &PageParams) -> Result<SessionList> {
        let req = self.request(Method::GET, "/sessions").query(f).query(page);
        self.send(req).await
    }

    /// `DELETE /sessions/{id}`: revokes a session.
    pub async fn revoke_session(&self, id: SessionId) -> Result<()> {
        self.send_empty(self.request(Method::DELETE, &format!("/sessions/{id}")))
            .await
    }

    /// `DELETE /sessions/self`: signs the caller's session out.
    pub async fn sign_out(&self) -> Result<()> {
        self.send_empty(self.request(Method::DELETE, "/sessions/self"))
            .await
    }

    /// Any resource collection.
    pub fn api<R: Resource>(&self) -> Api<R> {
        Api::new(self.clone(), String::new())
    }

    /// Logs of one task.
    pub fn logs(&self, job: JobId, task: TaskKey) -> LogsApi {
        LogsApi::new(self.clone(), job, task)
    }

    /// `GET /info`: server limits, clock and who the token says the caller is.
    pub async fn info(&self) -> Result<ServerInfo> {
        self.send(self.request(Method::GET, routes::INFO)).await
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.inner.base)
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.inner.token.as_deref()
    }

    /// A request to an absolute URL without the bearer token.
    pub(crate) fn unauthenticated(&self, method: Method, url: &str) -> RequestBuilder {
        let req = self.inner.http.request(method, url);
        match self.inner.request_timeout {
            Some(t) => req.timeout(t),
            None => req,
        }
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut req = self.inner.http.request(method, self.url(path));
        if let Some(t) = self.inner.request_timeout {
            req = req.timeout(t);
        }
        match &self.inner.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    /// Builds a URL with query strings the same way requests do.
    pub(crate) fn url_with_query(&self, path: &str, q: &[&dyn ErasedQuery]) -> Result<Url> {
        let mut req = self.inner.http.get(self.url(path));
        for part in q {
            req = part.apply(req);
        }
        Ok(req.build()?.url().clone())
    }

    pub(crate) async fn send<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let body = success_body(req.send().await?).await?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// Like `send`, also returning the success status, for endpoints whose 2xx codes differ in
    /// body type.
    pub(crate) async fn send_status(
        &self,
        req: RequestBuilder,
    ) -> Result<(reqwest::StatusCode, Vec<u8>)> {
        let resp = req.send().await?;
        let status = resp.status();
        Ok((status, success_body(resp).await?))
    }

    pub(crate) async fn send_empty(&self, req: RequestBuilder) -> Result<()> {
        success_body(req.send().await?).await.map(drop)
    }
}

/// A `Serialize` query part, object-safe so query lists can mix types.
pub(crate) trait ErasedQuery {
    fn apply(&self, req: RequestBuilder) -> RequestBuilder;
}

impl<T: serde::Serialize> ErasedQuery for T {
    fn apply(&self, req: RequestBuilder) -> RequestBuilder {
        req.query(self)
    }
}

/// The body of a 2xx response; anything else becomes an error.
async fn success_body(resp: Response) -> Result<Vec<u8>> {
    let status = resp.status();
    let body = resp.bytes().await?;
    if status.is_success() {
        Ok(body.to_vec())
    } else {
        Err(Error::from_response(status, &body))
    }
}
