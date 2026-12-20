//! The top-level clap tree: `serve`, `runner start` and every [`metor_ci_cli`] command, flattened
//! into one binary.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{ArgAction, CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "metor-ci", version, about = "Minimal, composable CI")]
pub struct Cli {
    #[command(flatten)]
    pub global: metor_ci_cli::GlobalOpts,
    /// Config file [default: $XDG_CONFIG_HOME/metor-ci/config.toml]
    #[arg(long, global = true, env = "METOR_CI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Increase log verbosity on stderr (overridden by RUST_LOG)
    #[arg(short, long, action = ArgAction::Count, global = true)]
    pub verbose: u8,
    #[command(subcommand)]
    pub cmd: Top,
}

impl Cli {
    /// Parses `args` like [`Parser::try_parse_from`], then records which env-backed global
    /// options came from the environment, which the derive API alone can't report.
    pub fn try_parse_args<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let matches = Self::command().try_get_matches_from(args)?;
        let mut cli = Self::from_arg_matches(&matches)?;
        cli.global.record_sources(&matches);
        Ok(cli)
    }
}

#[derive(Subcommand, Debug)]
pub enum Top {
    /// Start the API server (uses [server] config)
    Serve(metor_ci_server::ServeArgs),
    /// Manage runners
    #[command(subcommand)]
    Runner(RunnerCmd),
    #[command(flatten)]
    Cli(metor_ci_cli::Command),
}

#[derive(Subcommand, Debug)]
pub enum RunnerCmd {
    /// Start a runner (uses [runner] config)
    Start(metor_ci_runner::StartArgs),
    #[command(flatten)]
    Manage(metor_ci_cli::RunnerManageCmd),
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use metor_ci_cli::args::{AuthCmd, JobCmd};
    use metor_ci_cli::{Command, OutputFormat, RunnerManageCmd};

    use super::*;

    fn parse(args: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_args(std::iter::once("metor-ci").chain(args.split_whitespace()))
    }

    /// The env case needs `METOR_CI_API_URL` set, which the e2e `config show` test covers.
    #[test]
    fn api_url_source_is_recorded() {
        let cli = parse("job list --api-url http://x:1").unwrap();
        assert_eq!(cli.global.api_url.unwrap().as_str(), "http://x:1/");
        assert!(!cli.global.api_url_from_env);
        let cli = parse("--api-url http://x:1 job list").unwrap();
        assert!(cli.global.api_url.is_some());
        assert!(!cli.global.api_url_from_env);
        // A metor-ci task has `METOR_CI_API_URL` set, which this case would read.
        if std::env::var_os("METOR_CI_API_URL").is_none() {
            assert!(!parse("job list").unwrap().global.api_url_from_env);
        }
    }

    fn job(args: &str) -> JobCmd {
        match parse(args).unwrap().cmd {
            Top::Cli(Command::Job(j)) => j,
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn run_trailing_command_and_flags() {
        let JobCmd::Run(r) = job(
            "job run -n gpu -s os=linux -s tags~gpu --task fmt=x -e A=1 --timeout 30m -F -- cargo test --all",
        ) else {
            panic!()
        };
        assert_eq!(r.command, ["cargo", "test", "--all"]);
        assert_eq!(r.selectors, ["os=linux", "tags~gpu"]);
        assert_eq!(r.tasks, ["fmt=x"]);
        assert_eq!(r.timeout, Some(std::time::Duration::from_secs(1800)));
        assert!(r.follow.follow);
        assert_eq!(r.task_key, "main");
    }

    #[test]
    fn follow_conflicts_with_wait() {
        assert!(parse("job run -F -w -- true").is_err());
        assert!(parse("job create -f j.toml --follow --wait").is_err());
        assert!(parse("job create -f j.toml --wait --cancel-on-interrupt").is_ok());
    }

    #[test]
    fn states_and_globals() {
        let cli = parse("-o json job list --state active,failed --asc --limit 5").unwrap();
        assert_eq!(cli.global.output, Some(OutputFormat::Json));
        let Top::Cli(Command::Job(JobCmd::List(l))) = cli.cmd else {
            panic!()
        };
        assert_eq!(
            metor_ci_cli::args::states(&l.state).map(|s| s.len()),
            Some(8),
            "the seven active states, those awaiting input included, and failed"
        );
        let e = parse("job list --state bogus").unwrap_err().to_string();
        assert!(e.contains("unknown job state \"bogus\""), "{e}");
        let e = parse("job logs 4 --stream out").unwrap_err().to_string();
        assert!(e.contains("unknown log stream \"out\""), "{e}");
        assert!(parse("job list --limit 3 --all").is_err());
        // Globals work after the subcommand too.
        assert!(parse("job list -o raw --api-url http://x:1").is_ok());
    }

    #[test]
    fn no_token_flag() {
        assert!(parse("job list --token abc").is_err());
        assert!(parse("job list --token-file /tmp/t").is_ok());
    }

    #[test]
    fn runner_name_rules() {
        assert!(parse("auth mint --role runner").is_err());
        let cli = parse("auth mint --role runner --runner-name gpu --ttl 1h").unwrap();
        let Top::Cli(Command::Auth(AuthCmd::Mint { ttl, .. })) = cli.cmd else {
            panic!()
        };
        assert_eq!(ttl, Some(std::time::Duration::from_secs(3600)));
        assert!(parse("auth mint --role admin").is_ok());
    }

    #[test]
    fn runner_noun_and_serve() {
        assert!(matches!(
            parse("runner list --online").unwrap().cmd,
            Top::Runner(RunnerCmd::Manage(RunnerManageCmd::List(_)))
        ));
        assert!(parse("runner list --online --offline").is_err());
        assert!(matches!(
            parse("runner start --name gpu-1 --takeover").unwrap().cmd,
            Top::Runner(RunnerCmd::Start(metor_ci_runner::StartArgs {
                takeover: true,
                ..
            }))
        ));
        assert!(matches!(
            parse("runner delete a 3 -y").unwrap().cmd,
            Top::Runner(RunnerCmd::Manage(RunnerManageCmd::Delete { yes: true, .. }))
        ));
        assert!(matches!(
            parse("serve --listen 127.0.0.1:1").unwrap().cmd,
            Top::Serve(_)
        ));
        assert!(matches!(
            parse("version").unwrap().cmd,
            Top::Cli(Command::Version)
        ));
    }

    #[test]
    fn update_needs_one_source() {
        assert!(parse("job update 4").is_err());
        assert!(parse("job update 4 -f a.toml --edit").is_err());
        assert!(parse("job update 4 --edit").is_ok());
    }

    #[test]
    fn logs_flags() {
        let JobCmd::Logs(l) = job("job logs 4 build test -f --stream stderr --prefix") else {
            panic!()
        };
        assert_eq!(l.tasks, ["build", "test"]);
        assert!(l.follow && l.prefix);
        assert!(parse("job logs 4 --prefix --no-prefix").is_err());
    }
}
