//! Per-invocation context: resolved settings, the printer and the client.
//!
//! Precedence for every setting is flag or environment, then the config file, then the
//! built-in default; each resolver also reports which of those won, for `config show`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use futures_util::TryStreamExt;
use metor_ci_client::{Client, ProjectApi};
use metor_ci_types::api::{Order, ProjectFilter, RunnerFilter};
use metor_ci_types::{DEFAULT_PROJECT, JobId, ProjectId, RunnerId};
use url::Url;

use crate::config::{self, ConfigError, ENV_JOB_ID};
use crate::output::Printer;
use crate::{CliConfig, GlobalOpts, Result};

/// Where a setting came from, for `config show`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Flag,
    Env,
    File,
    /// The session token `auth login` saved.
    Session,
    Default,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::File => "config file",
            Self::Session => "auth login",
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
            let src = if self.global.api_url_from_env {
                Source::Env
            } else {
                Source::Flag
            };
            return (u.clone(), src);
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

    /// The bearer token: `--token-file`, then `$METOR_CI_TOKEN`, then a configured `token_path`,
    /// then the session from `auth login`, then the default token path, each if it exists.
    pub fn token(&self) -> Result<Option<(String, Source)>> {
        let read = |path: PathBuf| {
            std::fs::read_to_string(&path)
                .map(|s| s.trim().to_string())
                .map_err(|source| ConfigError::TokenUnreadable { path, source })
        };
        if let Some(f) = &self.global.token_file {
            return Ok(Some((read(f.clone())?, Source::Flag)));
        }
        if let Ok(t) = std::env::var(metor_ci_client::ENV_TOKEN)
            && !t.trim().is_empty()
        {
            return Ok(Some((t.trim().to_string(), Source::Env)));
        }
        let (path, src) = self.token_path();
        let session = config::session_token_path();
        let candidates = match src {
            Source::File => [(path, Source::File), (session, Source::Session)],
            _ => [(session, Source::Session), (path, src)],
        };
        for (path, src) in candidates {
            if path.exists() {
                let t = read(path)?;
                if !t.is_empty() {
                    return Ok(Some((t, src)));
                }
            }
        }
        Ok(None)
    }

    /// The project commands act in (D167): `--project`, then `$METOR_CI_PROJECT` (which the
    /// runner sets in every task), then the config file, then `default`.
    pub fn project(&self) -> (String, Source) {
        if let Some(p) = &self.global.project {
            let src = if self.global.project_from_env {
                Source::Env
            } else {
                Source::Flag
            };
            return (p.clone(), src);
        }
        match &self.cfg.project {
            Some(p) => (p.clone(), Source::File),
            None => (DEFAULT_PROJECT.to_owned(), Source::Default),
        }
    }

    /// The resolved project's collections on `client`.
    pub fn in_project(&self, client: &Client) -> ProjectApi {
        client.project(&self.project().0)
    }

    /// Splits a `project/name` reference (D160) into the project's collections and the bare
    /// name. A reference without a project uses the resolved one; an id stays as it is.
    pub fn locate<'r>(&self, client: &Client, r: &'r str) -> (ProjectApi, &'r str) {
        match r.split_once('/') {
            Some((project, name)) => (client.project(project), name),
            None => (self.in_project(client), r),
        }
    }

    /// A client for the resolved URL with no token, for sign-in.
    pub fn anonymous_client(&self) -> Result<Client> {
        Ok(Client::builder(self.api_url().0.as_str())
            .user_agent(concat!("metor-ci/", env!("CARGO_PKG_VERSION")))
            .build()?)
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

    /// The job this process runs inside: `$METOR_CI_JOB_ID`, else a job token's scope.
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

    /// Project names by id, for tables. Best effort: failures yield an empty map.
    pub async fn project_names(&self, client: &Client) -> HashMap<ProjectId, String> {
        client
            .projects()
            .list_all(ProjectFilter::default(), Order::Asc)
            .map_ok(|p| (p.id, p.name))
            .try_collect()
            .await
            .unwrap_or_default()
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
