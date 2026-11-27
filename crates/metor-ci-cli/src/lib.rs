//! The metor-ci CLI: every command except `serve` and `runner start` (plan 04).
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

use clap::{Args, ValueEnum};
use serde::Deserialize;
use url::Url;

pub use args::{Command, RunnerManageCmd};
pub use config::{CliConfig, ConfigError};
pub use ctx::Ctx;
pub use error::{CliError, Result};

#[derive(ValueEnum, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Pretty,
    Raw,
    Json,
}

#[derive(ValueEnum, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ColorChoice {
    #[default]
    Auto,
    Always,
    Never,
}

/// Options shared by every CLI command. There is deliberately no `--token`: it would show up
/// in `ps`. Use `--token-file`, `$METOR_CI_TOKEN` or `token_path`.
#[derive(Args, Clone, Debug, Default)]
pub struct GlobalOpts {
    /// Output format [default: pretty on a TTY, raw when piped]
    #[arg(short = 'o', long, global = true, env = "METOR_CI_OUTPUT", value_enum)]
    pub output: Option<OutputFormat>,
    /// When to use color
    #[arg(long, global = true, value_enum)]
    pub color: Option<ColorChoice>,
    /// Server URL [default: http://127.0.0.1:8420]
    #[arg(long, global = true, env = "METOR_CI_API_URL")]
    pub api_url: Option<Url>,
    /// Read the bearer token from this file
    #[arg(long, global = true)]
    pub token_file: Option<PathBuf>,
    /// Never prompt (implied when stdin or stderr isn't a TTY)
    #[arg(long, global = true)]
    pub no_input: bool,
}

impl GlobalOpts {
    /// The explicit format: flag/env, then config.
    pub fn explicit_format(&self, cfg: &CliConfig) -> Option<OutputFormat> {
        self.output.or(cfg.output)
    }

    pub fn color_choice(&self, cfg: &CliConfig) -> ColorChoice {
        self.color.or(cfg.color).unwrap_or_default()
    }
}

/// What to run: a top-level CLI command or a `runner` management command.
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
