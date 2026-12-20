//! The config file: lookup, parsing with spans, and the `[cli]` block.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use metor_ci_types::{Code, Coded};
use miette::{Diagnostic, LabeledSpan, NamedSource, SourceSpan};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use metor_ci_client::tls::{self, Certificate};
use toml_edit::{DocumentMut, Item, Table, value};
use url::Url;

use crate::{ColorChoice, OutputFormat};

/// The job id injected by the runner into task envs.
pub const ENV_JOB_ID: &str = "METOR_CI_JOB_ID";
/// The server URL when neither flag, environment nor config file names one.
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:8420";

/// The `[cli]` block.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CliConfig {
    /// The current context (D195).
    pub context: Option<String>,
    /// Servers by name, each with its URL, token, project and trusted CA.
    #[serde(default)]
    pub contexts: BTreeMap<String, ContextConfig>,
    pub output: Option<OutputFormat>,
    pub color: Option<ColorChoice>,
    /// Before contexts: the server. [`migrate`] moves it into the `default` context (D198).
    pub api_url: Option<Url>,
    /// Before contexts: the token file, migrated like `api_url`.
    pub token_path: Option<PathBuf>,
    /// Before contexts: the project, migrated like `api_url`.
    pub project: Option<String>,
}

impl CliConfig {
    /// Whether it still has the keys contexts replaced.
    fn has_legacy_keys(&self) -> bool {
        self.api_url.is_some() || self.token_path.is_some() || self.project.is_some()
    }
}

/// One server the CLI talks to (D195): `[cli.contexts.NAME]`.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContextConfig {
    pub api_url: Url,
    /// The bearer token, which makes the file a secret (D196).
    pub token: Option<String>,
    /// A file holding the token, used when `token` is unset.
    pub token_path: Option<PathBuf>,
    /// The project commands use when neither `--project` nor `$METOR_CI_PROJECT` names one.
    pub project: Option<String>,
    /// A PEM file of CAs to trust besides the platform's (D193).
    pub ca_cert: Option<PathBuf>,
    /// CAs to trust as inline PEM, as trust on first use saves them.
    pub ca_cert_pem: Option<String>,
    /// The SHA-256 of the CA in `ca_cert_pem`, for people reading the file.
    pub ca_fingerprint: Option<String>,
}

impl std::fmt::Debug for ContextConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextConfig")
            .field("api_url", &self.api_url.as_str())
            .field("has_token", &self.token.is_some())
            .field("token_path", &self.token_path)
            .field("project", &self.project)
            .field("ca_cert", &self.ca_cert)
            .field("ca_fingerprint", &self.ca_fingerprint)
            .finish_non_exhaustive()
    }
}

impl ContextConfig {
    /// A context for `api_url` with nothing else set.
    pub fn new(api_url: Url) -> Self {
        Self {
            api_url,
            token: None,
            token_path: None,
            project: None,
            ca_cert: None,
            ca_cert_pem: None,
            ca_fingerprint: None,
        }
    }

    /// The CAs it trusts: the inline PEM, else the PEM file.
    pub fn ca_certs(&self) -> Result<Vec<Certificate>, ConfigError> {
        match (&self.ca_cert_pem, &self.ca_cert) {
            (Some(pem), _) => tls::parse_pem(pem).map_err(|e| ConfigError::Invalid(e.to_string())),
            (None, Some(path)) => read_ca(path),
            (None, None) => Ok(Vec::new()),
        }
    }

    /// Trusts `cert` alone, inline, replacing any CA it trusted before.
    pub fn trust(&mut self, cert: &Certificate) {
        self.ca_cert_pem = Some(tls::to_pem(cert));
        self.ca_fingerprint = Some(tls::fingerprint(cert));
        self.ca_cert = None;
    }
}

/// Reads the CAs in the PEM file at `path`.
pub fn read_ca(path: &Path) -> Result<Vec<Certificate>, ConfigError> {
    let path = expand_tilde(path);
    let pem = std::fs::read_to_string(&path)
        .map_err(|e| ConfigError::Invalid(format!("CA file {}: {e}", path.display())))?;
    tls::parse_pem(&pem).map_err(|e| ConfigError::Invalid(format!("CA file {}: {e}", path.display())))
}

/// Whether two server URLs name the same server, ignoring a trailing slash.
pub fn same_server(a: &Url, b: &Url) -> bool {
    a.as_str().trim_end_matches('/') == b.as_str().trim_end_matches('/')
}

