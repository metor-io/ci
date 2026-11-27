//! Typed client for the metor-ci HTTP/WebSocket API (plan 02 §9).
//!
//! Wire types live in [`metor_ci_types::api`]; this crate only moves them.
#![forbid(unsafe_code)]

mod api;
mod backoff;
mod error;
mod logs;
mod watch;
mod ws;

use std::sync::{Arc, Once};
use std::time::Duration;

use metor_ci_types::api::{ApiError, ServerInfo, routes};
use metor_ci_types::{Job, JobId, Runner, TaskKey};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

pub use api::{Api, Mutate};
pub use error::{Error, Result};
pub use logs::LogsApi;
pub use watch::{ListWatchEvent, WatchStream};

/// Environment variable holding the server URL for [`Client::from_env`].
pub const ENV_API_URL: &str = "METOR_CI_API_URL";
/// Environment variable holding the bearer token for [`Client::from_env`].
pub const ENV_TOKEN: &str = "METOR_CI_TOKEN";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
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
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.inner.base)
            .finish_non_exhaustive()
    }
}

/// Configures a [`Client`]; see [`Client::builder`].
#[derive(Debug)]
pub struct ClientBuilder {
    base_url: String,
    token: Option<String>,
    timeout: Duration,
    user_agent: String,
    http: Option<reqwest::Client>,
}

impl ClientBuilder {
    /// The bearer token (a base64 biscuit) sent on every request and WebSocket upgrade.
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Per-request timeout for plain HTTP calls (default 30 s). Ignored with [`Self::http_client`].
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The `User-Agent` header. Ignored with [`Self::http_client`].
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = ua.into();
        self
    }

    /// Uses a preconfigured reqwest client instead of building one.
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = Some(http);
        self
    }

    /// Validates the URL and builds the client.
    pub fn build(self) -> Result<Client> {
        install_crypto_provider();
        let mut url = Url::parse(&self.base_url)?;
        url.set_query(None);
        url.set_fragment(None);
        let mut base = url.as_str().trim_end_matches('/').to_string();
        if !base.ends_with(routes::PREFIX) {
            base.push_str(routes::PREFIX);
        }
        let http = match self.http {
            Some(h) => h,
            None => reqwest::Client::builder()
                .timeout(self.timeout)
                .connect_timeout(CONNECT_TIMEOUT)
                .user_agent(self.user_agent)
                .build()
                .map_err(Error::from_reqwest)?,
        };
        Ok(Client {
            inner: Arc::new(Inner {
                http,
                base,
                token: self.token,
            }),
        })
    }
}

/// Installs aws-lc-rs as the process rustls provider so the first `wss://` connect can't panic
/// when several providers are compiled in.
fn install_crypto_provider() {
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
        }
    }

    /// Builds a client from [`ENV_API_URL`] and [`ENV_TOKEN`]. Job scope travels in the token.
    pub fn from_env() -> Result<Self> {
        let var = |k: &'static str| std::env::var(k).map_err(|_| Error::MissingEnv(k));
        Self::new(var(ENV_API_URL)?, var(ENV_TOKEN)?)
    }

    /// The jobs collection.
    pub fn jobs(&self) -> Api<Job> {
        self.api()
    }

    /// The runners collection.
    pub fn runners(&self) -> Api<Runner> {
        self.api()
    }

    /// Any resource collection.
    pub fn api<R: metor_ci_types::api::Resource>(&self) -> Api<R> {
        Api::new(self.clone())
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

    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let req = self.inner.http.request(method, self.url(path));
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
        Ok(req.build().map_err(Error::from_reqwest)?.url().clone())
    }

    pub(crate) async fn send<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let body = checked(req.send().await.map_err(Error::from_reqwest)?).await?;
        Ok(serde_json::from_slice(&body)?)
    }

    pub(crate) async fn send_empty(&self, req: RequestBuilder) -> Result<()> {
        checked(req.send().await.map_err(Error::from_reqwest)?)
            .await
            .map(drop)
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

/// Returns the body of a 2xx response, or maps the error body.
async fn checked(resp: Response) -> Result<Vec<u8>> {
    let status = resp.status();
    let body = resp.bytes().await.map_err(Error::from_reqwest)?;
    if status.is_success() {
        return Ok(body.to_vec());
    }
    Err(error_from_body(status, &body))
}

pub(crate) fn error_from_body(status: StatusCode, body: &[u8]) -> Error {
    match serde_json::from_slice::<ApiError>(body) {
        Ok(error) => Error::Api {
            status: status.as_u16(),
            error,
        },
        Err(_) => Error::Unexpected {
            status: status.as_u16(),
            body: String::from_utf8_lossy(body).into_owned(),
        },
    }
}
