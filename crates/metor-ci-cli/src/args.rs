//! The clap command tree.
//!
//! Doc comments on the clap items below are `--help` text, so they are terse and deliberately
//! absent where the flag name says it all.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use metor_ci_types::api::Order;
use metor_ci_types::{
    ArtifactKindName, DeliveryId, JobId, JobStateKind, LogStream, QueueEntryId, UnknownJobState,
};

/// Top-level CLI commands; the binary flattens these next to `serve` and `runner`.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create, inspect, follow and cancel jobs
    #[command(subcommand)]
    Job(JobCmd),
    /// Projects: the groups jobs, specs, webhooks and queues live in (admin only to change)
    #[command(subcommand)]
    Project(ProjectCmd),
    /// Create and manage queues, and their waiting entries
    #[command(subcommand)]
    Queue(QueueCmd),
    /// Create webhooks, set their secrets, read and test deliveries
    #[command(subcommand)]
    Webhook(WebhookCmd),
    /// JobSpecs: Starlark programs that build jobs, and their numbered runs
    #[command(subcommand)]
    Spec(SpecCmd),
    /// Read and merge metadata on a job, a task or a spec run (plan 16). Inside a task these
    /// default to the task's job
    #[command(subcommand)]
    Meta(MetaCmd),
    /// Files and test reports jobs produce: upload them from a task, list and download them
    #[command(subcommand)]
    Artifact(ArtifactCmd),
    /// Add a markdown card to a job's page, or replace or remove one. Inside a task it goes on
    /// the task's job
    Annotate(AnnotateArgs),
    /// Gates: pause for a person, who picks what runs next. Decline one with `job cancel`
    #[command(subcommand)]
    Gate(GateCmd),
    /// Actions: spec programs a task publishes as buttons on its job's page
    #[command(subcommand)]
    Action(ActionCmd),
    /// Identity providers people sign in through (admin only to change)
    #[command(subcommand, name = "identity-provider")]
    IdentityProvider(IdentityProviderCmd),
    /// Rules granting a provider's users and groups a role and rights (admin only to change)
    #[command(subcommand, name = "role-binding")]
    RoleBinding(RoleBindingCmd),
    /// Sign-in sessions: list and revoke
    #[command(subcommand)]
    Session(SessionCmd),
    /// Keys, tokens and signing in
    #[command(subcommand)]
    Auth(AuthCmd),
    /// OIDC ID tokens for cloud and secret-store logins: request one inside a task, list a
    /// job's, or print the issuer's keys
    #[command(subcommand)]
    Oidc(OidcCmd),
    /// Show the CLI configuration
    #[command(subcommand)]
    Config(ConfigCmd),
    /// List, switch, show and remove the servers the CLI knows
    #[command(subcommand)]
    Context(ContextCmd),
    /// Client and server versions
    Version,
}

/// Which object a `meta` command reads or changes: the current job by default.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct MetaTarget {
    /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
    #[arg(long)]
    pub job: Option<i64>,
    /// A task of the job instead: --task for $METOR_CI_TASK_KEY, --task=KEY for another
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub task: Option<String>,
    /// The spec run that created the job instead
    #[arg(long, conflicts_with = "task")]
    pub run: bool,
}

/// `meta` commands (D155).
#[derive(Subcommand, Debug)]
pub enum MetaCmd {
    /// Show the metadata
    Get {
        #[command(flatten)]
        target: MetaTarget,
    },
    /// Merge entries: values parse as JSON when they can, and are strings otherwise
    Set {
        /// KEY=VALUE, such as git.commit=$SHA or coverage='{"value":87,"unit":"%"}'
        #[arg(required = true)]
        entries: Vec<String>,
        #[command(flatten)]
        target: MetaTarget,
    },
    /// Remove keys
    Rm {
        #[arg(required = true)]
        keys: Vec<String>,
        #[command(flatten)]
        target: MetaTarget,
    },
}

