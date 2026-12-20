//! The global error-code registry.
//!
//! Every error in metor-ci carries a [`Code`] from this single list, so the CLI shows the same
//! `MCI-NNNN` whether a failure was detected locally or reported by the server. Numbers are
//! stable and never reused: `codes.lock` is an append-only ledger checked by the tests, and
//! `docs/errors.md` is generated from [`REGISTRY`] by `just gen-errors`.

use core::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! codes {
    (@status -) => { None };
    (@status $s:literal) => { Some($s) };
    ($( $v:ident = $num:literal, $name:literal, $status:tt, $help:literal; )*) => {
        /// A registered error code.
        ///
        /// `Unknown` stands in for a code this build doesn't know, such as one sent by a newer
        /// server. It is the only variant without a registry entry.
        #[repr(u16)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code {
            Unknown = 0,
            $($v = $num,)*
        }

        /// Every registered code in ascending numeric order; excludes [`Code::Unknown`].
        pub const REGISTRY: &[Code] = &[$(Code::$v,)*];

        impl Code {
            /// The display id, such as `"MCI-1004"`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::Unknown => "MCI-0000",
                    $(Self::$v => concat!("MCI-", stringify!($num)),)*
                }
            }

            /// The snake_case name sent on the wire, such as `"task_cycle"`.
            pub const fn name(self) -> &'static str {
                match self {
                    Self::Unknown => "unknown",
                    $(Self::$v => $name,)*
                }
            }

            /// The registered HTTP status, or `None` for codes never sent over HTTP.
            pub const fn http_status_opt(self) -> Option<u16> {
                match self {
                    Self::Unknown => None,
                    $(Self::$v => codes!(@status $status),)*
                }
            }

            /// One line of advice shown under the error message. `Unknown` shares the advice of
            /// [`Code::ClientUnknownCode`], the registered code for the same situation.
            pub const fn help(self) -> &'static str {
                match self {
                    Self::Unknown => Self::ClientUnknownCode.help(),
                    $(Self::$v => $help,)*
                }
            }

            /// The registered code with this number; `None` for 0 and unissued numbers.
            pub const fn by_number(n: u16) -> Option<Code> {
                match n {
                    $($num => Some(Self::$v),)*
                    _ => None,
                }
            }
        }
    };
}

