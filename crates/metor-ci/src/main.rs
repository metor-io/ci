//! The `metor-ci` binary: server, runner and CLI in one.
//!
//! `serve` and `runner start` are daemons that read their own config block and report through
//! miette; every other command is handed to [`metor_ci_cli`] with the `[cli]` block.
#![forbid(unsafe_code)]

mod cli;

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use metor_ci_cli::config::{self, CliOnly, ConfigError};
use metor_ci_cli::{CliError, ColorChoice, Invocation, OutputFormat};
use serde::Deserialize;
use serde::de::DeserializeOwned;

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
    let cli = Cli::try_parse_args(std::env::args_os()).unwrap_or_else(|e| e.exit());
    let early_json = cli.global.output == Some(OutputFormat::Json);
    install_hook(cli.global.color.unwrap_or_default());
    let path = match config::locate(cli.config.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e.into(), early_json),
    };
    let daemon = matches!(cli.cmd, Top::Serve(_) | Top::Runner(RunnerCmd::Start(_)));
    init_tracing(cli.verbose, daemon);
    match cli.cmd {
        Top::Serve(args) => {
            let cfg = match load_block(path.as_deref(), "server", |c: ServerOnly| c.server) {
                Ok(c) => c,
                Err(e) => return fail(e.into(), false),
            };
            install_hook(cli.global.color.unwrap_or_default());
            daemon_exit(metor_ci_server::serve(args, cfg).await)
        }
        Top::Runner(RunnerCmd::Start(args)) => {
            let cfg = match load_block(path.as_deref(), "runner", |c: RunnerOnly| c.runner) {
                Ok(c) => c,
                Err(e) => return fail(e.into(), false),
            };
            install_hook(cli.global.color.unwrap_or_default());
            daemon_exit(metor_ci_runner::start(args, cfg).await)
        }
        Top::Runner(RunnerCmd::Manage(c)) => {
            cli_main(Invocation::Runner(c), cli.global, path).await
        }
        Top::Cli(c) => cli_main(Invocation::Cmd(c), cli.global, path).await,
    }
}

/// Loads the config file and picks one required block out of it.
fn load_block<F: DeserializeOwned + Default, T>(
    path: Option<&Path>,
    block: &'static str,
    pick: impl FnOnce(F) -> Option<T>,
) -> Result<T, ConfigError> {
    let file: F = config::load(path)?;
    pick(file).ok_or(ConfigError::BlockMissing { block })
}

/// A daemon's exit: its report goes to stderr as miette renders it.
fn daemon_exit(result: Result<(), miette::Report>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(report) => {
            eprintln!("{report:?}");
            ExitCode::FAILURE
        }
    }
}

async fn cli_main(
    inv: Invocation,
    global: metor_ci_cli::GlobalOpts,
    path: Option<std::path::PathBuf>,
) -> ExitCode {
    let early_json = global.output == Some(OutputFormat::Json);
    let mut cfg = match config::load::<CliOnly>(path.as_deref()) {
        Ok(c) => c.cli,
        Err(e) => return fail(e.into(), early_json),
    };
    // Settings from before contexts move into one (D198), once.
    let path = match config::migrate(path.as_deref(), &mut cfg) {
        Ok(Some(written)) => {
            eprintln!(
                "moved the CLI settings into the context `{}` in {}",
                config::MIGRATED_CONTEXT,
                written.display()
            );
            Some(written)
        }
        Ok(None) => path,
        Err(e) => return fail(e.into(), early_json),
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
    // The platform verifier logs every certificate it rejects; the error that follows says it
    // better, and trust on first use rejects one on purpose.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(format!("{level},rustls_platform_verifier=off"))
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// The miette graphical handler, honoring `--color` and `NO_COLOR`.
fn install_hook(choice: ColorChoice) {
    let color = choice.enabled(std::io::stderr().is_terminal());
    let _ = miette::set_hook(Box::new(move |_| {
        Box::new(miette::MietteHandlerOpts::new().color(color).build())
    }));
}