/// `action` commands (plan 20 §8).
#[derive(Subcommand, Debug)]
pub enum ActionCmd {
    /// Publish a spec program as a button on a job's page; one with the same label replaces it
    Add {
        /// The button's text
        #[arg(long)]
        label: String,
        #[arg(long)]
        description: Option<String>,
        /// The Starlark program, or - for stdin; `ctx.action.job` is the publishing job
        #[arg(short = 'f', long)]
        file: PathBuf,
        /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
    },
    /// List a job's actions
    List {
        /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
    },
    /// Run an action, creating the jobs its program returns
    Run {
        /// The action's id
        id: i64,
        /// An input, NAME=VALUE; choices take a comma-separated list
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
    },
}

/// `gate` commands (plan 26).
#[derive(Subcommand, Debug)]
pub enum GateCmd {
    /// Create a gate. Inside a task it becomes a child of the task's job, or with --optional
    /// opens once that job succeeds
    Create(GateCreateArgs),
    /// List gates waiting for an answer
    List {
        /// Gates of every project, not just the current one
        #[arg(long)]
        all_projects: bool,
        #[command(flatten)]
        paging: Paging,
    },
    /// Answer a gate, creating the jobs its program returns. Missing required inputs are asked
    /// for when stdin is a terminal
    Answer {
        id: JobId,
        /// An input, NAME=VALUE; choices take a comma-separated list, and stages take
        /// preset:NAME, JSON or @FILE
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
        /// Start from the earlier answer, on a gate that was asked again
        #[arg(long)]
        prefilled: bool,
        /// Show the jobs and their places in line, without answering
        #[arg(long, conflicts_with_all = ["follow", "wait"])]
        preview: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Ask an answered or finished gate's question again, in a new optional gate
    Rerun { id: JobId },
}

/// `gate create`.
#[derive(Args, Debug)]
pub struct GateCreateArgs {
    /// What the gate is called, which is also what rights to answer it match
    #[arg(long)]
    pub name: String,
    /// The Starlark program, or - for stdin
    #[arg(short = 'f', long)]
    pub file: String,
    /// The function to call with the answer
    #[arg(long, default_value = "main")]
    pub entry: String,
    /// A value the function reads as `ctx.values`, NAME=VALUE (repeatable)
    #[arg(long = "value", value_name = "NAME=VALUE")]
    pub values: Vec<String>,
    /// Offer a follow-up that nothing waits for, instead of pausing the run
    #[arg(long)]
    pub optional: bool,
    /// Cancel the gate if nobody answers it in this long, such as 2h
    #[arg(long, value_parser = humantime::parse_duration)]
    pub timeout: Option<Duration>,
    /// A job to wait for before opening (repeatable)
    #[arg(long = "depends-on", value_name = "ID")]
    pub depends_on: Vec<JobId>,
    /// Don't tie the gate to the task's job
    #[arg(long)]
    pub no_parent: bool,
    #[command(flatten)]
    pub follow: FollowOpts,
}

/// `annotate` (plan 20 §7).
#[derive(Args, Debug)]
pub struct AnnotateArgs {
    /// The card's markdown; read from stdin when omitted
    pub body: Option<String>,
    #[arg(long, value_enum, default_value_t = AnnotationStyleArg::Info)]
    pub style: AnnotationStyleArg,
    /// The card's name: a card replaces the job's card of the same name; "default" when
    /// omitted. (`--context` picks the server, as everywhere.)
    #[arg(long, value_name = "NAME")]
    pub card: Option<String>,
    /// Remove the job's card of this name instead
    #[arg(long, conflicts_with = "body")]
    pub remove: bool,
    /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
    #[arg(long)]
    pub job: Option<i64>,
}

/// How an annotation card looks.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationStyleArg {
    Info,
    Success,
    Warning,
    Error,
}