codes! {
    // 1000–1099: create validation
    BadTaskKey = 1001, "bad_task_key", 422, "task keys match [a-z0-9_-]{1,64}";
    DuplicateTaskKey = 1002, "duplicate_task_key", 422, "each task key must be unique within the job";
    UnknownTaskDependency = 1003, "unknown_task_dependency", 422, "depends_on must name a task in the same job";
    TaskCycle = 1004, "task_cycle", 422, "task dependencies must form a DAG; remove one of the depends_on edges";
    DuplicateDependency = 1005, "duplicate_dependency", 422, "list each dependency once";
    NoTasks = 1006, "no_tasks", 422, "a job needs at least one task";
    EmptyCmds = 1007, "empty_cmds", 422, "a task needs at least one command";
    TooMany = 1008, "too_many", 422, "a list exceeds its limit (see message)";
    TooLong = 1009, "too_long", 422, "a string exceeds its length limit";
    BadName = 1010, "bad_name", 422, "names match [a-z0-9][a-z0-9_.-]{0,62} and are not reserved (watch); job names are 1-256 printable chars";
    NumericName = 1011, "numeric_name", 422, "names may not be all digits; they would collide with ids";
    BadEnvKey = 1012, "bad_env_key", 422, "env var names match [A-Za-z_][A-Za-z0-9_]*";
    ReservedEnvPrefix = 1013, "reserved_env_prefix", 422, "METOR_CI_* variables are injected by the runner";
    ZeroTimeout = 1014, "zero_timeout", 422, "omit timeout_secs for no timeout";
    SelectorTooComplex = 1015, "selector_too_complex", 422, "selectors allow depth <= 16, <= 256 nodes, and non-empty keys";
    UnsupportedField = 1016, "unsupported_field", 422, "the field is reserved and not supported yet";
    UnknownJobDependency = 1017, "unknown_job_dependency", 422, "depends_on must name existing jobs";
    UnknownParent = 1018, "unknown_parent", 422, "parent must name an existing job";
    NonPendingInitialState = 1019, "non_pending_initial_state", 422, "create jobs and tasks as pending, or omit state";
    TooManyMetadata = 1020, "too_many_metadata", 422, "runner metadata allows <= 64 keys of <= 64 chars";
    UnknownQueue = 1021, "unknown_queue", 422, "queue must name an existing queue by id or name";
    QueueWithDependsOn = 1022, "queue_with_depends_on", 422, "a job in a queue can't have depends_on; enqueue it from a task of the upstream job instead";
    BadConcurrency = 1023, "bad_concurrency", 422, "concurrency is between 1 and 1024; pause the queue to stop it";
    TemplateSyntax = 1024, "template_syntax", 422, "a Starlark `when` or `args` expression doesn't parse; see the path";
    WebhookParent = 1025, "webhook_parent", 422, "webhook jobs are root jobs; remove `parent` from the template";
    BadHeaderName = 1026, "bad_header_name", 422, "verify headers are 1-64 characters of [A-Za-z0-9-]";
    BadRight = 1027, "bad_right", 422, "rights take an operation, a resource and an optional name glob of [A-Za-z0-9._*?-]; jobs (except for answer) and access objects take no name";
    BadSubject = 1028, "bad_subject", 422, "subjects name a user id, a verified email or a group id of 1-256 characters";
    BadProvider = 1029, "bad_provider", 422, "check the provider's URLs (https, or http on localhost), tenant, client id and scopes";
    DependsOnAncestor = 1030, "depends_on_ancestor", 422, "a job cannot depend on its parent or another ancestor, which waits for it; depend on a sibling instead";
    SpecInvalid = 1031, "spec_invalid", 422, "the program must parse, define main(), and give every parameter of main an input default such as string(\"main\")";
    BadArgs = 1032, "bad_args", 422, "the arguments don't pass the spec's inputs; see details for each one";
    BadSpecOutput = 1033, "bad_spec_output", 422, "main must return job() values: each once, depending only on jobs it also returns or that already exist";
    UnknownSpec = 1034, "unknown_spec", 422, "no spec by that name or id; create it with `metor-ci spec apply`";
    BadMetadata = 1035, "bad_metadata", 422, "metadata keys are 1-64 characters of [a-z0-9_.-]; at most 64 keys and 16 KiB per object";
    CrossProject = 1036, "cross_project", 422, "references stay within one project: children, dependencies, queues and specs must be in the job's, run's or webhook's project";
    BadArtifact = 1037, "bad_artifact", 422, "artifact paths are relative with no `.` or `..` parts, digests are lowercase hex SHA-256, contexts are [a-z0-9_.-], and annotation bodies are at most 64 KiB";
    BadAction = 1038, "bad_action", 422, "actions need a label of 1-64 characters, a description of at most 1000, and a spec program that defines main";
    BadAudience = 1039, "bad_audience", 422, "audiences are 1-256 printable characters with no spaces; omit it for the project's default";
    BadLifetime = 1040, "bad_lifetime", 422, "ID token lifetimes are from 60 seconds up to the server's max_lifetime_secs (3600 by default)";
    BadSubTemplate = 1041, "bad_sub_template", 422, "id_token_sub lists 1-16 distinct claim keys, such as project_id, spec_id, run_trigger or run_args.branch";
    BadGate = 1042, "bad_gate", 422, "a gate has no tasks, queue, runner_selector or allow_failure, its values are at most 64 KiB, and an optional gate is a root job";
    // 1100–1199: update / transition validation
    ImmutableField = 1100, "immutable_field", 422, "only state and task states may change after creation";
    IllegalTransition = 1101, "illegal_transition", 422, "this state change is not allowed; see the transition table";
    ServerOnlyTransition = 1102, "server_only_transition", 422, "this state is derived by the server";
    WrongCancelForm = 1103, "wrong_cancel_form", 422, "PUT cancelled for blocked/pending/waiting jobs, cancelling{runner_id} for claimed/running jobs";
    OwnerMismatch = 1104, "owner_mismatch", 422, "cancelling.runner_id must be the job's current runner";
    DependencyNotSatisfied = 1105, "dependency_not_satisfied", 422, "start a task only after its dependencies succeed";
    NotOwner = 1106, "not_owner", 403, "only the owning runner may do this";
    RoleNotAllowed = 1107, "role_not_allowed", 403, "your token's role may not perform this change";
    OutOfScope = 1108, "out_of_scope", 403, "job tokens act only on their own job and its direct children";
    QueueEditNotAllowed = 1109, "queue_edit_not_allowed", 403, "users may only remove queue entries; admins may also reorder them and change the config";
    ServerOwnedField = 1110, "server_owned_field", 422, "this field is maintained by the server; send it back unchanged";
    // 2000–2999: auth (metor-ci-auth)
    Unauthenticated = 2001, "unauthenticated", 401, "send Authorization: Bearer <token>";
    TokenExpired = 2002, "token_expired", 401, "mint a new token";
    TokenScopeInvalid = 2003, "token_scope_invalid", 401, "job tokens are only valid while their job is active";
    Forbidden = 2004, "forbidden", 403, "your token does not grant this operation";
    TokenMalformed = 2005, "token_malformed", -, "the token is not a valid base64 biscuit";
    KeyFileInvalid = 2006, "key_file_invalid", -, "the key file could not be read or parsed";
    MintInvalid = 2007, "mint_invalid", -, "check the role and runner name passed to mint";
    KeyExists = 2008, "key_exists", -, "a key already exists there; pass --force to overwrite";
    WebhookSignatureInvalid = 2009, "webhook_signature_invalid", 401, "the sender's signature or token doesn't match the webhook's secret";
    WebhookSecretMissing = 2010, "webhook_secret_missing", 401, "the webhook verifies deliveries but has no secret; set one with `metor-ci webhook secret set`";
    DelegationInvalid = 2011, "delegation_invalid", 401, "the session certificate is invalid, expired or for another key; run `metor-ci auth delegate` again";
    GrantExceedsDelegation = 2012, "grant_exceeds_delegation", 401, "the session grants more than the server's certificate allows; raise --max-role on `auth delegate` or narrow the binding";
    SessionRevoked = 2013, "session_revoked", 401, "your session was signed out or revoked; sign in again";
    LoginFailed = 2014, "login_failed", 401, "sign-in didn't complete; start again from the sign-in page";
    LoginNoAccess = 2015, "login_no_access", 403, "you signed in, but no role binding grants you anything; ask an admin to add one";
    IdTokenForbidden = 2016, "id_token_forbidden", 403, "only a task of the job, with its own METOR_CI_TOKEN, can request the job's ID tokens";
    OidcKeyInvalid = 2017, "oidc_key_invalid", -, "the ID token signing key must be an RSA private key (PKCS#8 PEM) of at least 2048 bits; make one with `metor-ci auth keygen --oidc`";
    // 3000–3094: API transport
    BadRequest = 3001, "bad_request", 400, "the request was malformed";
    IfMatchMismatch = 3002, "if_match_mismatch", 400, "If-Match must equal the body version";
    FilterNotWatchable = 3003, "filter_not_watchable", 400, "this filter is not supported on watch";
    NotFound = 3004, "not_found", 404, "no object with that id or name";
    VersionConflict = 3005, "version_conflict", 409, "the object changed; re-read it and retry";
    AlreadyExists = 3006, "already_exists", 409, "an object with that name already exists";
    JobNotTerminal = 3007, "job_not_terminal", 409, "only finished jobs can be deleted; cancel it first";
    JobHasDependents = 3008, "job_has_dependents", 409, "an unfinished job depends on this one";
    RunnerBusy = 3009, "runner_busy", 409, "the runner owns active jobs";
    LogSeqConflict = 3010, "log_seq_conflict", 409, "that log seq was already written with different content";
    LogSeqNotIncreasing = 3011, "log_seq_not_increasing", 400, "log seqs must strictly increase per task";
    TaskTerminal = 3012, "task_terminal", 409, "the task has finished; no more logs may be appended";
    ResyncRequired = 3013, "resync_required", 410, "events were pruned; re-list and watch from the returned seq";
    PayloadTooLarge = 3014, "payload_too_large", 413, "the request body is too large";
    PreconditionRequired = 3015, "precondition_required", 428, "PUT requires the current version in the body";
    QueueBusy = 3016, "queue_busy", 409, "remove the queue's entries and let its active jobs finish first";
    WebhookRenderFailed = 3017, "webhook_render_failed", 422, "`when`, `args` or the spec's program failed for this delivery; guard optional fields with `getattr` or `in`";
    ProviderInUse = 3018, "provider_in_use", 409, "role bindings still reference this provider; delete them first";
    ProviderSecretMissing = 3019, "provider_secret_missing", 409, "the provider has no client secret; set one with `metor-ci identity-provider secret set`";
    // 3020–3089: server
    MigrationFailed = 3020, "migration_failed", -, "check database connectivity and migration state";
    BindFailed = 3021, "bind_failed", -, "the listen address is in use or not permitted";
    ProviderUnreachable = 3022, "provider_unreachable", 502, "the identity provider didn't answer as expected; check its URLs and try again";
    SpecFailed = 3023, "spec_failed", 422, "the spec's program raised an error; see the message for where";
    SpecLimit = 3024, "spec_limit", 422, "the spec's program ran out of steps, memory or time";
    SpecInUse = 3025, "spec_in_use", 409, "webhooks still run this spec; point them elsewhere or delete them first";
    ProjectNotEmpty = 3026, "project_not_empty", 409, "delete the project's jobs, specs, webhooks and queues first";
    ProjectRequired = 3027, "project_required", 400, "names are unique per project: use /api/v1/projects/{project}/... or pass --project";
    DefaultProject = 3028, "default_project", 409, "the default project can't be deleted";
    ArtifactStoreFailed = 3029, "artifact_store_failed", 502, "the artifact store couldn't be reached or refused the request; see the server logs";
    ArtifactNotReady = 3030, "artifact_not_ready", 409, "the artifact's bytes haven't been uploaded and completed yet";
    ArtifactExpired = 3031, "artifact_expired", 410, "the artifact's bytes passed the server's retention_days and were deleted";
    BlobAlreadyUploaded = 3032, "blob_already_uploaded", 409, "the artifact is already complete; create a new one to upload again";
    ArtifactUploadMismatch = 3033, "artifact_upload_mismatch", 409, "the store doesn't hold the declared bytes; upload them to the URL from /upload, then complete again";
    ArtifactsDisabled = 3034, "artifacts_disabled", 501, "files and test reports need an S3 store: configure [server.artifacts]";
    IdTokensDisabled = 3035, "id_tokens_disabled", 501, "ID tokens need a signing key and public_url: configure [server.oidc]";
    IdTokenJobInactive = 3036, "id_token_job_inactive", 409, "ID tokens are issued only while the job is claimed, running or cancelling";
    GateNotOpen = 3037, "gate_not_open", 409, "only an open gate can be answered, once; run it again to answer differently";
    Internal = 3090, "internal", 500, "an internal server error occurred; see the server logs";
    Unavailable = 3091, "unavailable", 503, "the server is temporarily unavailable; retry";
    // 3095–3099: database
    DbWrongObjectType = 3095, "db_wrong_object_type", 500, "internal: row type mismatch";
    DbCorruptPayload = 3096, "db_corrupt_payload", 500, "internal: stored payload failed to decode";
    DbBadEventOp = 3097, "db_bad_event_op", 500, "internal: unknown event op";
    // 4000–4999: runner
    ExecutorPrepareFailed = 4001, "executor_prepare_failed", -, "the job environment could not be prepared";
    TaskSpawnFailed = 4002, "task_spawn_failed", -, "the task process could not be started";
    TaskWaitFailed = 4003, "task_wait_failed", -, "waiting on the task process failed";
    RunnerNameLiveElsewhere = 4004, "runner_name_live_elsewhere", -, "another runner with this name is heartbeating; pass --takeover to override";
    RunnerObjectDeleted = 4005, "runner_object_deleted", -, "this runner's object was deleted by an admin";
    UnexpectedTransitionRejected = 4006, "unexpected_transition_rejected", -, "the server rejected a state change the runner expected to be valid";
    WorkDirUnusable = 4007, "work_dir_unusable", -, "check work_dir exists and is writable";
    RecoveryFailed = 4008, "recovery_failed", -, "orphaned jobs could not be abandoned at startup";
    JobTokenMintFailed = 4009, "job_token_mint_failed", -, "the job-scoped token could not be derived";
    ArtifactUploadFailed = 4010, "artifact_upload_failed", -, "a declared artifact or test report could not be uploaded; the task's result is unchanged";
    TestReportParseFailed = 4011, "test_report_parse_failed", -, "test reports must be JUnit XML with a <testsuites> or <testsuite> root";
    // 5000–5099: client
    ClientConnect = 5001, "client_connect", -, "check api_url and that the server is running";
    ClientTimeout = 5002, "client_timeout", -, "the request timed out";
    ClientHttp = 5003, "client_http", -, "an HTTP-level error occurred";
    ClientWsClosed = 5004, "client_ws_closed", -, "the watch connection closed";
    ClientUnexpectedResponse = 5005, "client_unexpected_response", -, "the server returned an unexpected response";
    ClientDecode = 5006, "client_decode", -, "the response could not be decoded";
    ClientInvalidUrl = 5007, "client_invalid_url", -, "api_url is not a valid URL";
    ClientMissingEnv = 5008, "client_missing_env", -, "set METOR_CI_API_URL and METOR_CI_TOKEN or a config file";
    ClientAborted = 5009, "client_aborted", -, "the operation was aborted";
    ClientUnknownCode = 5010, "client_unknown_code", -, "the server sent an error code this client does not know; upgrade metor-ci";
    ClientUntrustedCert = 5011, "client_untrusted_cert", -, "the server's certificate isn't trusted; run `metor-ci auth login` to trust its CA, or pass --ca-cert";
    ClientBadCa = 5012, "client_bad_ca", -, "the configured CA must be a PEM certificate";
    ClientStoreFailed = 5013, "client_store_failed", -, "the artifact store refused the transfer; an upload must send exactly the declared bytes before its URL expires";
    ClientFileFailed = 5014, "client_file_failed", -, "a local file to upload could not be read";
    // 5100–5199: CLI
    Usage = 5101, "usage", -, "see --help";
    JobFileParse = 5102, "job_file_parse", -, "the job file could not be parsed";
    JobFileFormat = 5103, "job_file_format", -, "job files must be .json or .toml (or pass --format)";
    BadSelector = 5104, "bad_selector", -, "selectors look like key=value or key~value";
    BadKv = 5105, "bad_kv", -, "expected KEY=VALUE";
    EditAborted = 5106, "edit_aborted", -, "the editor exited without changes";
    WaitTimeout = 5107, "wait_timeout", -, "the job did not finish before --timeout";
    Interrupted = 5108, "interrupted", -, "interrupted; the job keeps running";
    Io = 5109, "io", -, "an I/O error occurred";
    LoginTimeout = 5110, "login_timeout", -, "the browser didn't finish signing in within five minutes; run `metor-ci auth login` again";
    CertNotTrusted = 5111, "cert_not_trusted", -, "the server's CA was not trusted; answer the prompt, or pass --trust-ca with its fingerprint";
    // 5200–5299: config (shared by CLI, server, and runner)
    ConfigNotFound = 5201, "config_not_found", -, "pass --config, set METOR_CI_CONFIG, or create $XDG_CONFIG_HOME/metor-ci/config.toml";
    ConfigParse = 5202, "config_parse", -, "the config file is not valid TOML";
    ConfigBlockMissing = 5203, "config_block_missing", -, "the config file lacks the block this role needs";
    TokenFileUnreadable = 5204, "token_file_unreadable", -, "check token_path";
    ConfigInvalid = 5205, "config_invalid", -, "a config value is invalid (see message)";
    ContextNotFound = 5206, "context_not_found", -, "run `metor-ci context list` to see the contexts, or `metor-ci auth login` to add one";
    ContextMismatch = 5207, "context_mismatch", -, "a context's token and CA only go to its own api_url; drop --api-url or pick another context";
}

