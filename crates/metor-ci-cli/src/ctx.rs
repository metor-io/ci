//! Per-invocation context: resolved settings, the printer and the client.
//!
//! Precedence for every setting is flag or environment, then the config file, then the
//! built-in default; each resolver also reports which of those won, for `config show`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use futures_util::TryStreamExt;
use metor_ci_client::Client;
use metor_ci_types::api::{Order, RunnerFilter};
use metor_ci_types::{JobId, RunnerId};
use url::Url;

use crate::config::{self, ConfigError, ENV_JOB_ID};
use crate::output::Printer;
use crate::{CliConfig, GlobalOpts, Result};

pub const ENV_TOKEN: &str = metor_ci_client::ENV_TOKEN;

/// Where a setting came from, for `config show`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Flag,
    Env,
    File,
    Default,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::File => "config file",
            Self::Default => "default",
        }
    }
}

/// Everything a command needs besides its own arguments.
pub struct Ctx {
    pub p: Printer,
    pub global: GlobalOpts,
    pub cfg: CliConfig,
    /// The config file in use, if one was found.
    pub config_path: Option<PathBuf>,
    interactive: bool,
}

impl Ctx {
    pub fn new(global: GlobalOpts, cfg: CliConfig, config_path: Option<PathBuf>) -> Self {
        let p = Printer::detect(global.explicit_format(&cfg), global.color_choice(&cfg));
        let interactive =
            !global.no_input && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        Self {
            p,
            global,
            cfg,
            config_path,
            interactive,
        }
    }

    /// Whether prompts may be shown.
    pub fn interactive(&self) -> bool {
        self.interactive
    }

    /// The API URL (flag/env, then file, then default) and its source.
    pub fn api_url(&self) -> (Url, Source) {
        if let Some(u) = &self.global.api_url {
            // clap fills this from METOR_CI_API_URL too; tell them apart for `config show`.
            let from_env = std::env::var(metor_ci_client::ENV_API_URL)
                .ok()
                .and_then(|v| Url::parse(&v).ok())
                .is_some_and(|v| &v == u);
            return (u.clone(), if from_env { Source::Env } else { Source::Flag });
        }
        match &self.cfg.api_url {
            Some(u) => (u.clone(), Source::File),
            None => (
                Url::parse(config::DEFAULT_API_URL).expect("the default URL is valid"),
                Source::Default,
            ),
        }
    }

    /// Where `save-token` writes and where the token is read from by default.
    pub fn token_path(&self) -> (PathBuf, Source) {
        match &self.cfg.token_path {
            Some(p) => (config::expand_tilde(p), Source::File),
            None => (config::config_dir().join("token"), Source::Default),
        }
    }

    /// The bearer token: `--token-file`, then `$METOR_CI_TOKEN`, then `token_path` if it exists.
    pub fn token(&self) -> Result<Option<(String, Source)>> {
        let read = |path: PathBuf| {
            std::fs::read_to_string(&path)
                .map(|s| s.trim().to_string())
                .map_err(|source| ConfigError::TokenUnreadable { path, source })
        };
        if let Some(f) = &self.global.token_file {
            return Ok(Some((read(f.clone())?, Source::Flag)));
        }
        if let Ok(t) = std::env::var(ENV_TOKEN)
            && !t.trim().is_empty()
        {
            return Ok(Some((t.trim().to_string(), Source::Env)));
        }
        let (path, src) = self.token_path();
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some((read(path)?, src)).filter(|(t, _)| !t.is_empty()))
    }

    /// A client for the resolved URL and token.
    pub fn client(&self) -> Result<Client> {
        let mut b = Client::builder(self.api_url().0.as_str())
            .user_agent(concat!("metor-ci/", env!("CARGO_PKG_VERSION")));
        if let Some((t, _)) = self.token()? {
            b = b.token(t);
        }
        Ok(b.build()?)
    }

    /// The job this process runs inside (D8): `$METOR_CI_JOB_ID`, else a job token's scope.
    pub fn ambient_job(&self) -> Option<JobId> {
        if let Some(id) = std::env::var(ENV_JOB_ID).ok().and_then(|v| v.parse().ok()) {
            return Some(id);
        }
        let (token, _) = self.token().ok()??;
        metor_ci_auth::TokenInfo::inspect(&token)
            .ok()?
            .job_scope
            .map(JobId)
    }

    /// Runner names by id, for tables. Best effort: failures yield an empty map.
    pub async fn runner_names(&self, client: &Client) -> HashMap<RunnerId, String> {
        client
            .runners()
            .list_all(RunnerFilter::default(), Order::Asc)
            .map_ok(|r| (r.id, r.name))
            .try_collect()
            .await
            .unwrap_or_default()
    }
}
