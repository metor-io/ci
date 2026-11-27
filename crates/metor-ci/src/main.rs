//! The `metor-ci` binary: server, runner and CLI in one (D42).
#![forbid(unsafe_code)]

mod cli;

use std::io::IsTerminal;
use std::process::ExitCode;

use clap::Parser;
use metor_ci_cli::config::{self, CliOnly, ConfigError};
use metor_ci_cli::{CliError, ColorChoice, Invocation, OutputFormat};
use serde::Deserialize;

use cli::{Cli, RunnerCmd, Top};

/// The `[server]` block; other blocks are ignored here.
#[derive(Deserialize, Default)]
struct ServerOnly {
    server: Option<metor_ci_server::ServerConfig>,
}

/// The `[runner]` block; other blocks are ignored here.
#[derive(Deserialize, Default)]
struct RunnerOnly {
    runner: Option<metor_ci_runner::RunnerConfig>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let path = match config::locate(cli.config.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e.into(), false),
    };
    let daemon = matches!(cli.cmd, Top::Serve(_) | Top::Runner(RunnerCmd::Start(_)));
    init_tracing(cli.verbose, daemon);
    match cli.cmd {
        Top::Serve(args) => {
            let cfg = match config::load::<ServerOnly>(path.as_deref()).and_then(|c| {
                c.server
                    .ok_or(ConfigError::BlockMissing { block: "server" })
            }) {
                Ok(c) => c,
                Err(e) => return fail(e.into(), false),
            };
            install_hook(cli.global.color.unwrap_or_default());
            match metor_ci_server::serve(args, cfg).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(report) => {
                    eprintln!("{report:?}");
                    ExitCode::FAILURE
                }
            }
        }
        Top::Runner(RunnerCmd::Start(args)) => {
            let cfg = match config::load::<RunnerOnly>(path.as_deref()).and_then(|c| {
                c.runner
                    .ok_or(ConfigError::BlockMissing { block: "runner" })
            }) {
                Ok(c) => c,
                Err(e) => return fail(e.into(), false),
            };
            install_hook(cli.global.color.unwrap_or_default());
            match metor_ci_runner::start(args, cfg).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(report) => {
                    eprintln!("{report:?}");
                    ExitCode::FAILURE
                }
            }
        }
        Top::Runner(RunnerCmd::Manage(c)) => {
            cli_main(Invocation::Runner(c), cli.global, path).await
        }
        Top::Cli(c) => cli_main(Invocation::Cmd(c), cli.global, path).await,
    }
}

async fn cli_main(
    inv: Invocation,
    global: metor_ci_cli::GlobalOpts,
    path: Option<std::path::PathBuf>,
) -> ExitCode {
    let cfg = match config::load::<CliOnly>(path.as_deref()) {
        Ok(c) => c.cli,
        Err(e) => return fail(e.into(), false),
    };
    install_hook(global.color_choice(&cfg));
    let json = global.explicit_format(&cfg) == Some(OutputFormat::Json);
    match metor_ci_cli::run(inv, global, cfg, path).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => fail(e, json),
    }
}

fn fail(e: CliError, json: bool) -> ExitCode {
    ExitCode::from(metor_ci_cli::report(e, json))
}

/// Logs go to stderr: `RUST_LOG`, else `-v` over a default of `warn` (`info` for daemons).
fn init_tracing(verbose: u8, daemon: bool) {
    const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];
    let base = if daemon { 2 } else { 1 };
    let level = LEVELS[(base + verbose as usize).min(LEVELS.len() - 1)];
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// The miette graphical handler, honoring `--color` and `NO_COLOR`.
fn install_hook(choice: ColorChoice) {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let color = match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => !no_color && std::io::stderr().is_terminal(),
    };
    let _ = miette::set_hook(Box::new(move |_| {
        Box::new(miette::MietteHandlerOpts::new().color(color).build())
    }));
}