/// `artifact` commands (plan 20).
#[derive(Subcommand, Debug)]
pub enum ArtifactCmd {
    /// Upload files to a job, or with --junit parse JUnit XML reports and upload their tests
    Upload {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The files are JUnit XML reports
        #[arg(long)]
        junit: bool,
        /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
        /// The task that made them; defaults to $METOR_CI_TASK_KEY
        #[arg(long)]
        task: Option<String>,
    },
    /// List a job's artifacts: the current job's, or every one in the project outside a task
    List {
        /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
        /// Only those of this task
        #[arg(long)]
        task: Option<String>,
        /// file, test_report or annotation (comma-separated)
        #[arg(long, value_delimiter = ',')]
        kind: Vec<ArtifactKindName>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one artifact
    Get { id: i64 },
    /// Download a file or test report's bytes, by id or by its path in a job
    Download {
        /// An artifact id, or a path such as dist/app.tar.gz in the job
        artifact: String,
        /// The job a path is looked up in; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
        /// The directory to save into, under the file's own name
        #[arg(short, long, default_value = ".", conflicts_with = "stdout")]
        dir: PathBuf,
        /// Write the bytes to stdout instead
        #[arg(long)]
        stdout: bool,
    },
}

/// `runner` commands other than `start`.
#[derive(Subcommand, Debug)]
pub enum RunnerManageCmd {
    /// List runners
    List(RunnerListArgs),
    /// Show one runner
    Get {
        /// Runner id or name
        runner: String,
    },
    /// Delete runners (admin only)
    Delete {
        #[arg(required = true)]
        runners: Vec<String>,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Watch runner registrations, changes and deletes
    Watch {
        runner: Option<String>,
        /// Resume after this event seq
        #[arg(long)]
        since: Option<i64>,
    },
}

/// Paging flags shared by list commands.
#[derive(Args, Debug, Default)]
pub struct Paging {
    /// Maximum number of items
    #[arg(long, conflicts_with = "all")]
    pub limit: Option<u32>,
    /// Fetch every page
    #[arg(long)]
    pub all: bool,
    /// Oldest first
    #[arg(long)]
    pub asc: bool,
}

impl Paging {
    /// Newest first unless `--asc`.
    pub fn order(&self) -> Order {
        if self.asc { Order::Asc } else { Order::Desc }
    }
}

/// `project` commands.
#[derive(Subcommand, Debug)]
pub enum ProjectCmd {
    /// List projects, marking the one commands use now
    List {
        #[command(flatten)]
        paging: Paging,
    },
    /// Show a project [default: the one commands use now]
    Get { project: Option<String> },
    /// Create a project (admin only)
    Create {
        name: String,
        #[arg(long)]
        description: Option<String>,
        /// Metadata KEY=VALUE (repeatable); values are JSON when they parse, else strings
        #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE")]
        metadata: Vec<String>,
        /// The claim keys that make up its ID tokens' subject, such as
        /// project_id,spec_id,run_trigger,run_args.branch [default: the default subject]
        #[arg(long, value_delimiter = ',', value_name = "KEYS")]
        id_token_sub: Option<Vec<String>>,
    },
    /// Change a project's description or ID token subject (admin only)
    Update {
        /// [default: the one commands use now]
        project: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// The claim keys that make up its ID tokens' subject, comma-separated
        #[arg(
            long,
            value_delimiter = ',',
            value_name = "KEYS",
            conflicts_with = "default_sub"
        )]
        id_token_sub: Option<Vec<String>>,
        /// Go back to the default ID token subject
        #[arg(long)]
        default_sub: bool,
    },
    /// Delete empty projects (admin only)
    Delete {
        #[arg(required = true)]
        projects: Vec<String>,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
}

/// `oidc` commands (plan 23).
#[derive(Subcommand, Debug)]
pub enum OidcCmd {
    /// Print an ID token for the current job, to trade with AWS, GCP, Azure or Vault. Inside a
    /// task only
    Token {
        /// Who the token is for, such as sts.amazonaws.com [default: the project's URL on the
        /// server]
        #[arg(long)]
        audience: Option<String>,
        /// How long it is valid, such as 15m [default: 5m; at most the server's cap]
        #[arg(long, value_parser = humantime::parse_duration)]
        lifetime: Option<Duration>,
    },
    /// List the ID tokens issued to a job (never the tokens themselves)
    List {
        /// The job, by id; defaults to $METOR_CI_JOB_ID or a job token's job
        #[arg(long)]
        job: Option<i64>,
    },
    /// Print the issuer's JWKS, from the server or from key files, for providers that take an
    /// uploaded key set
    Jwks {
        /// Key files to read instead of asking the server: the current key, then previous ones
        #[arg(long = "key", value_name = "PATH")]
        keys: Vec<PathBuf>,
    },
    /// Write the issuer's discovery document and JWKS as static files, to host where cloud
    /// providers can reach them when the server is private
    Export {
        /// The directory to write .well-known/openid-configuration and .well-known/jwks into;
        /// upload its contents to the issuer URL
        #[arg(long)]
        out: PathBuf,
        /// The issuer URL [default: the server's]; required with --key
        #[arg(long)]
        issuer: Option<String>,
        /// Key files to read instead of asking the server: the current key, then previous ones
        #[arg(long = "key", value_name = "PATH", requires = "issuer")]
        keys: Vec<PathBuf>,
    },
}

/// `queue` commands.
#[derive(Subcommand, Debug)]
pub enum QueueCmd {
    /// List queues
    List {
        /// Exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one queue with its active jobs and waiting entries
    Get {
        /// Queue id or name
        queue: String,
    },
    /// Create a queue (admin only)
    Create {
        name: String,
        /// Jobs the queue runs at once
        #[arg(long, default_value_t = 1)]
        concurrency: u32,
        /// Create it paused
        #[arg(long)]
        paused: bool,
    },
    /// Change a queue's concurrency or pause it (admin only)
    Update {
        queue: String,
        #[arg(long)]
        concurrency: Option<u32>,
        /// Stop popping entries; active jobs finish
        #[arg(long, conflicts_with = "resume")]
        pause: bool,
        #[arg(long)]
        resume: bool,
    },
    /// Remove waiting entries
    Remove {
        queue: String,
        #[arg(required = true)]
        entries: Vec<QueueEntryId>,
    },
    /// Move a waiting entry to a position (admin only)
    Move {
        queue: String,
        entry: QueueEntryId,
        /// 1-based position
        #[arg(long)]
        to: usize,
    },
    /// Delete empty, idle queues (admin only)
    Delete {
        #[arg(required = true)]
        queues: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Watch queues live
    Watch {
        queue: Option<String>,
        /// Resume after this event seq
        #[arg(long)]
        since: Option<i64>,
    },
}

/// `spec` commands.
#[derive(Subcommand, Debug)]
pub enum SpecCmd {
    /// List specs
    List {
        /// Exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one spec: its inputs, revision and program
    Get {
        /// Spec id or name
        spec: String,
        /// Print the program too
        #[arg(long)]
        program: bool,
    },
    /// Create a spec from a Starlark file, or update the one with its name (admin only)
    Apply {
        /// The program, a .star file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// The spec's name; defaults to the file's name without its extension
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete specs (admin only); refused while webhooks run them
    Delete {
        #[arg(required = true)]
        specs: Vec<String>,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Run a spec. Missing required inputs are asked for when stdin is a terminal
    Run {
        spec: String,
        /// An input, NAME=VALUE; choices take a comma-separated list
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
        /// Show the jobs and their places in line, without running
        #[arg(long, conflicts_with_all = ["follow", "wait"])]
        preview: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Run a past run again: its exact jobs, or with --latest the newest program
    Rerun {
        spec: String,
        /// The run's number
        run: u64,
        /// Evaluate the newest revision with the run's arguments instead of replaying it
        #[arg(long)]
        latest: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Cancel a run: every unfinished job it made, and its entries waiting in queues
    Cancel {
        spec: String,
        /// The run's number
        run: u64,
    },
    /// A spec's runs, newest first
    Runs {
        spec: String,
        /// Maximum number of runs
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Runs numbered below this one
        #[arg(long)]
        before: Option<u64>,
        /// Metadata KEY=VALUE the run must hold (repeatable)
        #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE", value_parser = parse_meta)]
        meta: Vec<(String, String)>,
    },
    /// A spec's saved programs, newest first
    Revisions {
        spec: String,
        /// Print revision N's program
        #[arg(long)]
        show: Option<u32>,
    },
    /// Evaluate a program locally: its inputs and the jobs it would create
    Check {
        /// The program, a .star file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// An input, NAME=VALUE
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
    },
}

/// `webhook` commands.
#[derive(Subcommand, Debug)]
pub enum WebhookCmd {
    /// List webhooks
    List {
        /// Exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one webhook: its URL, verify mode, `when`, spec and args
    Get {
        /// Webhook id or name
        webhook: String,
    },
    /// Create a webhook from a JSON or TOML file (admin only)
    Create {
        /// Webhook file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Replace a webhook's `spec`, `args`, `when`, verify mode, and body format from a file (admin only)
    Update {
        webhook: String,
        /// The same file format as `create`; its name must match or be the webhook's
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Delete webhooks with their secrets and deliveries (admin only)
    Delete {
        #[arg(required = true)]
        webhooks: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Set or clear a webhook's secret (admin only)
    #[command(subcommand)]
    Secret(SecretCmd),
    /// List a webhook's recent deliveries, newest first
    Deliveries {
        webhook: String,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Show one delivery
    Delivery {
        webhook: String,
        id: DeliveryId,
        /// Print only the body
        #[arg(long)]
        body: bool,
    },
    /// Render the job a payload would create, or send it with --send
    Test {
        webhook: String,
        /// Payload file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// A request header, NAME=VALUE (content-type defaults to application/json)
        #[arg(long = "header")]
        headers: Vec<String>,
        /// A URL query parameter, KEY=VALUE
        #[arg(long = "query")]
        query: Vec<String>,
        /// POST it to /hooks/NAME instead of rendering locally
        #[arg(long)]
        send: bool,
        /// Sign (HMAC) or authenticate (token) the sent delivery with this secret
        #[arg(long, requires = "send")]
        secret: Option<String>,
    },
    /// Watch webhooks live
    Watch {
        webhook: Option<String>,
        /// Resume after this event seq
        #[arg(long)]
        since: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SecretCmd {
    /// Set or rotate the secret; prompts for it unless --generate or --stdin
    Set {
        webhook: String,
        /// Generate a random secret and print it once
        #[arg(long, conflicts_with = "stdin")]
        generate: bool,
        /// Read the secret from stdin
        #[arg(long)]
        stdin: bool,
    },
    /// Remove the secret; a webhook that verifies then rejects every delivery
    Clear { webhook: String },
}

#[derive(Subcommand, Debug)]
pub enum IdentityProviderCmd {
    /// List identity providers
    List {
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one provider and the callback URL to register with it
    Get { provider: String },
    /// Create a provider from a JSON or TOML file
    Create {
        /// Provider file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Replace a provider's settings from a file; its name must match
    Update {
        provider: String,
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Enable or disable sign-in through a provider
    Enable {
        provider: String,
        /// Disable instead
        #[arg(long)]
        off: bool,
    },
    /// Delete providers; their sessions end
    Delete {
        #[arg(required = true)]
        providers: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Set or clear the OAuth client secret
    #[command(subcommand)]
    Secret(ProviderSecretCmd),
    /// Recent sign-in attempts, newest first
    Attempts {
        provider: String,
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ProviderSecretCmd {
    /// Set the client secret; prompts for it unless --stdin
    Set {
        provider: String,
        /// Read the secret from stdin
        #[arg(long)]
        stdin: bool,
    },
    /// Remove the client secret; sign-in through the provider stops
    Clear { provider: String },
}

#[derive(Subcommand, Debug)]
pub enum RoleBindingCmd {
    /// List role bindings
    List {
        /// Only this provider's bindings
        #[arg(long)]
        provider: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show one binding
    Get { binding: String },
    /// Create a binding from a JSON or TOML file
    Create {
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Replace a binding's subject, `when` and grant from a file; its name must match
    Update {
        binding: String,
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Delete bindings; live sessions keep their grant until they end
    Delete {
        #[arg(required = true)]
        bindings: Vec<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Show which bindings would match an identity, and the grant it would get
    Test {
        provider: String,
        /// An identity as JSON ({subject, email, name, groups, claims}), or - for stdin
        #[arg(short = 'f', long = "file", conflicts_with = "attempt")]
        file: Option<String>,
        /// Use the identity of a recorded sign-in attempt
        #[arg(long)]
        attempt: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SessionCmd {
    /// List sessions: every one for admins, your own otherwise
    List {
        /// Only this provider's
        #[arg(long)]
        provider: Option<String>,
        /// Only this subject's
        #[arg(long)]
        subject: Option<String>,
        /// Include revoked and expired sessions
        #[arg(long)]
        all: bool,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Revoke sessions by id
    Revoke {
        #[arg(required = true)]
        ids: Vec<i64>,
    },
}

#[derive(Args, Debug)]
pub struct RunnerListArgs {
    #[arg(long, conflicts_with = "offline")]
    pub online: bool,
    #[arg(long)]
    pub offline: bool,
    /// Exact name
    #[arg(long)]
    pub name: Option<String>,
    #[command(flatten)]
    pub paging: Paging,
}

#[derive(Subcommand, Debug)]
pub enum JobCmd {
    /// List jobs, newest first
    List(JobListArgs),
    /// Show one job and its tasks
    Get { id: JobId },
    /// Create a job from a JSON or TOML file
    Create(JobCreateArgs),
    /// Create a job from flags and a command line
    Run(Box<JobRunArgs>),
    /// Replace a job's states (admin plumbing)
    Update(JobUpdateArgs),
    /// Cancel jobs
    Cancel {
        #[arg(required = true)]
        ids: Vec<JobId>,
        /// Wait until each job is terminal
        #[arg(long)]
        wait: bool,
    },
    /// Delete finished jobs
    Delete {
        #[arg(required = true)]
        ids: Vec<JobId>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Wait for jobs and exit with the worst result
    Wait {
        #[arg(required = true)]
        ids: Vec<JobId>,
        /// Give up after this long (exit 24), e.g. 10m
        #[arg(long, value_parser = humantime::parse_duration)]
        timeout: Option<Duration>,
        #[arg(long)]
        cancel_on_interrupt: bool,
    },
    /// Watch jobs live
    Watch(JobWatchArgs),
    /// Print task logs
    Logs(JobLogsArgs),
}

#[derive(Args, Debug, Default)]
pub struct JobListArgs {
    /// States (comma separated); also `active` and `done`
    #[arg(long, value_delimiter = ',', value_parser = parse_state)]
    pub state: Vec<StateArg>,
    #[arg(long)]
    pub parent: Option<JobId>,
    /// Only jobs without a parent; `--root=false` for only child jobs
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub root: Option<bool>,
    /// Only jobs that depend on this job
    #[arg(long, value_name = "ID")]
    pub depends_on: Option<JobId>,
    /// Owning runner id or name
    #[arg(long)]
    pub runner: Option<String>,
    /// Runner id or name that owns or last owned the job, in any state
    #[arg(long)]
    pub ran_by: Option<String>,
    /// Exact name
    #[arg(long)]
    pub name: Option<String>,
    /// Queue id or name the job was popped from or shares a slot in
    #[arg(long)]
    pub queue: Option<String>,
    /// Webhook id or name whose deliveries created the job
    #[arg(long)]
    pub webhook: Option<String>,
    /// Metadata KEY=VALUE the job must hold (repeatable), such as -m git.branch=main
    #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE", value_parser = parse_meta)]
    pub meta: Vec<(String, String)>,
    /// Jobs in every project, with a PROJECT column, instead of the current project's
    #[arg(long)]
    pub all_projects: bool,
    #[command(flatten)]
    pub paging: Paging,
}

/// The clap value parser for a `-m KEY=VALUE` metadata filter.
pub fn parse_meta(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| format!("{s:?} isn't KEY=VALUE"))
}

/// A `--state` value: one state, or the group `active` or `done`.
#[derive(Clone, Debug, PartialEq)]
pub struct StateArg(pub Vec<JobStateKind>);

/// The clap value parser for [`StateArg`].
pub fn parse_state(s: &str) -> Result<StateArg, UnknownJobState> {
    use JobStateKind as K;
    Ok(StateArg(match s {
        "active" => vec![
            K::Blocked,
            K::Pending,
            K::AwaitingInput,
            K::Claimed,
            K::Running,
            K::Cancelling,
            K::Waiting,
        ],
        "done" => K::TERMINAL.to_vec(),
        s => vec![s.parse()?],
    }))
}

/// Flattens `--state` values into one deduplicated list; `None` when no `--state` was given.
pub fn states(v: &[StateArg]) -> Option<Vec<JobStateKind>> {
    let mut out: Vec<JobStateKind> = Vec::new();
    for k in v.iter().flat_map(|s| &s.0) {
        if !out.contains(k) {
            out.push(*k);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Args, Debug, Default, Clone, Copy)]
pub struct FollowOpts {
    /// Follow the job's transitions and logs; exit with its result
    #[arg(short = 'F', long, conflicts_with = "wait")]
    pub follow: bool,
    /// Wait for the job without logs; exit with its result
    #[arg(short = 'w', long)]
    pub wait: bool,
    /// Cancel the job on Ctrl-C instead of detaching
    #[arg(long)]
    pub cancel_on_interrupt: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFormat {
    Json,
    Toml,
}

#[derive(Args, Debug)]
pub struct JobCreateArgs {
    /// Job file (.json or .toml), or - for stdin
    #[arg(short = 'f', long = "file")]
    pub file: String,
    #[arg(long, value_enum)]
    pub format: Option<FileFormat>,
    /// KEY=VALUE for every task, replacing the file's value; a bare KEY takes its value from
    /// the environment
    #[arg(short, long = "env")]
    pub env: Vec<String>,
    /// Don't set parent from $METOR_CI_JOB_ID or a job token
    #[arg(long)]
    pub no_parent: bool,
    #[command(flatten)]
    pub follow: FollowOpts,
}

#[derive(Args, Debug, Default)]
pub struct JobRunArgs {
    /// Job name [default: job]
    #[arg(long, short)]
    pub name: Option<String>,
    /// A parallel task, KEY=SHELL
    #[arg(long = "task")]
    pub tasks: Vec<String>,
    /// Extra lines for the main task, run before CMD
    #[arg(short = 'c', long = "cmd")]
    pub cmds: Vec<String>,
    /// KEY=VALUE for every task; a bare KEY takes its value from the environment
    #[arg(short, long = "env")]
    pub env: Vec<String>,
    /// Runner selector: key=value (exact) or key~value (contains)
    #[arg(short = 's', long = "selector")]
    pub selectors: Vec<String>,
    #[arg(long = "depends-on")]
    pub depends_on: Vec<JobId>,
    #[arg(long)]
    pub allow_failure: bool,
    /// Run in this queue (id or name); waits for a slot
    #[arg(long, conflicts_with = "depends_on")]
    pub queue: Option<String>,
    /// Timeout for every task, e.g. 30m
    #[arg(long, value_parser = humantime::parse_duration)]
    pub timeout: Option<Duration>,
    /// Key of the main task
    #[arg(long, default_value = "main")]
    pub task_key: String,
    #[arg(long)]
    pub no_parent: bool,
    #[command(flatten)]
    pub follow: FollowOpts,
    /// The main task's command line; a single argument is run as a shell line, like -c
    #[arg(last = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct JobUpdateArgs {
    pub id: JobId,
    /// The edited object (.json or .toml), or - for stdin
    #[arg(
        short = 'f',
        long = "file",
        required_unless_present = "edit",
        conflicts_with = "edit"
    )]
    pub file: Option<String>,
    #[arg(long, value_enum)]
    pub format: Option<FileFormat>,
    /// Edit the job as TOML in $VISUAL / $EDITOR
    #[arg(long)]
    pub edit: bool,
}

#[derive(Args, Debug, Default)]
pub struct JobWatchArgs {
    pub id: Option<JobId>,
    /// States to watch [default: active]
    #[arg(long, value_delimiter = ',', value_parser = parse_state, conflicts_with = "id")]
    pub state: Vec<StateArg>,
    #[arg(long, conflicts_with = "id")]
    pub parent: Option<JobId>,
    /// Resume after this event seq
    #[arg(long)]
    pub since: Option<i64>,
}

#[derive(Args, Debug)]
pub struct JobLogsArgs {
    pub id: JobId,
    /// Tasks to show [default: all]
    pub tasks: Vec<String>,
    /// Follow until every task has finished
    #[arg(short = 'f', long)]
    pub follow: bool,
    /// Only these streams
    #[arg(long)]
    pub stream: Vec<LogStream>,
    /// Always prefix lines with the task key
    #[arg(long, conflicts_with = "no_prefix")]
    pub prefix: bool,
    #[arg(long)]
    pub no_prefix: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleArg {
    Admin,
    Runner,
    User,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxRoleArg {
    Admin,
    User,
}

#[derive(Subcommand, Debug)]
pub enum AuthCmd {
    /// Generate the root key pair, the server's session key pair (--session) or its ID token
    /// signing key (--oidc)
    Keygen {
        /// [default: $XDG_CONFIG_HOME/metor-ci]
        #[arg(long)]
        out_dir: Option<PathBuf>,
        #[arg(long)]
        force: bool,
        /// Write session.key and session.pub, for `auth delegate`
        #[arg(long, conflicts_with = "oidc")]
        session: bool,
        /// Write oidc.key, the RSA key that signs jobs' ID tokens
        #[arg(long)]
        oidc: bool,
    },
    /// Sign a certificate letting the server's session key mint session tokens
    Delegate {
        /// The server's session public key (session.pub)
        #[arg(long)]
        session_pub: PathBuf,
        /// The highest role a session may get
        #[arg(long, value_enum)]
        max_role: MaxRoleArg,
        /// How long the certificate is valid
        #[arg(long, value_parser = humantime::parse_duration, default_value = "365d")]
        ttl: Duration,
        /// [default: $XDG_CONFIG_HOME/metor-ci/root.key]
        #[arg(long)]
        private_key: Option<PathBuf>,
    },
    /// Mint a token signed by the root key
    Mint {
        #[arg(long, value_enum)]
        role: RoleArg,
        /// Required for runner tokens
        #[arg(long, required_if_eq("role", "runner"))]
        runner_name: Option<String>,
        /// Expire after this long; never expires by default
        #[arg(long, value_parser = humantime::parse_duration)]
        ttl: Option<Duration>,
        /// [default: $XDG_CONFIG_HOME/metor-ci/root.key]
        #[arg(long)]
        private_key: Option<PathBuf>,
    },
    /// Decode a token (the configured one by default)
    Inspect {
        /// A token, or - for stdin
        token: Option<String>,
        /// Also verify the signature
        #[arg(long)]
        public_key: Option<PathBuf>,
    },
    /// Sign in through an identity provider in the browser
    Login {
        /// The provider's name; prompts when the server offers several
        provider: Option<String>,
        /// Print the URL instead of opening a browser
        #[arg(long)]
        no_browser: bool,
        /// Trust the server's CA without asking if its SHA-256 fingerprint is this
        #[arg(long, value_name = "SHA256")]
        trust_ca: Option<String>,
    },
    /// Sign out: revoke the session and forget its token
    Logout,
    /// Save a token into a context (the config file, mode 0600)
    SaveToken {
        /// A token, or - for stdin [default: -]
        token: Option<String>,
        /// Trust the server's CA without asking if its SHA-256 fingerprint is this
        #[arg(long, value_name = "SHA256")]
        trust_ca: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ContextCmd {
    /// List the contexts, marking the current one
    List,
    /// Make a context current
    Use {
        /// The context's name
        name: String,
    },
    /// Show a context's settings, with the token described but not shown
    Show {
        /// The context's name [default: the current one]
        name: Option<String>,
    },
    /// Delete a context
    Remove {
        /// The context's name
        name: String,
        /// End its session on the server first
        #[arg(long)]
        sign_out: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Print the config file path and whether it exists
    Path,
    /// Print the effective [cli] settings and their sources
    Show,
}