impl Code {
    /// The numeric part of the id, such as `1004`.
    pub const fn number(self) -> u16 {
        self as u16
    }

    /// The HTTP status to send; codes never meant for HTTP map to 500.
    pub const fn http_status(self) -> u16 {
        match self.http_status_opt() {
            Some(s) => s,
            None => 500,
        }
    }

    /// Parses an id such as `"MCI-1004"`; `"MCI-0000"` is [`Code::Unknown`].
    pub fn parse(id: &str) -> Option<Code> {
        match id.strip_prefix("MCI-")?.parse::<u16>().ok()? {
            0 => Some(Code::Unknown),
            n => Code::by_number(n),
        }
    }

    /// The registered code with this wire name, such as `"task_cycle"`.
    pub fn by_name(name: &str) -> Option<Code> {
        REGISTRY.iter().copied().find(|c| c.name() == name)
    }
}

/// Error returned when parsing a string that is not a registered [`Code`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown error code {0:?}")]
pub struct UnknownCode(pub String);

impl core::str::FromStr for Code {
    type Err = UnknownCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| UnknownCode(s.to_owned()))
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Code {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Code {
    /// Unknown ids decode to `Code::Unknown` so old clients can read newer servers' errors.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(Code::parse(&s).unwrap_or(Code::Unknown))
    }
}

