//! Per-invocation context: resolved settings, the printer and the client.
//!
//! Precedence for every setting is flag or environment, then the context (D195), then the
//! built-in default; each resolver also reports which of those won, for `config show`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use futures_util::TryStreamExt;
use metor_ci_client::{Client, ProjectApi};
use metor_ci_types::api::{Order, ProjectFilter, RunnerFilter};
use metor_ci_types::{DEFAULT_PROJECT, JobId, ProjectId, RunnerId};
use url::Url;

use metor_ci_client::tls::Certificate;

use crate::config::{self, ConfigError, ContextConfig, ENV_JOB_ID};
use crate::output::Printer;
use crate::{CliConfig, CliError, GlobalOpts, Result};

/// Where a setting came from, for `config show`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Flag,
    Env,
    File,
    /// The selected context.
    Context,
    Default,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::File => "config file",
            Self::Context => "context",
            Self::Default => "default",
        }
    }
}

/// Why `--context` can't be used as given.
#[derive(Clone, Debug)]
enum Unusable {
    Missing(String),
    Mismatch {
        context: String,
        expected: Url,
        given: Url,
    },
}

impl From<Unusable> for ConfigError {
    fn from(u: Unusable) -> Self {
        match u {
            Unusable::Missing(name) => Self::ContextNotFound(name),
            Unusable::Mismatch {
                context,
                expected,
                given,
            } => Self::ContextMismatch {
                context,
                expected,
                given,
            },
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
    /// The selected context and how it was chosen.
    context: Option<(String, ContextConfig, Source)>,
    /// Why the requested context can't be used, raised when a command needs the context.
    /// `auth login` and `auth save-token` name contexts that don't exist yet.
    unusable: Option<Unusable>,
    interactive: bool,
}

impl Ctx {
    /// Resolves the context: `--context` or `$METOR_CI_CONTEXT`, else the one for the URL given
    /// by flag or environment, else `[cli] context`.
    pub fn new(
        global: GlobalOpts,
        cfg: CliConfig,
        config_path: Option<PathBuf>,
    ) -> Self {
        let p = Printer::detect(global.explicit_format(&cfg), global.color_choice(&cfg));
        let interactive =
            !global.no_input && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        let mut unusable = None;
        let context = match (&global.context, &global.api_url) {
            (Some(name), url) => match cfg.contexts.get(name) {
                None => {
                    unusable = Some(Unusable::Missing(name.clone()));
                    None
                }
                Some(context) => match url {
                    Some(url) if !config::same_server(url, &context.api_url) => {
                        unusable = Some(Unusable::Mismatch {
                            context: name.clone(),
                            expected: context.api_url.clone(),
                            given: url.clone(),
                        });
                        None
                    }
                    _ => {
                        let src = if global.context_from_env {
                            Source::Env
                        } else {
                            Source::Flag
                        };
                        Some((name.clone(), context.clone(), src))
                    }
                },
            },
            (None, Some(url)) => cfg
                .contexts
                .iter()
                .find(|(_, c)| config::same_server(url, &c.api_url))
                .map(|(name, c)| (name.clone(), c.clone(), Source::Context)),
            (None, None) => match &cfg.context {
                Some(name) => match cfg.contexts.get(name) {
                    Some(c) => Some((name.clone(), c.clone(), Source::File)),
                    None => {
                        unusable = Some(Unusable::Missing(name.clone()));
                        None
                    }
                },
                None => None,
            },
        };
        if let Some(path) = &config_path
            && cfg.contexts.values().any(|c| c.token.is_some())
            && config::readable_by_others(path)
        {
            p.warn(format!(
                "{} contains tokens and is readable by others; run `chmod 600 {}`",
                path.display(),
                path.display()
            ));
        }
        Self {
            p,
            global,
            cfg,
            config_path,
            context,
            unusable,
            interactive,
        }
    }

    /// The selected context, or why the one asked for can't be used.
    fn selected(&self) -> Result<Option<&ContextConfig>> {
        if let Some(u) = &self.unusable {
            return Err(ConfigError::from(u.clone()).into());
        }
        Ok(self.context.as_ref().map(|(_, c, _)| c))
    }

    /// The context `auth login` and `auth save-token` write (D197) and its settings so far:
    /// `--context`, else the context for the URL given, else a new one named after its host,
    /// else the current context. A context pointed at another server starts over, keeping
    /// only its project, since its token and CA were the old server's.
    pub fn login_target(&self) -> Result<(String, ContextConfig)> {
        let default = || Url::parse(config::DEFAULT_API_URL).expect("the default URL is valid");
        let given = self.global.api_url.clone();
        let existing = |name: &str| self.cfg.contexts.get(name).cloned();
        let (name, context) = match (&self.global.context, &given) {
            (Some(name), _) => (name.clone(), existing(name)),
            (None, Some(url)) => match self
                .cfg
                .contexts
                .iter()
                .find(|(_, c)| config::same_server(url, &c.api_url))
            {
                Some((name, c)) => (name.clone(), Some(c.clone())),
                None => {
                    let name = config::context_name(url);
                    if self.cfg.contexts.contains_key(&name) {
                        return Err(CliError::Usage(format!(
                            "context {name:?} is configured for another server; specify a different name with --context"
                        )));
                    }
                    (name, None)
                }
            },
            (None, None) => match &self.cfg.context {
                Some(name) => (
                    name.clone(),
                    Some(
                        existing(name)
                            .ok_or_else(|| ConfigError::ContextNotFound(name.clone()))?,
                    ),
                ),
                None => (config::context_name(&default()), None),
            },
        };
        let url = given
            .or_else(|| context.as_ref().map(|c| c.api_url.clone()))
            .unwrap_or_else(default);
        let context = match context {
            Some(c) if config::same_server(&c.api_url, &url) => c,
            Some(c) => ContextConfig {
                project: c.project,
                ..ContextConfig::new(url)
            },
            None => ContextConfig::new(url),
        };
        Ok((name, context))
    }

    /// Writes `context` as `name` and makes it current. Returns the file written.
    pub fn save_context(&self, name: &str, context: &ContextConfig) -> Result<PathBuf> {
        let mut edit = config::ConfigEdit::open(&self.write_path())?;
        edit.put_context(name, context);
        edit.set_current(name);
        edit.save()?;
        Ok(edit.path().to_path_buf())
    }

    /// Whether prompts may be shown.
    pub fn interactive(&self) -> bool {
        self.interactive
    }

    /// The selected context's name, settings and how it was chosen.
    pub fn context(&self) -> Option<(&str, &ContextConfig, Source)> {
        self.context
            .as_ref()
            .map(|(name, c, src)| (name.as_str(), c, *src))
    }

    /// The file contexts are written to (D196).
    pub fn write_path(&self) -> PathBuf {
        config::write_path(self.config_path.as_deref())
    }

    /// The API URL (flag/env, then the context, then the default) and its source.
    pub fn api_url(&self) -> (Url, Source) {
        if let Some(u) = &self.global.api_url {
            let src = if self.global.api_url_from_env {
                Source::Env
            } else {
                Source::Flag
            };
            return (u.clone(), src);
        }
        match &self.context {
            Some((_, c, _)) => (c.api_url.clone(), Source::Context),
            None => (
                Url::parse(config::DEFAULT_API_URL).expect("the default URL is valid"),
                Source::Default,
            ),
        }
    }

    /// The bearer token: `--token-file`, then `$METOR_CI_TOKEN`, then the context's `token`,
    /// then its `token_path`.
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
        let Some(context) = self.selected()? else {
            return Ok(None);
        };
        if let Some(t) = context.token.as_deref().map(str::trim)
            && !t.is_empty()
        {
            return Ok(Some((t.to_owned(), Source::Context)));
        }
        match &context.token_path {
            Some(path) => {
                let t = read(config::expand_tilde(path))?;
                Ok((!t.is_empty()).then_some((t, Source::Context)))
            }
            None => Ok(None),
        }
    }

    /// The CAs to trust besides the platform's: `--ca-cert` or `$METOR_CI_CA_CERT`, else the
    /// context's (D193, D200).
    pub fn ca_certs(&self) -> Result<(Vec<Certificate>, Source)> {
        if let Some(path) = &self.global.ca_cert {
            let src = if self.global.ca_cert_from_env {
                Source::Env
            } else {
                Source::Flag
            };
            return Ok((config::read_ca(path)?, src));
        }
        match self.selected()? {
            Some(c) => Ok((c.ca_certs()?, Source::Context)),
            None => Ok((Vec::new(), Source::Default)),
        }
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
        match self.context.as_ref().and_then(|(_, c, _)| c.project.clone()) {
            Some(p) => (p, Source::Context),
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

    /// A client for `url`, trusting `ca`, with `token` when given.
    pub fn client_for(url: &Url, ca: Vec<Certificate>, token: Option<String>) -> Result<Client> {
        let mut b = Client::builder(url.as_str())
            .user_agent(concat!("metor-ci/", env!("CARGO_PKG_VERSION")))
            .ca_certs(ca);
        if let Some(t) = token {
            b = b.token(t);
        }
        Ok(b.build()?)
    }

    /// A client for the resolved URL with no token, for sign-in.
    pub fn anonymous_client(&self) -> Result<Client> {
        Self::client_for(&self.api_url().0, self.ca_certs()?.0, None)
    }

    /// A client for the resolved URL and token.
    pub fn client(&self) -> Result<Client> {
        let token = self.token()?.map(|(t, _)| t);
        Self::client_for(&self.api_url().0, self.ca_certs()?.0, token)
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
