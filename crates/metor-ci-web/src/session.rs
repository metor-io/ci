//! Who the app talks to and as whom: the API URL, the token, and what `/info` said.

use chrono::{DateTime, TimeDelta, Utc};
use gpui::{App, BorrowAppContext, Global};
use metor_ci_client::{Client, Error};
use metor_ci_types::api::{CallerInfo, ServerInfo};
use metor_ci_types::{DeriveCtx, GrantRole, JobId, RunnerId};

use crate::platform;

const TOKEN_KEY: &str = "metor-ci.token";
const API_URL_KEY: &str = "metor-ci.api-url";

/// The connection to the server, held as a [`Global`].
///
/// With no token the app shows the login page on every route. A 401 from any call goes through
/// [`Session::expire`], which drops the token and returns to login.
pub struct Session {
    /// The server root, such as `https://ci.example.com`.
    pub api_url: String,
    token: Option<String>,
    client: Option<Client>,
    /// `/info` as of sign-in.
    pub info: Option<ServerInfo>,
    /// `/healthz` as last checked.
    pub health: Option<Health>,
    /// The server clock minus the local clock, measured from `/info`.
    clock_skew: TimeDelta,
    /// Why the last session ended, for the sign-in page.
    pub notice: Option<String>,
    /// Incremented on every sign-in and sign-out so stale background tasks ignore old sessions.
    generation: u64,
}

impl Global for Session {}

/// What `GET /healthz` reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    /// `ok`, `degraded` or `down`.
    pub status: String,
    /// Watch delivery is held back by a long transaction.
    pub watch_stalled: bool,
}

impl Session {
    /// The session saved in `localStorage`; the API URL defaults to the page's origin.
    pub fn load() -> Self {
        let api_url = platform::load(API_URL_KEY).unwrap_or_else(platform::origin);
        let token = platform::load(TOKEN_KEY);
        let mut session = Self {
            api_url,
            token: None,
            client: None,
            info: None,
            health: None,
            clock_skew: TimeDelta::zero(),
            notice: None,
            generation: 0,
        };
        if let Some(token) = token {
            session.set_token(token);
        }
        session
    }

    /// A session for `api_url` and `token` that is not saved, for tests.
    pub fn with_token(api_url: impl Into<String>, token: impl Into<String>) -> Self {
        let mut session = Self {
            api_url: api_url.into(),
            token: None,
            client: None,
            info: None,
            health: None,
            clock_skew: TimeDelta::zero(),
            notice: None,
            generation: 0,
        };
        session.set_token(token.into());
        session
    }

    fn set_token(&mut self, token: String) {
        self.client = Client::new(&self.api_url, &token).ok();
        self.token = Some(token);
    }

    /// The client for the signed-in token.
    pub fn client(&self) -> Option<&Client> {
        self.client.as_ref()
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub fn is_signed_in(&self) -> bool {
        self.client.is_some()
    }

    /// Whether the token is an admin's, minted or from a sign-in that granted the admin role.
    pub fn is_admin(&self) -> bool {
        self.info.as_ref().is_some_and(|info| match &info.caller {
            CallerInfo::Admin => true,
            CallerInfo::Session { grant, .. } => grant.role == Some(GrantRole::Admin),
            _ => false,
        })
    }

    /// Whether the token came from signing in through an identity provider.
    pub fn is_session(&self) -> bool {
        self.info
            .as_ref()
            .is_some_and(|info| matches!(info.caller, CallerInfo::Session { .. }))
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Adopts a token that `/info` accepted, and saves it.
    pub fn sign_in(&mut self, api_url: String, token: String, info: ServerInfo) {
        if api_url != platform::origin() {
            platform::save(API_URL_KEY, &api_url);
        } else {
            platform::remove(API_URL_KEY);
        }
        platform::save(TOKEN_KEY, &token);
        self.generation = self.generation.wrapping_add(1);
        self.notice = None;
        self.health = None;
        self.api_url = api_url;
        self.set_token(token);
        self.set_info(info);
    }

    /// Records `/info`, including the clock skew it implies.
    pub fn set_info(&mut self, info: ServerInfo) {
        self.clock_skew = info.now - platform::now();
        self.info = Some(info);
    }

    /// Forgets the token, here and in `localStorage`.
    pub fn sign_out(&mut self) {
        platform::remove(TOKEN_KEY);
        self.generation = self.generation.wrapping_add(1);
        self.token = None;
        self.client = None;
        self.info = None;
        self.health = None;
        self.clock_skew = TimeDelta::zero();
    }

    /// Signs out if `error` says the token is no longer accepted. Returns whether it did.
    pub fn expire(error: &Error, cx: &mut App) -> bool {
        if !is_unauthorized(error) {
            return false;
        }
        cx.update_global::<Self, _>(|session, _| {
            if session.is_session() {
                session.notice = Some("Your session has expired. Sign in again.".into());
            }
            session.sign_out();
        });
        true
    }

    /// The server's clock, from the local one and the skew measured at sign-in.
    pub fn now(&self) -> DateTime<Utc> {
        platform::now() + self.clock_skew
    }

    pub fn clock_skew(&self) -> TimeDelta {
        self.clock_skew
    }

    /// What recomputing `derived` fields needs.
    pub fn derive_ctx(&self) -> DeriveCtx {
        let stale = self
            .info
            .as_ref()
            .map_or(60, |info| info.runner_stale_after_secs);
        DeriveCtx {
            now: self.now(),
            runner_stale_after: TimeDelta::seconds(stale as i64),
        }
    }

    /// The runner a runner token belongs to, if this is one.
    pub fn caller_runner(&self) -> Option<(String, Option<RunnerId>, Option<JobId>)> {
        match &self.info.as_ref()?.caller {
            CallerInfo::Runner {
                name,
                runner_id,
                job_scope,
            } => Some((name.clone(), *runner_id, *job_scope)),
            _ => None,
        }
    }
}

/// Whether `error` is a 401: a missing, expired or rejected token.
pub fn is_unauthorized(error: &Error) -> bool {
    matches!(
        error,
        Error::Api { status: 401, .. } | Error::Unexpected { status: 401, .. }
    )
}

/// The session global.
pub fn session(cx: &App) -> &Session {
    cx.global::<Session>()
}

impl Health {
    /// Fetches `/healthz` in the background and records it in the session. Failures leave the
    /// last submission in place.
    pub fn check(cx: &mut App) {
        let s = session(cx);
        let generation = s.generation();
        let api_url = s.api_url.clone();
        cx.spawn(async move |cx| {
            let Ok(health) = Self::fetch(&api_url).await else {
                return;
            };
            cx.update_global::<Session, _>(|session, _| {
                if session.generation == generation && session.api_url == api_url {
                    session.health = Some(health);
                }
            });
        })
        .detach();
    }

    /// `GET {api_url}/healthz`, which needs no token.
    async fn fetch(api_url: &str) -> Result<Self, reqwest::Error> {
        let url = format!("{}/healthz", api_url.trim_end_matches('/'));
        let body: serde_json::Value = reqwest::get(url).await?.json().await?;
        let field = |key: &str| body.get(key).and_then(|v| v.as_str()).unwrap_or_default();
        Ok(Self {
            status: field("status").to_string(),
            watch_stalled: field("watch") == "stalled",
        })
    }
}