/// An error that carries a registered [`Code`].
pub trait Coded {
    /// The code identifying this error.
    fn code(&self) -> Code;

    /// The HTTP status for this error, from the registry.
    fn http_status(&self) -> u16 {
        self.code().http_status()
    }
}

/// Implements [`Coded`] and [`miette::Diagnostic`] for an error type.
///
/// The closure maps a reference to the error to its [`Code`]; the diagnostic's code and help
/// strings then come from the registry. `#[diagnostic(code(..))]` can't be used for this because
/// it takes a path, and `MCI-1004` isn't one.
///
/// ```ignore
/// coded_diagnostic!(MyError, |e| match e {
///     MyError::NotFound(_) => Code::NotFound,
///     MyError::Io(_) => Code::Io,
/// });
/// ```
#[macro_export]
macro_rules! coded_diagnostic {
    ($ty:ty, |$e:ident| $code:expr) => {
        impl $crate::codes::Coded for $ty {
            fn code(&self) -> $crate::codes::Code {
                let $e = self;
                $code
            }
        }

        impl $crate::__miette::Diagnostic for $ty {
            fn code<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
                Some(Box::new($crate::codes::Coded::code(self).as_str()))
            }

            fn help<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
                Some(Box::new($crate::codes::Coded::code(self).help()))
            }
        }
    };
}

#[cfg(test)]
mod tests;