/// A context name for `url`: its host, with the port when it isn't the scheme's default.
pub fn context_name(url: &Url) -> String {
    let host = url.host_str().unwrap_or("server");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Errors loading the config file (52xx). Shared with the server and runner roles.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config file {} not found", .0.display())]
    NotFound(PathBuf),
    #[error("invalid config {}: {message}", path.display())]
    Parse {
        path: PathBuf,
        message: String,
        src: Box<NamedSource<String>>,
        span: Option<SourceSpan>,
    },
    #[error("config file is missing a [{block}] section")]
    BlockMissing { block: &'static str },
    #[error("cannot read token file {}: {source}", path.display())]
    TokenUnreadable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config: {0}")]
    Invalid(String),
    #[error("no context named {0:?}")]
    ContextNotFound(String),
    #[error("context {context:?} is for {expected}, not {given}")]
    ContextMismatch {
        context: String,
        expected: Url,
        given: Url,
    },
    #[error("cannot write config {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl Coded for ConfigError {
    fn code(&self) -> Code {
        match self {
            Self::NotFound(_) => Code::ConfigNotFound,
            Self::Parse { .. } => Code::ConfigParse,
            Self::BlockMissing { .. } => Code::ConfigBlockMissing,
            Self::TokenUnreadable { .. } => Code::TokenFileUnreadable,
            Self::Invalid(_) => Code::ConfigInvalid,
            Self::ContextNotFound(_) => Code::ContextNotFound,
            Self::ContextMismatch { .. } => Code::ContextMismatch,
            Self::Write { .. } => Code::Io,
        }
    }
}

impl Diagnostic for ConfigError {
    fn code<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        Some(Box::new(Coded::code(self).as_str()))
    }
    fn help<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        Some(Box::new(Coded::code(self).help()))
    }
    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        match self {
            Self::Parse {
                src, span: Some(_), ..
            } => Some(src.as_ref()),
            _ => None,
        }
    }
    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        match self {
            Self::Parse {
                span: Some(s),
                message,
                ..
            } => Some(Box::new(std::iter::once(LabeledSpan::new_with_span(
                Some(message.clone()),
                *s,
            )))),
            _ => None,
        }
    }
}

/// `$XDG_CONFIG_HOME/metor-ci`, falling back to `~/.config/metor-ci`.
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join("metor-ci")
}

/// `$XDG_STATE_HOME/metor-ci`, falling back to `~/.local/state/metor-ci`. Holds the session
/// token from `auth login`.
pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"));
    base.join("metor-ci")
}

