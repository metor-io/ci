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
    /// Create, inspect, follow, and cancel jobs
    #[command(subcommand)]
    Job(JobCmd),
    /// Manage projects (admin required to modify)
    #[command(subcommand)]
    Project(ProjectCmd),
    /// Manage job queues and queued entries
    #[command(subcommand)]
    Queue(QueueCmd),
    /// Manage webhooks, secrets, and deliveries
    #[command(subcommand)]
    Webhook(WebhookCmd),
    /// Manage job specs and runs
    #[command(subcommand)]
    Spec(SpecCmd),
    /// Read and update metadata on a job, task, or spec run
    #[command(subcommand)]
    Meta(MetaCmd),
    /// Upload, list, and download job artifacts and test reports
    #[command(subcommand)]
    Artifact(ArtifactCmd),
    /// Add, update, or remove a Markdown annotation on a job
    Annotate(AnnotateArgs),
    /// Manage interactive gates (cancel a gate with `job cancel`)
    #[command(subcommand)]
    Gate(GateCmd),
    /// Manage identity providers (admin required to modify)
    #[command(subcommand, name = "identity-provider")]
    IdentityProvider(IdentityProviderCmd),
    /// Manage role bindings (admin required to modify)
    #[command(subcommand, name = "role-binding")]
    RoleBinding(RoleBindingCmd),
    /// List and revoke sign-in sessions
    #[command(subcommand)]
    Session(SessionCmd),
    /// Manage keys, tokens, and authentication
    #[command(subcommand)]
    Auth(AuthCmd),
    /// Request and inspect OIDC ID tokens
    #[command(subcommand)]
    Oidc(OidcCmd),
    /// Inspect CLI configuration
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Manage saved server contexts
    #[command(subcommand)]
    Context(ContextCmd),
    /// Show client and server versions
    Version,
}

/// Which object a `meta` command reads or changes: the current job by default.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct MetaTarget {
    /// Job ID [default: $METOR_CI_JOB_ID or scoped job token]
    #[arg(long)]
    pub job: Option<i64>,
    /// Target a task instead (--task for $METOR_CI_TASK_KEY, or --task=KEY)
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub task: Option<String>,
    /// Target the spec run that created the job
    #[arg(long, conflicts_with = "task")]
    pub run: bool,
}

/// `meta` commands (D155).
#[derive(Subcommand, Debug)]
pub enum MetaCmd {
    /// Show metadata
    Get {
        #[command(flatten)]
        target: MetaTarget,
    },
    /// Merge metadata entries (values are parsed as JSON when valid, otherwise strings)
    Set {
        /// KEY=VALUE pairs (e.g. git.commit=$SHA)
        #[arg(required = true)]
        entries: Vec<String>,
        #[command(flatten)]
        target: MetaTarget,
    },
    /// Remove metadata keys
    Rm {
        #[arg(required = true)]
        keys: Vec<String>,
        #[command(flatten)]
        target: MetaTarget,
    },
}

