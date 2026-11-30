//! The config file: lookup, parsing with spans, and the `[cli]` block.

use std::path::{Path, PathBuf};

use metor_ci_types::{Code, Coded};
use miette::{Diagnostic, LabeledSpan, NamedSource, SourceSpan};
use serde::Deserialize;
use serde::de::DeserializeOwned;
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
    pub api_url: Option<Url>,
    pub token_path: Option<PathBuf>,
    pub output: Option<OutputFormat>,
    pub color: Option<ColorChoice>,
    /// The project commands use when neither `--project` nor `$METOR_CI_PROJECT` names one.
    pub project: Option<String>,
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
    #[error("the config file has no [{block}] block")]
    BlockMissing { block: &'static str },
    #[error("cannot read token file {}: {source}", path.display())]
    TokenUnreadable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config: {0}")]
    Invalid(String),
}

impl Coded for ConfigError {
    fn code(&self) -> Code {
        match self {
            Self::NotFound(_) => Code::ConfigNotFound,
            Self::Parse { .. } => Code::ConfigParse,
            Self::BlockMissing { .. } => Code::ConfigBlockMissing,
            Self::TokenUnreadable { .. } => Code::TokenFileUnreadable,
            Self::Invalid(_) => Code::ConfigInvalid,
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

/// Where `auth login` keeps the session token.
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
    fn explicit_missing_is_not_found() {
        let err = locate(Some(Path::new("/nonexistent/metor.toml"))).unwrap_err();
        assert_eq!(Coded::code(&err), Code::ConfigNotFound);
    }
}