/// Where `auth login` kept the session token before contexts; [`migrate`] moves it (D198).
pub fn session_token_path() -> PathBuf {
    state_dir().join("session.token")
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Expands a leading `~/`.
pub fn expand_tilde(p: &Path) -> PathBuf {
    match p.strip_prefix("~") {
        Ok(rest) => home().join(rest),
        Err(_) => p.to_path_buf(),
    }
}

/// Resolves the config path: `explicit` (from `--config` or `$METOR_CI_CONFIG`) must exist; the
/// default `$XDG_CONFIG_HOME/metor-ci/config.toml` is used only if present.
pub fn locate(explicit: Option<&Path>) -> Result<Option<PathBuf>, ConfigError> {
    match explicit {
        Some(p) => {
            let p = expand_tilde(p);
            if p.is_file() {
                Ok(Some(p))
            } else {
                Err(ConfigError::NotFound(p))
            }
        }
        None => Ok(Some(config_dir().join("config.toml")).filter(|p| p.is_file())),
    }
}

/// Reads and parses a config file into `T` (usually a struct of optional blocks). A missing
/// `path` yields `T::default()`.
pub fn load<T: DeserializeOwned + Default>(path: Option<&Path>) -> Result<T, ConfigError> {
    let Some(path) = path else {
        return Ok(T::default());
    };
    let text = std::fs::read_to_string(path)
        .map_err(|e| ConfigError::Invalid(format!("{}: {e}", path.display())))?;
    parse(path, text)
}

/// Parses config text; errors carry a span into the source.
pub fn parse<T: DeserializeOwned>(path: &Path, text: String) -> Result<T, ConfigError> {
    toml::from_str(&text).map_err(|e| ConfigError::Parse {
        path: path.to_path_buf(),
        message: e.message().to_string(),
        span: e.span().map(Into::into),
        src: Box::new(NamedSource::new(path.display().to_string(), text)),
    })
}

/// Where the CLI writes: the config file in use, else the XDG one (D196).
pub fn write_path(in_use: Option<&Path>) -> PathBuf {
    in_use.map_or_else(|| config_dir().join("config.toml"), Path::to_path_buf)
}

/// A config file opened for editing. Comments, formatting and the other roles' blocks survive.
pub struct ConfigEdit {
    path: PathBuf,
    doc: DocumentMut,
}

impl ConfigEdit {
    /// Opens `path`, or an empty document when it doesn't exist yet.
    pub fn open(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(ConfigError::Write {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let doc = text.parse::<DocumentMut>().map_err(|e| ConfigError::Parse {
            path: path.to_path_buf(),
            message: e.message().to_string(),
            span: e.span().map(Into::into),
            src: Box::new(NamedSource::new(path.display().to_string(), text.clone())),
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            doc,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The `[cli]` table, created when missing.
    fn cli(&mut self) -> &mut Table {
        let cli = self.doc.entry("cli").or_insert_with(|| Item::Table(Table::new()));
        cli.as_table_mut().expect("[cli] is a table")
    }

    /// The `[cli.contexts]` table, created when missing and drawn only through its children.
    fn contexts(&mut self) -> &mut Table {
        let contexts = self.cli().entry("contexts").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        contexts.as_table_mut().expect("[cli.contexts] is a table")
    }

    /// Makes `name` the current context.
    pub fn set_current(&mut self, name: &str) {
        self.cli()["context"] = value(name);
    }

    /// Writes `context` as `name`, key by key, so comments in an existing entry survive.
    pub fn put_context(&mut self, name: &str, context: &ContextConfig) {
        let table = self
            .contexts()
            .entry(name)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_mut()
            .expect("a context is a table");
        let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());
        let keys = [
            ("api_url", Some(context.api_url.to_string())),
            ("token", context.token.clone()),
            ("token_path", path(&context.token_path)),
            ("project", context.project.clone()),
            ("ca_cert", path(&context.ca_cert)),
            ("ca_cert_pem", context.ca_cert_pem.clone()),
            ("ca_fingerprint", context.ca_fingerprint.clone()),
        ];
        for (key, v) in keys {
            match v {
                Some(v) => table[key] = value(v),
                None => {
                    table.remove(key);
                }
            }
        }
    }

    /// Deletes context `name`, and the current-context key when it named it. Returns whether
    /// it existed.
    pub fn remove_context(&mut self, name: &str) -> bool {
        let removed = self.contexts().remove(name).is_some();
        if self.cli().get("context").and_then(Item::as_str) == Some(name) {
            self.cli().remove("context");
        }
        removed
    }

    /// Deletes `[cli]` key `key`.
    fn remove_cli_key(&mut self, key: &str) {
        self.cli().remove(key);
    }

    /// Writes the file with mode 0600, since it may hold tokens (D196).
    pub fn save(&self) -> Result<(), ConfigError> {
        write_private(&self.path, self.doc.to_string().as_bytes()).map_err(|source| {
            ConfigError::Write {
                path: self.path.clone(),
                source,
            }
        })
    }
}

/// Atomically writes `data` to `path` with mode 0600, creating parent directories.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => {
            std::fs::create_dir_all(d)?;
            d
        }
        _ => Path::new("."),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Whether the file at `path` can be read by its group or others.
pub fn readable_by_others(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// The context old settings migrate into (D198).
pub const MIGRATED_CONTEXT: &str = "default";

/// Moves the settings from before contexts into a context named `default` (D198): the old
/// `[cli]` keys, and a token `auth login` or `auth save-token` saved in its own file. Writes the
/// file in use (`path`, else the XDG one) and returns the path written, or `None` when there
/// was nothing to move. `cfg` is updated to match.
pub fn migrate(path: Option<&Path>, cfg: &mut CliConfig) -> Result<Option<PathBuf>, ConfigError> {
    if !cfg.contexts.is_empty() {
        return Ok(None);
    }
    let session = session_token_path();
    let saved = config_dir().join("token");
    // The file token that won before: a configured token_path, else the session, else the
    // token `save-token` wrote.
    let token_file = match &cfg.token_path {
        Some(_) => None,
        None => [session, saved].into_iter().find(|p| p.is_file()),
    };
    if !cfg.has_legacy_keys() && token_file.is_none() {
        return Ok(None);
    }
    let api_url = cfg.api_url.take().unwrap_or_else(|| {
        Url::parse(DEFAULT_API_URL).expect("the default URL is valid")
    });
    let mut context = ContextConfig::new(api_url);
    context.token_path = cfg.token_path.take();
    context.project = cfg.project.take();
    if let Some(file) = &token_file {
        let token = std::fs::read_to_string(file)
            .map_err(|source| ConfigError::TokenUnreadable {
                path: file.clone(),
                source,
            })?
            .trim()
            .to_owned();
        context.token = Some(token).filter(|t| !t.is_empty());
    }
    let target = write_path(path);
    let mut edit = ConfigEdit::open(&target)?;
    for key in ["api_url", "token_path", "project"] {
        edit.remove_cli_key(key);
    }
    edit.put_context(MIGRATED_CONTEXT, &context);
    edit.set_current(MIGRATED_CONTEXT);
    edit.save()?;
    if let Some(file) = token_file {
        let _ = std::fs::remove_file(file);
    }
    cfg.contexts.insert(MIGRATED_CONTEXT.to_owned(), context);
    cfg.context = Some(MIGRATED_CONTEXT.to_owned());
    Ok(Some(target))
}

/// A whole config file as the CLI sees it: only the `[cli]` block is read; other blocks are
/// left for the server and runner roles.
#[derive(Deserialize, Default, Debug)]
pub struct CliOnly {
    #[serde(default)]
    pub cli: CliConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_cli_key_is_error_but_other_blocks_tolerated() {
        let ok: CliOnly = parse(
            Path::new("c.toml"),
            "[server]\nlisten = 1\n[cli]\napi_url = \"http://x:1\"\noutput = \"json\"\n".into(),
        )
        .unwrap();
        assert_eq!(ok.cli.output, Some(OutputFormat::Json));
        let err = parse::<CliOnly>(Path::new("c.toml"), "[cli]\nbogus = 1\n".into()).unwrap_err();
        assert_eq!(Coded::code(&err), Code::ConfigParse);
        assert!(matches!(err, ConfigError::Parse { span: Some(_), .. }));
    }

    #[test]
    fn edits_keep_comments_and_other_blocks() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# shared\n[server]\nlisten = \"x\" # keep\n[cli]\noutput = \"json\"\n",
        )
        .unwrap();
        let mut context = ContextConfig::new(Url::parse("https://ci.example.com").unwrap());
        context.token = Some("tok".into());
        context.ca_cert_pem = Some(tls::to_pem(&Certificate::from(vec![7u8; 40])));
        context.ca_fingerprint = Some("sha256:ab".into());
        let mut edit = ConfigEdit::open(&path).unwrap();
        edit.put_context("prod", &context);
        edit.set_current("prod");
        edit.save().unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# shared") && text.contains("# keep"), "{text}");
        assert!(text.contains("[cli.contexts.prod]"), "{text}");
        let read: CliOnly = parse(&path, text).unwrap();
        assert_eq!(read.cli.context.as_deref(), Some("prod"));
        assert_eq!(read.cli.output, Some(OutputFormat::Json));
        assert_eq!(read.cli.contexts["prod"], context);
        assert_eq!(read.cli.contexts["prod"].ca_certs().unwrap().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let mut edit = ConfigEdit::open(&path).unwrap();
        assert!(edit.remove_context("prod"));
        edit.save().unwrap();
        let read: CliOnly = load(Some(&path)).unwrap();
        assert!(read.cli.contexts.is_empty() && read.cli.context.is_none());
    }

    #[test]
    fn contexts_are_named_after_the_host() {
        let name = |u: &str| context_name(&Url::parse(u).unwrap());
        assert_eq!(name("https://ci.example.com/"), "ci.example.com");
        assert_eq!(name("http://127.0.0.1:8420"), "127.0.0.1:8420");
        assert!(same_server(
            &Url::parse("https://a/x/").unwrap(),
            &Url::parse("https://a/x").unwrap()
        ));
    }

    #[test]
    fn explicit_missing_is_not_found() {
        let err = locate(Some(Path::new("/nonexistent/metor.toml"))).unwrap_err();
        assert_eq!(Coded::code(&err), Code::ConfigNotFound);
    }
}