/// `gate` commands.
#[derive(Subcommand, Debug)]
pub enum GateCmd {
    /// Create a gate (becomes a child of the current job inside a task; with --optional, opens after it succeeds)
    Create(GateCreateArgs),
    /// List open gates awaiting input
    List {
        /// List gates across all projects
        #[arg(long)]
        all_projects: bool,
        #[command(flatten)]
        paging: Paging,
    },
    /// Submit a gate and create its jobs (prompts for missing required inputs when interactive)
    Submit {
        id: JobId,
        /// Input argument as NAME=VALUE (comma-separated for choices; preset:NAME, JSON, or @FILE for stages)
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
        /// Start from previous submission values on a re-run gate
        #[arg(long)]
        prefilled: bool,
        /// Preview the jobs and queue positions without submitting
        #[arg(long, conflicts_with_all = ["follow", "wait"])]
        preview: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Re-run a submitted or finished gate as a new optional gate
    Rerun { id: JobId },
}

/// `gate create`.
#[derive(Args, Debug)]
pub struct GateCreateArgs {
    /// Gate name (also matched by submit permissions)
    #[arg(long)]
    pub name: String,
    /// Starlark program file, or - for stdin
    #[arg(short = 'f', long)]
    pub file: String,
    /// Entry-point function to invoke on submission
    #[arg(long, default_value = "main")]
    pub entry: String,
    /// Context value passed as `ctx.values`, as NAME=VALUE (repeatable)
    #[arg(long = "value", value_name = "NAME=VALUE")]
    pub values: Vec<String>,
    /// Create an optional follow-up gate instead of blocking the run
    #[arg(long)]
    pub optional: bool,
    /// Cancel the gate if not submitted within this duration (e.g. 2h)
    #[arg(long, value_parser = humantime::parse_duration)]
    pub timeout: Option<Duration>,
    /// Upstream job ID to wait for before opening (repeatable)
    #[arg(long = "depends-on", value_name = "ID")]
    pub depends_on: Vec<JobId>,
    /// Do not attach the gate as a child of the current job
    #[arg(long)]
    pub no_parent: bool,
    #[command(flatten)]
    pub follow: FollowOpts,
}

/// `annotate` (plan 20 §7).
#[derive(Args, Debug)]
pub struct AnnotateArgs {
    /// Markdown body (reads from stdin when omitted)
    pub body: Option<String>,
    #[arg(long, value_enum, default_value_t = AnnotationStyleArg::Info)]
    pub style: AnnotationStyleArg,
    /// Annotation card name (replaces an existing card with the same name) [default: default]
    #[arg(long, value_name = "NAME")]
    pub card: Option<String>,
    /// Remove the named annotation card instead of setting it
    #[arg(long, conflicts_with = "body")]
    pub remove: bool,
    /// Job ID [default: $METOR_CI_JOB_ID or scoped job token]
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
    /// Upload files or JUnit XML test reports to a job
    Upload {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Parse files as JUnit XML test reports
        #[arg(long)]
        junit: bool,
        /// Job ID [default: $METOR_CI_JOB_ID or scoped job token]
        #[arg(long)]
        job: Option<i64>,
        /// Task key [default: $METOR_CI_TASK_KEY]
        #[arg(long)]
        task: Option<String>,
    },
    /// List artifacts for a job or project
    List {
        /// Job ID [default: $METOR_CI_JOB_ID or scoped job token]
        #[arg(long)]
        job: Option<i64>,
        /// Filter by task key
        #[arg(long)]
        task: Option<String>,
        /// Filter by kind: file, test_report, or annotation (comma-separated)
        #[arg(long, value_delimiter = ',')]
        kind: Vec<ArtifactKindName>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show artifact details
    Get { id: i64 },
    /// Download an artifact by ID or path
    Download {
        /// Artifact ID or path within the job (e.g. dist/app.tar.gz)
        artifact: String,
        /// Job ID when downloading by path [default: $METOR_CI_JOB_ID or scoped job token]
        #[arg(long)]
        job: Option<i64>,
        /// Output directory
        #[arg(short, long, default_value = ".", conflicts_with = "stdout")]
        dir: PathBuf,
        /// Write content to stdout
        #[arg(long)]
        stdout: bool,
    },
}

/// `runner` commands other than `start`.
#[derive(Subcommand, Debug)]
pub enum RunnerManageCmd {
    /// List runners
    List(RunnerListArgs),
    /// Show runner details
    Get {
        /// Runner ID or name
        runner: String,
    },
    /// Delete runners (admin only)
    Delete {
        #[arg(required = true)]
        runners: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Watch runner events live
    Watch {
        runner: Option<String>,
        /// Resume after this event sequence number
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
    /// List projects
    List {
        #[command(flatten)]
        paging: Paging,
    },
    /// Show project details [default: active project]
    Get { project: Option<String> },
    /// Create a project (admin only)
    Create {
        name: String,
        #[arg(long)]
        description: Option<String>,
        /// Metadata as KEY=VALUE (repeatable; parsed as JSON when valid, otherwise strings)
        #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE")]
        metadata: Vec<String>,
        /// Claim keys for the ID token subject (e.g. project_id,spec_id,run_trigger,run_args.branch)
        #[arg(long, value_delimiter = ',', value_name = "KEYS")]
        id_token_sub: Option<Vec<String>>,
    },
    /// Update a project's description or ID token subject (admin only)
    Update {
        /// Project name [default: active project]
        project: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Claim keys for the ID token subject (comma-separated)
        #[arg(
            long,
            value_delimiter = ',',
            value_name = "KEYS",
            conflicts_with = "default_sub"
        )]
        id_token_sub: Option<Vec<String>>,
        /// Reset to the default ID token subject
        #[arg(long)]
        default_sub: bool,
    },
    /// Delete empty projects (admin only)
    Delete {
        #[arg(required = true)]
        projects: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
}

/// `oidc` commands.
#[derive(Subcommand, Debug)]
pub enum OidcCmd {
    /// Request an ID token for the current job (task environment only)
    Token {
        /// Token audience (e.g. sts.amazonaws.com) [default: project URL on the server]
        #[arg(long)]
        audience: Option<String>,
        /// Token lifetime (e.g. 15m) [default: 5m, up to the server maximum]
        #[arg(long, value_parser = humantime::parse_duration)]
        lifetime: Option<Duration>,
    },
    /// List ID tokens issued to a job (metadata only, never token values)
    List {
        /// Job ID [default: $METOR_CI_JOB_ID or scoped job token]
        #[arg(long)]
        job: Option<i64>,
    },
    /// Print the issuer's JWKS from the server or local key files
    Jwks {
        /// Local key files to read instead of querying the server (current key first, then previous keys)
        #[arg(long = "key", value_name = "PATH")]
        keys: Vec<PathBuf>,
    },
    /// Export the OIDC discovery document and JWKS as static files for external hosting
    Export {
        /// Output directory for .well-known/openid-configuration and .well-known/jwks
        #[arg(long)]
        out: PathBuf,
        /// Issuer URL [default: server issuer]; required with --key
        #[arg(long)]
        issuer: Option<String>,
        /// Local key files to read instead of querying the server (current key first, then previous keys)
        #[arg(long = "key", value_name = "PATH", requires = "issuer")]
        keys: Vec<PathBuf>,
    },
}

/// `queue` commands.
#[derive(Subcommand, Debug)]
pub enum QueueCmd {
    /// List queues
    List {
        /// Filter by exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show queue details, active jobs, and queued entries
    Get {
        /// Queue ID or name
        queue: String,
    },
    /// Create a queue (admin only)
    Create {
        name: String,
        /// Maximum concurrent jobs
        #[arg(long, default_value_t = 1)]
        concurrency: u32,
        /// Start in paused state
        #[arg(long)]
        paused: bool,
    },
    /// Update queue concurrency or pause state (admin only)
    Update {
        queue: String,
        #[arg(long)]
        concurrency: Option<u32>,
        /// Pause the queue (active jobs continue running)
        #[arg(long, conflicts_with = "resume")]
        pause: bool,
        /// Resume the queue
        #[arg(long)]
        resume: bool,
    },
    /// Remove queued entries
    Remove {
        queue: String,
        #[arg(required = true)]
        entries: Vec<QueueEntryId>,
    },
    /// Move a queued entry to a new position (admin only)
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
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Watch queue events live
    Watch {
        queue: Option<String>,
        /// Resume after this event sequence number
        #[arg(long)]
        since: Option<i64>,
    },
}

/// `spec` commands.
#[derive(Subcommand, Debug)]
pub enum SpecCmd {
    /// List specs
    List {
        /// Filter by exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show spec details, inputs, and revision
    Get {
        /// Spec ID or name
        spec: String,
        /// Include the Starlark program source
        #[arg(long)]
        program: bool,
    },
    /// Create or update a spec from a Starlark file (admin only)
    Apply {
        /// Starlark file (.star), or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// Spec name [default: filename stem]
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete specs (admin only)
    Delete {
        #[arg(required = true)]
        specs: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Run a spec (prompts for missing required inputs when interactive)
    Run {
        spec: String,
        /// Input argument as NAME=VALUE (comma-separated for choices)
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
        /// Show the jobs and their places in line, without running
        #[arg(long, conflicts_with_all = ["follow", "wait"])]
        preview: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Re-run a previous spec run
    Rerun {
        spec: String,
        /// Run number
        run: u64,
        /// Re-evaluate the latest revision with the original arguments instead of replaying
        #[arg(long)]
        latest: bool,
        #[command(flatten)]
        follow: FollowOpts,
    },
    /// Cancel unfinished jobs and queued entries for a run
    Cancel {
        spec: String,
        /// Run number
        run: u64,
    },
    /// List runs for a spec, newest first
    Runs {
        spec: String,
        /// Maximum number of runs
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Return runs numbered before this run
        #[arg(long)]
        before: Option<u64>,
        /// Filter by metadata KEY=VALUE (repeatable)
        #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE", value_parser = parse_meta)]
        meta: Vec<(String, String)>,
    },
    /// List saved revisions for a spec, newest first
    Revisions {
        spec: String,
        /// Print source for revision N
        #[arg(long)]
        show: Option<u32>,
    },
    /// Evaluate a spec program locally
    Check {
        /// Starlark file (.star), or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// Input argument as NAME=VALUE
        #[arg(short = 'a', long = "arg")]
        args: Vec<String>,
    },
}

/// `webhook` commands.
#[derive(Subcommand, Debug)]
pub enum WebhookCmd {
    /// List webhooks
    List {
        /// Filter by exact name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show webhook details
    Get {
        /// Webhook ID or name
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
    /// Update a webhook from a JSON or TOML file (admin only)
    Update {
        webhook: String,
        /// Webhook file, or - for stdin (name must match)
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Delete webhooks along with their secrets and delivery history (admin only)
    Delete {
        #[arg(required = true)]
        webhooks: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Set or clear a webhook secret (admin only)
    #[command(subcommand)]
    Secret(SecretCmd),
    /// List recent webhook deliveries, newest first
    Deliveries {
        webhook: String,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Show delivery details
    Delivery {
        webhook: String,
        id: DeliveryId,
        /// Print only the request body
        #[arg(long)]
        body: bool,
    },
    /// Preview the jobs a payload would create, or send it with --send
    Test {
        webhook: String,
        /// Payload file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        /// Request header as NAME=VALUE [default content-type: application/json]
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Query parameter as KEY=VALUE
        #[arg(long = "query")]
        query: Vec<String>,
        /// Send the payload to the webhook endpoint instead of evaluating locally
        #[arg(long)]
        send: bool,
        /// Sign or authenticate the request with this secret
        #[arg(long, requires = "send")]
        secret: Option<String>,
    },
    /// Watch webhook events live
    Watch {
        webhook: Option<String>,
        /// Resume after this event sequence number
        #[arg(long)]
        since: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SecretCmd {
    /// Set or rotate the webhook secret
    Set {
        webhook: String,
        /// Generate a random secret and print it once
        #[arg(long, conflicts_with = "stdin")]
        generate: bool,
        /// Read secret from stdin
        #[arg(long)]
        stdin: bool,
    },
    /// Clear the webhook secret
    Clear { webhook: String },
}

#[derive(Subcommand, Debug)]
pub enum IdentityProviderCmd {
    /// List identity providers
    List {
        #[command(flatten)]
        paging: Paging,
    },
    /// Show identity provider details and callback URL
    Get { provider: String },
    /// Create an identity provider from a JSON or TOML file
    Create {
        /// Provider file, or - for stdin
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Update an identity provider from a JSON or TOML file (name must match)
    Update {
        provider: String,
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Enable or disable an identity provider
    Enable {
        provider: String,
        /// Disable the provider instead
        #[arg(long)]
        off: bool,
    },
    /// Delete identity providers and revoke their active sessions
    Delete {
        #[arg(required = true)]
        providers: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Set or clear the OAuth client secret
    #[command(subcommand)]
    Secret(ProviderSecretCmd),
    /// List recent sign-in attempts, newest first
    Attempts {
        provider: String,
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ProviderSecretCmd {
    /// Set the OAuth client secret
    Set {
        provider: String,
        /// Read secret from stdin
        #[arg(long)]
        stdin: bool,
    },
    /// Clear the OAuth client secret
    Clear { provider: String },
}

#[derive(Subcommand, Debug)]
pub enum RoleBindingCmd {
    /// List role bindings
    List {
        /// Filter by identity provider
        #[arg(long)]
        provider: Option<String>,
        #[command(flatten)]
        paging: Paging,
    },
    /// Show role binding details
    Get { binding: String },
    /// Create a role binding from a JSON or TOML file
    Create {
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Update a role binding from a JSON or TOML file (name must match)
    Update {
        binding: String,
        #[arg(short = 'f', long = "file")]
        file: String,
        #[arg(long, value_enum)]
        format: Option<FileFormat>,
    },
    /// Delete role bindings
    Delete {
        #[arg(required = true)]
        bindings: Vec<String>,
        /// Skip confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Evaluate which bindings match an identity and show the resulting grant
    Test {
        provider: String,
        /// Identity JSON file ({subject, email, name, groups, claims}), or - for stdin
        #[arg(short = 'f', long = "file", conflicts_with = "attempt")]
        file: Option<String>,
        /// Use the identity from a recorded sign-in attempt ID
        #[arg(long)]
        attempt: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SessionCmd {
    /// List active sessions (all sessions for admins, own sessions otherwise)
    List {
        /// Filter by identity provider
        #[arg(long)]
        provider: Option<String>,
        /// Filter by subject
        #[arg(long)]
        subject: Option<String>,
        /// Include revoked and expired sessions
        #[arg(long)]
        all: bool,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Revoke sessions by ID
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
    /// Filter by state (comma-separated; also supports `active` and `done`)
    #[arg(long, value_delimiter = ',', value_parser = parse_state)]
    pub state: Vec<StateArg>,
    #[arg(long)]
    pub parent: Option<JobId>,
    /// Show only root jobs (--root=false for only child jobs)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub root: Option<bool>,
    /// Filter by upstream job dependency
    #[arg(long, value_name = "ID")]
    pub depends_on: Option<JobId>,
    /// Filter by currently owning runner ID or name
    #[arg(long)]
    pub runner: Option<String>,
    /// Filter by runner ID or name that ran or owns the job
    #[arg(long)]
    pub ran_by: Option<String>,
    /// Filter by exact name
    #[arg(long)]
    pub name: Option<String>,
    /// Filter by queue ID or name
    #[arg(long)]
    pub queue: Option<String>,
    /// Filter by triggering webhook ID or name
    #[arg(long)]
    pub webhook: Option<String>,
    /// Filter by metadata KEY=VALUE (repeatable, e.g. -m git.branch=main)
    #[arg(short = 'm', long = "meta", value_name = "KEY=VALUE", value_parser = parse_meta)]
    pub meta: Vec<(String, String)>,
    /// List jobs across all projects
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
    /// Generate a root key pair, server session key pair (--session), or OIDC signing key (--oidc)
    Keygen {
        /// Output directory [default: $XDG_CONFIG_HOME/metor-ci]
        #[arg(long)]
        out_dir: Option<PathBuf>,
        #[arg(long)]
        force: bool,
        /// Write session.key and session.pub for `auth delegate`
        #[arg(long, conflicts_with = "oidc")]
        session: bool,
        /// Write oidc.key (RSA key for signing job ID tokens)
        #[arg(long)]
        oidc: bool,
    },
    /// Issue a delegation certificate allowing the server's session key to sign session tokens
    Delegate {
        /// Path to the server's session public key (session.pub)
        #[arg(long)]
        session_pub: PathBuf,
        /// Maximum role allowed for delegated sessions
        #[arg(long, value_enum)]
        max_role: MaxRoleArg,
        /// Certificate validity duration
        #[arg(long, value_parser = humantime::parse_duration, default_value = "365d")]
        ttl: Duration,
        /// Path to root private key [default: $XDG_CONFIG_HOME/metor-ci/root.key]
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
        /// Token lifetime (no expiration by default)
        #[arg(long, value_parser = humantime::parse_duration)]
        ttl: Option<Duration>,
        /// Path to root private key [default: $XDG_CONFIG_HOME/metor-ci/root.key]
        #[arg(long)]
        private_key: Option<PathBuf>,
    },
    /// Decode and inspect a token [default: configured token]
    Inspect {
        /// Token string, or - for stdin
        token: Option<String>,
        /// Public key file to verify the signature against
        #[arg(long)]
        public_key: Option<PathBuf>,
    },
    /// Sign in through an identity provider in the browser
    Login {
        /// Identity provider name (prompts when multiple providers are configured)
        provider: Option<String>,
        /// Print the sign-in URL instead of opening a browser
        #[arg(long)]
        no_browser: bool,
        /// Trust the server's CA certificate if its SHA-256 fingerprint matches
        #[arg(long, value_name = "SHA256")]
        trust_ca: Option<String>,
    },
    /// Revoke the active session and remove its saved token
    Logout,
    /// Save a token into a server context
    SaveToken {
        /// Token string, or - for stdin [default: -]
        token: Option<String>,
        /// Trust the server's CA certificate if its SHA-256 fingerprint matches
        #[arg(long, value_name = "SHA256")]
        trust_ca: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ContextCmd {
    /// List saved contexts
    List,
    /// Switch the active context
    Use {
        /// Context name
        name: String,
    },
    /// Show context settings
    Show {
        /// Context name [default: active context]
        name: Option<String>,
    },
    /// Remove a saved context
    Remove {
        /// Context name
        name: String,
        /// Revoke the context's session on the server before removing
        #[arg(long)]
        sign_out: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Print the config file path and whether it exists
    Path,
    /// Print effective [cli] settings and their sources
    Show,
}
