//! The metor-ci CLI: every command except `serve` and `runner start`.
//!
//! The binary parses the command tree ([`args`]) and the config file ([`config`]), then calls
//! [`run`]. Commands resolve settings through a [`Ctx`], print through [`output::Printer`] and
//! fail with a [`CliError`], which carries both the registry code and the exit code.
#![forbid(unsafe_code)]

pub mod args;
mod cmd;
pub mod config;
mod ctx;
pub mod error;
pub mod follow;
pub mod input;
pub mod output;
pub mod style;

use std::path::PathBuf;

use clap::parser::ValueSource;
use clap::{ArgMatches, Args, ValueEnum};
use serde::Deserialize;
use url::Url;

pub use args::{Command, RunnerManageCmd};
pub use config::{CliConfig, ConfigError};
pub use ctx::Ctx;
pub use error::{CliError, Result};

/// How results are printed: `pretty` for people, `raw` for shell pipelines, `json` for
/// the exact API objects.
#[derive(ValueEnum, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Pretty,
    Raw,
    Json,
}

impl OutputFormat {
    /// The name used on the command line and in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pretty => "pretty",
            Self::Raw => "raw",
            Self::Json => "json",
        }
    }
}

/// When to emit ANSI color.
#[derive(ValueEnum, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ColorChoice {
    /// Color when the stream is a terminal and `NO_COLOR` is unset.
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    /// Whether a stream should be colored, given whether it is a terminal.
    pub fn enabled(self, tty: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => tty && !std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
        }
    }
}

/// Options shared by every CLI command. There is deliberately no `--token`: it would show up
/// in `ps`. Use `--token-file`, `$METOR_CI_TOKEN` or a context.
#[derive(Args, Clone, Debug, Default)]
pub struct GlobalOpts {
    /// Output format [default: pretty on a TTY, raw when piped]
    #[arg(short = 'o', long, global = true, env = "METOR_CI_OUTPUT", value_enum)]
    pub output: Option<OutputFormat>,
    /// When to use color
    #[arg(long, global = true, value_enum)]
    pub color: Option<ColorChoice>,
    /// The context to use [default: the current one, `[cli] context`]
    #[arg(long, global = true, env = "METOR_CI_CONTEXT")]
    pub context: Option<String>,
    /// Server URL [default: the context's, else http://127.0.0.1:8420]
    #[arg(long, global = true, env = "METOR_CI_API_URL")]
    pub api_url: Option<Url>,
    /// Trust the CAs in this PEM file besides the system's [default: the context's]
    #[arg(long, global = true, env = "METOR_CI_CA_CERT")]
    pub ca_cert: Option<PathBuf>,
    /// Read the bearer token from this file
    #[arg(long, global = true)]
    pub token_file: Option<PathBuf>,
    /// Project for jobs, specs, webhooks and queues [default: from the config, else `default`]
    #[arg(short = 'p', long, global = true, env = "METOR_CI_PROJECT")]
    pub project: Option<String>,
    /// Never prompt (implied when stdin or stderr isn't a TTY)
    #[arg(long, global = true)]
    pub no_input: bool,
    /// Whether `api_url` came from `$METOR_CI_API_URL` rather than `--api-url`. The derive API
    /// can't tell the two apart, so [`GlobalOpts::record_sources`] fills this in.
    #[arg(skip)]
    pub api_url_from_env: bool,
    /// Whether `project` came from `$METOR_CI_PROJECT`, filled in like `api_url_from_env`.
    #[arg(skip)]
    pub project_from_env: bool,
    /// Whether `context` came from `$METOR_CI_CONTEXT`.
    #[arg(skip)]
    pub context_from_env: bool,
    /// Whether `ca_cert` came from `$METOR_CI_CA_CERT`.
    #[arg(skip)]
    pub ca_cert_from_env: bool,
}

impl GlobalOpts {
    /// Records which env-backed options came from the environment, from the matches these
    /// options were parsed from.
    pub fn record_sources(&mut self, matches: &ArgMatches) {
        self.api_url_from_env = matches.value_source("api_url") == Some(ValueSource::EnvVariable);
        self.project_from_env = matches.value_source("project") == Some(ValueSource::EnvVariable);
        self.context_from_env = matches.value_source("context") == Some(ValueSource::EnvVariable);
        self.ca_cert_from_env = matches.value_source("ca_cert") == Some(ValueSource::EnvVariable);
    }

    /// The format asked for explicitly: flag or env, then the config file.
    pub fn explicit_format(&self, cfg: &CliConfig) -> Option<OutputFormat> {
        self.output.or(cfg.output)
    }

    /// The color choice: flag, then the config file, then `auto`.
    pub fn color_choice(&self, cfg: &CliConfig) -> ColorChoice {
        self.color.or(cfg.color).unwrap_or_default()
    }
}

/// What to run: a top-level CLI command or a `runner` management command.
#[derive(Debug)]
pub enum Invocation {
    Cmd(Command),
    Runner(RunnerManageCmd),
}

/// Runs a CLI command and returns its exit code (0, or 20/21/22 for followed jobs).
pub async fn run(
    inv: Invocation,
    global: GlobalOpts,
    cfg: CliConfig,
    config_path: Option<PathBuf>,
) -> Result<u8> {
    let ctx = Ctx::new(global, cfg, config_path);
    match inv {
        Invocation::Cmd(c) => cmd::run(&ctx, c).await,
        Invocation::Runner(c) => cmd::runner::run(&ctx, c).await,
    }
}

/// Prints an error the way the format asks: one wire-shaped JSON line for `-o json`, otherwise
/// a miette report. Returns the exit code.
pub fn report(e: CliError, json: bool) -> u8 {
    let code = e.exit_code();
    if json {
        eprintln!(
            "{}",
            serde_json::to_string(&e.to_api_error()).unwrap_or_default()
        );
    } else {
        eprintln!("{:?}", miette::Report::new(e));
    }
    code
}
