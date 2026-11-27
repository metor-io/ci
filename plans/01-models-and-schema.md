# Plan 01 — Shared models & schemas

Builds on [`00-overview.md`](00-overview.md) (it wins on conflict); revision 3 applies D25–D51.
Delivers: workspace and tooling; `metor-ci-types` (domain types, the D47 code registry, and pure
validation/transition/stamping/derivation logic, wasm-safe); and the Postgres schema (SeaORM
migration, entities, conversion) in `metor-ci-server/src/db/`, with smoke tests. **The names in
§2–§3 are stable.** Plan 02 adds the `api` module; plan 03 implements writes per §2.11 and §5.3.

## 1. Workspace & tooling

Root: `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `flake.nix`, `justfile`, and
`docs/errors.md` (generated, §3.4). Crates under `crates/` (D44.13): `metor-ci-types`,
`metor-ci-server` (this plan creates only `db`) and `metor-ci-auth` (empty skeleton, D29). Plans
02–05 add `metor-ci-client`, `-cli`, `-runner` and `metor-ci`.

**Root `Cargo.toml`**

```toml
[workspace]
resolver = "3"
members = ["crates/*"]
[workspace.package]
version = "0.1.0"
edition = "2024"
rust-version = "1.98"
[workspace.lints.clippy]
all = { level = "warn", priority = -1 }
[workspace.dependencies]
metor-ci-types    = { path = "crates/metor-ci-types" }
metor-ci-server   = { path = "crates/metor-ci-server" }
metor-ci-auth     = { path = "crates/metor-ci-auth" }
serde             = { version = "1.0.229", features = ["derive"] }
serde_json        = "1.0.151"
chrono            = { version = "0.4.45", default-features = false, features = ["std", "serde"] }
thiserror         = "2.0.20"
miette            = { version = "7.2", default-features = false }    # binaries add "fancy"
tracing           = "0.1"
tokio             = { version = "1", features = ["macros", "rt-multi-thread"] }
sqlx              = { version = "0.9.1", default-features = false, features = ["postgres", "runtime-tokio", "tls-rustls", "macros", "chrono", "json"] }
sea-orm           = { version = "2.0.4", default-features = false, features = ["sqlx-postgres", "runtime-tokio", "tls-rustls", "macros", "with-chrono", "with-json"] }
sea-orm-migration = { version = "2.0.4", default-features = false, features = ["sqlx-postgres", "runtime-tokio", "tls-rustls"] }
proptest          = "1.11.0"
```

Every crate sets `[lints] workspace = true`. Step 1 checks the sea-orm 2.0.4 feature names and
that sqlx deduplicates (`cargo tree -d -i sqlx`). Only the server and runner enable `chrono/clock`.

**`rust-toolchain.toml`**: `channel = "1.98.0"` (D44.13),
`components = ["rustfmt","clippy","rust-analyzer"]`, `targets = ["wasm32-unknown-unknown"]`.

**`flake.nix`** (single file): inputs nixpkgs (nixos-25.11), crane, rust-overlay and
flake-utils, with the toolchain from `fromRustupToolchainFile`. The devshell has `postgresql_17`,
`sea-orm-cli` 2.x (built in `nix/sea-orm-cli.nix` if nixpkgs only has 1.x), `just`,
`cargo-nextest` and `DATABASE_URL`. `checks` runs clippy, nextest `--skip db_` and the wasm check.

**`justfile`**

```make
export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://metor@127.0.0.1:54329/metor_ci")
pgdata := justfile_directory() / ".dev/pg"
db-up:
    test -d {{pgdata}} || initdb -D {{pgdata}} -U metor --auth=trust
    pg_ctl -D {{pgdata}} status || pg_ctl -D {{pgdata}} -l {{pgdata}}/log -w start \
        -o "-p 54329 -k {{pgdata}} -c listen_addresses=127.0.0.1"
    createdb -h 127.0.0.1 -p 54329 -U metor metor_ci 2>/dev/null || true
db-reset:
    -pg_ctl -D {{pgdata}} stop
    rm -rf {{pgdata}} && just db-up migrate
migrate *args="up":
    cargo run -q -p metor-ci-server --bin metor-ci-migrate -- {{args}}
test *args:
    cargo nextest run --workspace {{args}}
gen-errors:    # appends to codes.lock, rewrites docs/errors.md
    UPDATE_CODES=1 cargo test -p metor-ci-types codes::
check:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo check -p metor-ci-types --target wasm32-unknown-unknown
```

`initdb -U` makes `metor` a superuser, which `#[sqlx::test]` needs to create a database per test.

## 2. `metor-ci-types` domain

```
crates/metor-ci-types/   # deps: serde, serde_json, chrono, thiserror, miette (no default features); dev: proptest
  codes.lock  src/lib.rs (#![forbid(unsafe_code)]; `pub use miette as __miette;`)  src/codes.rs
  src/{ids, object, job, task, runner, selector, event, log, actor, stamp, derive}.rs
  src/validate/{mod, error, names, dag, create, update, delete}.rs   tests/wire.rs (golden JSON)
```

**Time library: chrono.** SeaORM and sqlx default to it, so domain and entity types are shared.
Without `clock` it is wasm-safe; jiff would need conversions at every DB boundary. There is no
clock in this crate (D28): every function that needs the time takes `now: DateTime<Utc>`.

### 2.1 IDs
```rust
macro_rules! id_newtype { ($n:ident) => {
    #[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    #[serde(transparent)] pub struct $n(pub i64);      // + From<i64>, Into<i64>, Display, FromStr
}}
id_newtype!(JobId); id_newtype!(RunnerId); id_newtype!(QueueId /* reserved */);
/// Unique within a job; [a-z0-9_-]{1,64}. Not checked on deserialize; validate_job_create reports BadTaskKey.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(transparent)] pub struct TaskKey(String);
impl TaskKey { pub fn new(s: impl Into<String>) -> Result<Self, InvalidTaskKey>; pub fn as_str(&self) -> &str; }
#[derive(Debug, Clone, thiserror::Error)] #[error("invalid task key {0:?}")] pub struct InvalidTaskKey(pub String);
coded_diagnostic!(InvalidTaskKey, |_e| Code::BadTaskKey);
```

### 2.2 Object envelope and derived block (D36)
```rust
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ObjectType { Job, Runner, Webhook /* reserved */, Queue /* reserved */ }  // url_segment(): "jobs"|"runners"|…

#[derive(Clone, Copy, Debug)]
pub struct DeriveCtx { pub now: DateTime<Utc>, pub runner_stale_after: chrono::TimeDelta }

pub trait Spec: Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + Sync + 'static {
    const TYPE: ObjectType;
    type Id: Copy + Eq + Ord + Hash + Debug + Display + Serialize + DeserializeOwned + From<i64> + Into<i64> + Send + Sync;
    type Derived: Serialize + DeserializeOwned + Default + Clone + PartialEq + Debug + Send + Sync;
    fn derive(&self, ctx: &DeriveCtx) -> Self::Derived;
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct Object<T: Spec> {
    pub id: T::Id,
    pub name: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)] pub derived: T::Derived,   // computed on read/delivery; ignored on write; never persisted
    #[serde(flatten)] pub spec: T,
}
impl<T: Spec> Object<T> { pub fn with_derived(self, ctx: &DeriveCtx) -> Self; }

pub struct JobDerived { pub task_counts: TaskCounts }   // Serialize, Deserialize, Default, …
pub struct TaskCounts { pub pending: u32, pub running: u32, pub succeeded: u32, pub failed: u32, pub cancelled: u32, pub skipped: u32 }
pub struct RunnerDerived { pub online: bool }           // last_seen + runner_stale_after > now
```

`objects.payload` holds only `T`; `derived` is stored nowhere. Specs must not use envelope field
names (tested). `flatten` rules out `deny_unknown_fields`, so unknown fields are ignored.

### 2.3 Job
```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Job {
    pub tasks: Vec<Task>,
    #[serde(default)] pub state: JobState,
    #[serde(default)] pub depends_on: Vec<JobId>,
    #[serde(default)] pub parent: Option<JobId>,
    #[serde(default)] pub queue: Option<QueueId>,
    #[serde(default)] pub runner_selector: RunnerSelector,
    #[serde(default)] pub allow_failure: bool,
}

/// Every timestamp is server-stamped (D28) and `#[serde(default)]` (epoch), so clients may omit it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Blocked,
    #[default] Pending,
    Claimed    { runner_id: RunnerId, #[serde(default)] claimed_at: DateTime<Utc> },
    Running    { runner_id: RunnerId, #[serde(default)] started_at: DateTime<Utc> },
    Cancelling { runner_id: RunnerId, #[serde(default)] requested_at: DateTime<Utc> },   // D46
    Succeeded  { #[serde(default)] finished_at: DateTime<Utc> },
    Failed     { reason: JobFailure, #[serde(default)] finished_at: DateTime<Utc> },
    Cancelled  { #[serde(default)] finished_at: DateTime<Utc> },
    Skipped    { #[serde(default)] finished_at: DateTime<Utc> },
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobFailure { TaskFailed, RunnerLost, RunnerError }                              // D27

pub enum JobStateKind { Blocked, Pending, Claimed, Running, Cancelling, Succeeded, Failed, Cancelled, Skipped }
// snake_case serde/Display/FromStr; JobStateKind::TERMINAL
impl JobState { pub fn kind(&self) -> JobStateKind; pub fn is_terminal(&self) -> bool; pub fn owner(&self) -> Option<RunnerId>; }
impl Job { pub fn task(&self, key: &str) -> Option<&Task>; pub fn dep_outcome(&self) -> DepOutcome; pub fn task_counts(&self) -> TaskCounts; }
```

On the wire, every field is always serialized (`null`/`[]` included), the envelope and spec are
flat, and the state nests as `"state":{"state":"running","runner_id":3,"started_at":"…"}`.

### 2.4 Task
```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Task {
    pub id: TaskKey,
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub env_vars: BTreeMap<String, String>,
    pub cmds: Vec<String>,
    #[serde(default)] pub depends_on: Vec<TaskKey>,
    #[serde(default)] pub timeout_secs: Option<u64>,
    #[serde(default)] pub allow_failure: bool,
    #[serde(default)] pub state: TaskState,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    #[default] Pending,
    Running   { #[serde(default)] started_at: DateTime<Utc> },
    Succeeded { #[serde(default)] finished_at: DateTime<Utc>, #[serde(default)] artifacts: Vec<serde_json::Value> },
    Failed    { reason: TaskFailure, #[serde(default)] finished_at: DateTime<Utc>, #[serde(default)] artifacts: Vec<serde_json::Value> },
    Cancelled { #[serde(default)] finished_at: DateTime<Utc> },
    Skipped   { #[serde(default)] finished_at: DateTime<Utc> },
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskFailure {
    ExitCode { code: i32 }, Signal { signal: i32 }, Timeout, RunnerLost,
    RunnerError { code: String /* registry "MCI-4xxx" */, message: String },   // plan 05 request
}
// TaskStateKind; Task::{display_name, dep_outcome}; TaskState::{kind, is_terminal}
```

### 2.5 Runner and selector
```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Runner {
    #[serde(default)] pub metadata: BTreeMap<String, serde_json::Value>,   // owned by the runner (D34)
    #[serde(default)] pub last_seen: DateTime<Utc>,                        // server-stamped
}
impl Runner { pub fn is_online(&self, now: DateTime<Utc>, stale_after: chrono::TimeDelta) -> bool; }
pub mod well_known { pub const OS: &str = "os"; pub const ARCH: &str = "arch"; pub const CORE_COUNT: &str = "core_count";
                     pub const MEMORY: &str = "memory"; pub const TAGS: &str = "tags"; }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]                            // D45
pub enum RunnerSelector {
    Exact    { key: String, value: serde_json::Value },
    Contains { key: String, value: serde_json::Value },
    Any      { selectors: Vec<RunnerSelector> },
    All      { selectors: Vec<RunnerSelector> },
}   // Default = All { [] }; fns matches(&BTreeMap<..>) -> bool, depth(), node_count(), builders
```

`matches`: `Exact` needs the key present and `json_eq`. `Contains` is array membership, or a
substring test when both are strings; otherwise false. `Any{[]}` is false and `All{[]}` true.
`json_eq` is `Value` equality with numbers compared numerically.

### 2.6 Events, logs, actor
```rust
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", bound = "")]
pub enum Event<T: Spec> {
    Create { seq: i64, object: Object<T> },
    Update { seq: i64, object: Object<T> },
    Delete { seq: i64, id: T::Id },
}   // seq(), id()

pub enum LogStream { Stdout, Stderr, System }       // snake_case; matches the log_chunks CHECK

/// Resolved from the biscuit by the server (D30/D31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor { Admin, User, Runner(RunnerId), Job(JobId) /* job_scope token; never also a Runner */, Server }
/// Registration happens before the runner has an id (D34).
#[derive(Clone, Copy, Debug)]
pub enum RunnerCreator<'a> { Admin, Runner { bound_name: &'a str } }
```

### 2.7 Validation errors
```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{path}: {message}")]
pub struct Violation { pub path: String /* JSON pointer */, pub code: Code, pub message: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{}{}", violations[0].message, if violations.len() > 1 { format!(" (and {} more)", violations.len() - 1) } else { String::new() })]
pub struct ValidationError { pub violations: Vec<Violation> }   // never empty
impl ValidationError { pub fn code(&self) -> Code { self.violations[0].code } pub fn http_status(&self) -> u16; }
coded_diagnostic!(ValidationError, |e| e.code(), related = |e| e.violations.iter());
coded_diagnostic!(Violation, |v| v.code);
```

Validators sort **403 violations first**, then 409, then 422, so the first violation decides
the top-level code and status (plan 02's `from_validation`). Create collects every violation;
update reports the first per category.

### 2.8 Validation functions

**Names**
- `validate_job_name`: 1–256 chars, no control characters (D19).
- `validate_addressable_name`: `^[a-z0-9][a-z0-9_.-]{0,62}$` (`BadName`), **not all digits**
  (`NumericName`, D34), and not in `RESERVED_NAMES = ["watch"]` (`BadName`, D60).

**Task DAG**: `validate_task_graph(&[Task]) -> Vec<Violation>` and
`topo_order(&[Task]) -> Result<Vec<usize>, Vec<TaskKey>>` (Kahn). It checks key format
(`BadTaskKey`), unique keys (`DuplicateTaskKey`), that dependencies exist
(`UnknownTaskDependency`), no repeated entries (`DuplicateDependency`), and no self-dependency or
cycle (`TaskCycle`, members listed).

**Create**

```rust
pub const DEFAULT_JOB_NAME: &str = "job";                                   // D59
/// Actor-free shape checks; the CLI runs it locally before POSTing (D59).
pub fn validate_job_spec(name: &str, job: &Job) -> Result<(), ValidationError>;
/// Actor checks + validate_job_spec. The server fills `parent = Some(n)` for Job(n) BEFORE calling (D59).
pub fn validate_job_create(name: &str, job: &Job, actor: &Actor) -> Result<(), ValidationError>;
pub fn validate_runner_create(name: &str, runner: &Runner, creator: RunnerCreator<'_>) -> Result<(), ValidationError>;
```

`validate_job_create` (actor part): `actor` ∈ {Admin, User, Job(n)} (`RoleNotAllowed`); `Job(n)`
requires `parent == Some(n)` (D31, `OutOfScope`; only fails if the server skipped the fill).
`validate_job_spec`:
- `validate_job_name`. All states `Pending` (`NonPendingInitialState`); `queue` is `None` (`UnsupportedField`); 1–500
  tasks (D44.3, `NoTasks`/`TooMany`) with a valid DAG.
- Per task: 1–1000 `cmds` (`EmptyCmds`/`TooMany`); `name` ≤ 256 (`TooLong`);
  `timeout_secs != Some(0)` (`ZeroTimeout`); env keys `^[A-Za-z_][A-Za-z0-9_]*$` (`BadEnvKey`),
  not `METOR_CI_*` (`ReservedEnvPrefix`, D38).
- `depends_on` ≤ 500 entries, no duplicates. The server checks that dependencies and parent exist
  (`UnknownJobDependency`, `UnknownParent`). Job cycles are impossible: dependencies already
  exist and are immutable.
- Selector depth ≤ 16, ≤ 256 nodes, non-empty keys (`SelectorTooComplex`).

`validate_runner_create`: for `Runner { bound_name }`, `name == bound_name` (`OutOfScope`);
addressable name (`BadName`/`NumericName`); metadata ≤ 64 keys of ≤ 64 chars
(`TooManyMetadata`). A duplicate name is the server's unique-index 409.

**Mutable fields on PUT**

| Object | Field | Who may change it |
|---|---|---|
| any | `id`, `version`, `created_at`, `updated_at`, `derived` | nobody. `version` is the CAS value (D33). `derived` is ignored. |
| Job | `name` and everything except `state` / `tasks[i].state` (task order included) | nobody (`ImmutableField`) |
| Job | `state`, `tasks[i].state` | per the tables below |
| Runner | `name` | nobody (the token binding depends on it) |
| Runner | `metadata` | only the runner itself (D34) |
| Runner | `last_seen` | never the client. The server sets it to `now` on a self-PUT. |

The Job rule is checked as `strip_mutable(&old) == strip_mutable(&new)`, which resets every state
to `Pending`. When that fails, a field diff produces the paths.

```rust
pub enum JobUpdate { Change, NoOp }
pub fn validate_job_update(old: &Object<Job>, new_name: &str, new: &Job, actor: &Actor) -> Result<JobUpdate, ValidationError>; // `new` already stamped
pub enum RunnerUpdate { Touch, Change, NoOp }
pub fn validate_runner_update(old: &Object<Runner>, new_name: &str, new: &Runner, actor: &Actor) -> Result<RunnerUpdate, ValidationError>;
pub fn validate_job_delete(old: &Object<Job>, non_terminal_dependents: &[JobId]) -> Result<(), ValidationError>; // JobNotTerminal | JobHasDependents
```

**No-op (D58).** After stamping, `old.name == new_name && old.spec == *new` gives `NoOp`: the
server returns the current object with no write, no bump and no event. Authorization still runs
first, so a forbidden actor gets 403 even for an unchanged body. For runners, a self-PUT always
restamps `last_seen`, so it is `Touch`, never `NoOp`; `NoOp` covers a PUT whose stamped body is
identical.
Only `Runner(old.id)` may PUT a runner (another runner: `NotOwner`; others: `RoleNotAllowed`).
**Touch (D35):** unchanged name and metadata means CAS on `version`, then only
`last_seen`/`updated_at` change, with no bump and no event. The runner-DELETE 409 (D44.1,
`RunnerBusy`) needs a DB query, so it is plan 03's.

**Job transitions.** These are checked when `old.state != new.state`. "u" means Admin, User, or
`Job(n)` in scope, i.e. the job is `n` or `parent == Some(n)` (D31; otherwise `OutOfScope`).

| old → new | actor | condition / code on failure |
|---|---|---|
| `pending → claimed{runner_id}` | Runner(r) | `runner_id == r`, else `NotOwner` |
| `claimed{r} → running{r}` | Runner(r) | owner |
| `claimed\|running\|cancelling{r} → failed{runner_lost}` | Runner(r) | owner **abandons** (D27). Tasks unchanged in the same PUT, else `IllegalTransition`. |
| `blocked\|pending → cancelled` | u | D51 form 1 |
| `claimed{r}\|running{r} → cancelling{runner_id}` | u | D51 form 2. `runner_id == r`, else `OwnerMismatch` (422). |
| `blocked\|pending → cancelling`, `claimed\|running → cancelled` by u | — | `WrongCancelForm` (422). Its help text names the right form, which the client helper relies on. |
| `blocked → pending\|skipped` | Server | — |
| `running\|cancelling → succeeded\|failed{task_failed\|runner_error}\|cancelled` | Server | only through `derive_job_result` |
| `claimed\|running\|cancelling → failed{runner_lost}` | Server | reaper |
| any other server-only target from a client | — | `ServerOnlyTransition` (422) |
| anything else | — | `IllegalTransition`. Same variant with different non-time fields: `ImmutableField`. |

**Task transitions.** These are checked per task where `old != new`. The actor must be
`Runner(r)`, and the job's **new** state must be `running{r}` or `cancelling{r}`, so a claim, a
start and task starts can share one PUT. Other actors get `RoleNotAllowed`.

| old → new | condition |
|---|---|
| `pending → running` | job state is `running`. Every dependency's new state is satisfied, else `DependencyNotSatisfied`. |
| `pending → failed{runner_error}` | setup failure (D27) |
| `running → succeeded` / `failed{exit_code\|signal\|timeout\|runner_error}` | — |
| `pending\|running → cancelled` | job state is `cancelling` |
| `pending → skipped`, `* → failed{runner_lost}` | `ServerOnlyTransition` |

`validate_job_update(.., &Actor::Server)` accepts exactly the Server rows. The server uses it as a
`debug_assert!`.

### 2.9 Stamping (D28)
```rust
/// Runs BEFORE validation. For the job state and each task state: same kind and same non-time
/// fields as old → copy old's timestamps; otherwise every timestamp becomes `now`.
pub fn stamp_job_update(old: &Job, new: &mut Job, now: DateTime<Utc>);
pub fn stamp_runner_update(old: &Runner, new: &mut Runner, actor: &Actor, now: DateTime<Utc>); // self-PUT → last_seen = now
pub fn stamp_runner_create(new: &mut Runner, now: DateTime<Utc>);
```

### 2.10 Derivation
```rust
pub enum DepOutcome { Satisfied, Poisoned, Waiting }
// Succeeded, or Failed (any reason) with allow_failure → Satisfied; Failed/Cancelled/Skipped → Poisoned; else Waiting.
pub enum Readiness { Ready, Blocked, Skip }
pub fn job_readiness<'a>(deps: impl IntoIterator<Item = &'a Job>) -> Readiness; // any Poisoned → Skip; any Waiting → Blocked; else Ready
/// Blocked/Pending only: Ready → Pending; Skip → Skipped{now} and pending tasks → Skipped. Returns whether it changed anything.
pub fn apply_readiness(job: &mut Job, r: Readiness, now: DateTime<Utc>) -> bool;
/// Transitively skips Pending tasks with a Poisoned dependency (topo order).
pub fn task_skip_cascade(tasks: &mut [Task], now: DateTime<Utc>) -> Vec<TaskKey>;
/// Running/cancelling with all tasks terminal: non-allowed Failed tasks → Failed{runner_error} if ALL
/// are RunnerError, else Failed{task_failed}; else any Cancelled → Cancelled; else Succeeded.
pub fn derive_job_result(job: &Job, now: DateTime<Utc>) -> Option<JobState>;
/// Job → Failed{runner_lost}; Running tasks → Failed{runner_lost}; Pending → Skipped (reaper, abandon).
pub fn finalize_lost_job(job: &mut Job, now: DateTime<Utc>) -> bool;
pub struct Reconciled { pub skipped_tasks: Vec<TaskKey>, pub became_terminal: bool }
/// Post-validation: (1) Cancelled from blocked/pending → pending tasks Cancelled; (2) an abandon →
/// finalize_lost_job; (3) task_skip_cascade; (4) derive_job_result.
pub fn reconcile_job(job: &mut Job, now: DateTime<Utc>) -> Reconciled;
```

**2.11 Server write flow for a job PUT (for plan 03):** `SELECT … FOR UPDATE` → `stamp_job_update` → `validate_job_update` (`NoOp` → return the current
object) → `reconcile_job` → stage the update; `commit()` writes it with its event (§5.3). If the job became terminal, load its dependents through the GIN index; for each
Blocked one, run `job_readiness` + `apply_readiness`, then a CAS write and event.

## 3. Error-code registry (`metor_ci_types::codes`, D47)

### 3.1 The macro

Modeled on metor-fsw-3's `framework_errors!`: one declarative invocation is the single source,
and `#[repr(u16)]` discriminants are the numbers. Entries are
`Variant = number, "name", http_status, "help";`, where `http_status` is a literal or `-` for
codes never sent over HTTP (CLI, runner, config). The snake_case name is spelled out because
`macro_rules!` cannot convert case without a proc macro; `names_snake_case_match_variants` checks it.

```rust
macro_rules! codes {
    (@st -) => { None }; (@st $s:literal) => { Some($s) };
    ($( $(#[$m:meta])* $v:ident = $num:literal, $name:literal, $status:tt, $help:literal; )*) => {
        #[repr(u16)] #[non_exhaustive] #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code { Unknown = 0 /* a newer peer's code */, $($(#[$m])* $v = $num,)* }
        #[derive(Debug)] pub struct CodeInfo { pub code: Code, pub number: u16, pub id: &'static str,
                              pub name: &'static str, pub http_status: Option<u16>, pub help: &'static str }
        pub const REGISTRY: &[CodeInfo] = &[$(CodeInfo { code: Code::$v, number: $num,
            id: concat!("MCI-", stringify!($num)), name: $name, http_status: codes!(@st $status), help: $help },)*];
        impl Code {
            pub const fn number(self) -> u16 { self as u16 }
            pub const fn as_str(self) -> &'static str { match self { Self::Unknown => "MCI-0000", $(Self::$v => concat!("MCI-", stringify!($num)),)* } }
            pub const fn name(self) -> &'static str { match self { Self::Unknown => "unknown", $(Self::$v => $name,)* } }
            pub const fn http_status_opt(self) -> Option<u16> { match self { Self::Unknown => None, $(Self::$v => codes!(@st $status),)* } }
            pub const fn http_status(self) -> u16 { match self.http_status_opt() { Some(s) => s, None => 500 } }
            pub const fn help(self) -> &'static str { match self { Self::Unknown => "unrecognized code; upgrade metor-ci", $(Self::$v => $help,)* } }
            pub const fn by_number(n: u16) -> Option<Code> { match n { $($num => Some(Self::$v),)* _ => None } }
            pub fn parse(id: &str) -> Option<Code>;     // "MCI-1004" → by_number
            pub fn by_name(name: &str) -> Option<Code>; // linear scan of REGISTRY
            pub fn info(self) -> Option<&'static CodeInfo>;
        }
    };
}
```

Duplicate numbers fail to compile (repeated discriminant). `Code` serializes as `as_str()`;
an unknown id deserializes to `Code::Unknown`, never an error, so old clients decode newer
servers' violations. Wasm-safe: statuses are plain `u16`s, with no `http` crate. A non-HTTP
code that reaches the wire maps to 500.

### 3.2 miette integration: a helper macro, not `#[derive(Diagnostic)]`

`#[diagnostic(code(...))]` takes a path token (`my::code`). `MCI-1004` is not a valid path, and
an attribute cannot call `Code::X.as_str()`. A literal in the attribute would also duplicate the
registry. So every coded error implements `Diagnostic` through one macro:

```rust
pub trait Coded { fn code(&self) -> Code; fn http_status(&self) -> u16 { self.code().http_status() } }

#[macro_export]
macro_rules! coded_diagnostic {
    ($ty:ty, |$s:ident| $code:expr $(, related = |$r:ident| $rel:expr)?) => {
        impl $crate::codes::Coded for $ty { fn code(&self) -> $crate::codes::Code { let $s = self; $code } }
        impl $crate::__miette::Diagnostic for $ty {
            fn code<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> { Some(Box::new($crate::codes::Coded::code(self).as_str())) }
            fn help<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> { Some(Box::new($crate::codes::Coded::code(self).help())) }
            $( fn related<'a>(&'a self) -> Option<Box<dyn Iterator<Item = &'a dyn $crate::__miette::Diagnostic> + 'a>> {
                   let $r = self; Some(Box::new($rel.map(|d| d as &dyn $crate::__miette::Diagnostic))) } )?
        }
    };
}
// Usage: coded_diagnostic!(ConvertError, |e| match e { ConvertError::WrongType{..} => Code::DbWrongObjectType, … });
```

Why: the registry stays the only place a code string exists; the exhaustive `match` makes a
new variant without a code a compile error, which enforces D47's "every variant is registered"
through the type checker; `related` lets the CLI print every violation. Errors that need `labels`/`source_code` (for example plan 04's config spans) write
`impl Diagnostic` by hand and return `Coded::code(self).as_str()` from `code()`.

**3.3 Never-reuse ledger (`crates/metor-ci-types/codes.lock`).**
One sorted line per code ever issued (`1004 task_cycle`; retired: `1019 old_name retired`). The
test `codes::tests::ledger` fails if a registry entry is missing from the lock
(`just gen-errors` appends it), if a name differs from its lock line (a rename is a reuse), if a
lock line is absent from the registry without `retired`, if a retired number reappears, or if
numbers are duplicated, unsorted, or outside 1000–5999. The lock is append-only, so edits show up
in review as modified lines.

**3.4 `docs/errors.md`.**
`codes::tests::docs_up_to_date` renders `REGISTRY` as a markdown table grouped by range and
compares it with `docs/errors.md`. `UPDATE_CODES=1` rewrites the file. No xtask; CI fails on drift.

### 3.5 Allocation (mirrors the overview's authoritative table)

The registry's single `codes!` invocation holds exactly these entries, one block per owner.
Numbering is compact, with no unissued gaps; 1200–1999 is reserved for future domain codes.
"–" means not sent over HTTP.

| Codes | Owner | Entries (name, HTTP) |
|---|---|---|
| 0 | 01 | `unknown` 500 |
| 1001–1020, 1100–1108 | 01 | see the table below |
| 2001–2008 | auth | `unauthenticated` 401, `token_expired` 401, `token_scope_invalid` 401, `forbidden` 403, `token_malformed` –, `key_file_invalid` –, `mint_invalid` –, `key_exists` – |
| 3001–3015 | 02 | `bad_request` 400, `if_match_mismatch` 400, `filter_not_watchable` 400, `not_found` 404, `version_conflict` 409, `already_exists` 409, `job_not_terminal` 409, `job_has_dependents` 409, `runner_busy` 409, `log_seq_conflict` 409, `log_seq_not_increasing` 400, `task_terminal` 409, `resync_required` 410, `payload_too_large` 413, `precondition_required` 428 |
| 3020–3021 | 03 | `migration_failed` –, `bind_failed` – |
| 3090–3091 | 02 | `internal` 500, `unavailable` 503 |
| 3095–3097 | 01 | `db_wrong_object_type`, `db_corrupt_payload`, `db_bad_event_op` (all 500) |
| 4001–4009 | 05 | `executor_prepare_failed`, `task_spawn_failed`, `task_wait_failed`, `runner_name_live_elsewhere`, `runner_object_deleted`, `unexpected_transition_rejected`, `work_dir_unusable`, `recovery_failed`, `job_token_mint_failed` (all –) |
| 5001–5010 | 02 (client) | `client_connect`, `client_timeout`, `client_http`, `client_ws_closed`, `client_unexpected_response`, `client_decode`, `client_invalid_url`, `client_missing_env`, `client_aborted`, `client_unknown_code` (all –; CLI exit code 6) |
| 5101–5109 | 04 | `usage`, `job_file_parse`, `job_file_format`, `bad_selector`, `bad_kv`, `edit_aborted`, `wait_timeout`, `interrupted`, `io` (all –) |
| 5201–5205 | 04 (used by 03, 05) | `config_not_found`, `config_parse`, `config_block_missing`, `token_file_unreadable`, `config_invalid` (all –) |

`validate_job_delete` uses `JobNotTerminal` (3007) and `JobHasDependents` (3008). The plan-01
entries:

| # | Variant / name | HTTP | help |
|---|---|---|---|
| 1001 | `BadTaskKey` / `bad_task_key` | 422 | task keys match `[a-z0-9_-]{1,64}` |
| 1002 | `DuplicateTaskKey` / `duplicate_task_key` | 422 | each task key must be unique within the job |
| 1003 | `UnknownTaskDependency` / `unknown_task_dependency` | 422 | `depends_on` must name a task in the same job |
| 1004 | `TaskCycle` / `task_cycle` | 422 | task dependencies must form a DAG |
| 1005 | `DuplicateDependency` / `duplicate_dependency` | 422 | list each dependency once |
| 1006 | `NoTasks` / `no_tasks` | 422 | a job needs at least one task (D44.3) |
| 1007 | `EmptyCmds` / `empty_cmds` | 422 | a task needs at least one command |
| 1008 | `TooMany` / `too_many` | 422 | a list exceeds its limit (see message) |
| 1009 | `TooLong` / `too_long` | 422 | a string exceeds its length limit |
| 1010 | `BadName` / `bad_name` | 422 | names match `[a-z0-9][a-z0-9_.-]{0,62}` and aren't reserved (`watch`); job names are 1–256 printable chars |
| 1011 | `NumericName` / `numeric_name` | 422 | names may not be all digits; they would collide with ids (D34) |
| 1012 | `BadEnvKey` / `bad_env_key` | 422 | env var names match `[A-Za-z_][A-Za-z0-9_]*` |
| 1013 | `ReservedEnvPrefix` / `reserved_env_prefix` | 422 | `METOR_CI_*` is injected by the runner |
| 1014 | `ZeroTimeout` / `zero_timeout` | 422 | omit `timeout_secs` for no timeout |
| 1015 | `SelectorTooComplex` / `selector_too_complex` | 422 | selectors: depth ≤ 16, ≤ 256 nodes, non-empty keys |
| 1016 | `UnsupportedField` / `unsupported_field` | 422 | the field is reserved (e.g. `queue`) |
| 1017 | `UnknownJobDependency` / `unknown_job_dependency` | 422 | `depends_on` must name existing jobs |
| 1018 | `UnknownParent` / `unknown_parent` | 422 | `parent` must name an existing job |
| 1019 | `NonPendingInitialState` / `non_pending_initial_state` | 422 | create jobs and tasks as `pending` (or omit `state`) |
| 1020 | `TooManyMetadata` / `too_many_metadata` | 422 | runner metadata: ≤ 64 keys of ≤ 64 chars |
| 1100 | `ImmutableField` / `immutable_field` | 422 | only `state` and task states may change after creation |
| 1101 | `IllegalTransition` / `illegal_transition` | 422 | see the transition table in docs |
| 1102 | `ServerOnlyTransition` / `server_only_transition` | 422 | this state is derived by the server |
| 1103 | `WrongCancelForm` / `wrong_cancel_form` | 422 | PUT `cancelled` for blocked/pending jobs, `cancelling{runner_id}` for claimed/running (D51) |
| 1104 | `OwnerMismatch` / `owner_mismatch` | 422 | `cancelling.runner_id` must be the job's current runner |
| 1105 | `DependencyNotSatisfied` / `dependency_not_satisfied` | 422 | start a task only after its dependencies succeed |
| 1106 | `NotOwner` / `not_owner` | 403 | only the owning runner may do this |
| 1107 | `RoleNotAllowed` / `role_not_allowed` | 403 | your token's role may not perform this change |
| 1108 | `OutOfScope` / `out_of_scope` | 403 | job tokens act only on their job and its direct children (D31) |
| 3095–97 | `DbWrongObjectType`, `DbCorruptPayload`, `DbBadEventOp` (`db_wrong_object_type`, …) | 500 | internal: row type mismatch / payload decode failure / unknown event op |

## 4. Where the DB code lives

**Decision: `crates/metor-ci-server/src/db/`.** The overview assigns migrations and entities to
the server, and the schema is small.

No migration crate: `[[bin]] metor-ci-migrate` runs `sea_orm_migration::cli::run_cli(Migrator)`;
sea-orm-cli only generates and cross-checks. `serve` runs `Migrator::up` (D44.6). No sqlx migrator.

```
crates/metor-ci-server/  src/lib.rs (pub mod db;)  src/bin/metor-ci-migrate.rs  tests/schema.rs
  src/db/mod.rs   # connect(url) -> (DatabaseConnection, PgPool); VERSION_SEQ, EVENTS_CHANNEL, LOGS_CHANNEL,
                  # DEPENDS_ON_INDEX_PREDICATE (the exact WHERE text of objects_job_depends_on, §5.1)
  src/db/{migration/{mod, m20261126_000001_init}, entities/{object_type, objects, events, log_chunks, event_watermark}, convert}.rs
```

## 5. Postgres schema

### 5.1 Migration `m20261126_000001_init`

The migration is raw SQL through `execute_unprepared`, one statement per call. The sea-query DSL
handles partial, expression and GIN indexes and enum types unevenly.

```sql
CREATE SEQUENCE metor_version_seq AS bigint CACHE 1;       -- CACHE 1: the hub's horizon relies on it (plan 03 §7.1)
CREATE TYPE object_type AS ENUM ('job', 'runner', 'webhook', 'queue');
CREATE TABLE objects (                                      -- version has NO default (D52): only commit() assigns it
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, type object_type NOT NULL, name text NOT NULL,
  version bigint NOT NULL, payload jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(), updated_at timestamptz NOT NULL DEFAULT now());
CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, name) WHERE type <> 'job';
CREATE INDEX objects_job_state  ON objects ((payload->'state'->>'state')) WHERE type = 'job';
CREATE INDEX objects_job_parent ON objects (((payload->>'parent')::bigint)) WHERE type = 'job';
CREATE INDEX objects_job_runner ON objects (((payload->'state'->>'runner_id')::bigint)) WHERE type = 'job';
-- D54: covers all non-terminal jobs (readiness lookup + D44.2 delete guard). Every dependents
-- query must repeat db::DEPENDS_ON_INDEX_PREDICATE verbatim (the next line after WHERE), or the
-- planner cannot prove the index applies: a bare `state = 'blocked'` filter is NOT enough.
CREATE INDEX objects_job_depends_on ON objects USING gin ((payload->'depends_on') jsonb_path_ops)
  WHERE type = 'job' AND (payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped');

CREATE TABLE events (
  seq         bigint PRIMARY KEY,                          -- == the object's new version
  xid         xid8 NOT NULL DEFAULT pg_current_xact_id(),  -- D25
  object_type object_type NOT NULL, object_id bigint NOT NULL,
  op          text NOT NULL CHECK (op IN ('create','update','delete')),
  payload     jsonb,                                       -- Object<T> without `derived`; NULL on delete
  prev_state  jsonb,                                       -- D26
  created_at  timestamptz NOT NULL DEFAULT now(),
  CHECK ((op = 'delete') = (payload IS NULL))
);
CREATE INDEX events_object     ON events (object_type, object_id, seq);
CREATE INDEX events_created_at ON events (created_at);

CREATE TABLE event_watermark (                              -- D44.10, single row
  id boolean PRIMARY KEY DEFAULT true CHECK (id), pruned_through bigint NOT NULL DEFAULT 0);
INSERT INTO event_watermark DEFAULT VALUES;

CREATE TABLE log_chunks (
  job_id   bigint NOT NULL REFERENCES objects (id) ON DELETE CASCADE,  -- D41
  task_key text NOT NULL, seq integer NOT NULL CHECK (seq >= 0),
  stream   text NOT NULL CHECK (stream IN ('stdout','stderr','system')), data text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (job_id, task_key, seq));
```

`down` drops the tables in reverse order, then the type and the sequence.

**`prev_state` (D26)** is NULL on create. On a job update or delete it holds
`{"state": <old JobState>}`; for a runner it is `{}`. Watch filters match the new payload OR
`prev_state`.

**Visibility (D25/D52)** uses **horizon pairs**, not a per-event `xid < xmin` test. The hub
samples `M = pg_sequence_last_value(seq)`, then assigns a fresh xid `X = pg_current_xact_id()` in a
separate autocommit probe (not `pg_snapshot_xmax`, which is only latest-completed + 1 and can
equal a still-open writer's xid). Once a snapshot has `xmin ≥ X`, every seq ≤ M is final (plan 03 §7.1). This is sound only because
every writer takes its xid before its first `nextval` (§5.3). `events.xid` serves diagnostics
(finding the backends that block the horizon).

### 5.2 Entities and conversion

The entities use the classic `DeriveEntityModel` with no relations:
- `objects`: `r#type: DbObjectType`, `payload` as `JsonBinary`, `DateTimeUtc`. Inserts leave `id`
  `NotSet` because the column is `GENERATED ALWAYS`.
- `events`: `seq` pk with `auto_increment = false`, `Option<Json>` payloads. `xid` is **not
  mapped**, since SeaORM has no `xid8`; the hub reads it with raw sqlx as `xid::text::bigint`.
- `log_chunks` (composite pk) and `event_watermark`.

`DbObjectType` is a `DeriveActiveEnum` (`enum_name = "object_type"`) with `From` to and from
`ObjectType`.

```rust
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("expected {expected:?}, row is {actual:?}")] WrongType { expected: ObjectType, actual: ObjectType },
    #[error(transparent)] Payload(#[from] serde_json::Error),
    #[error("bad event op {0}")] BadOp(String),
}
coded_diagnostic!(ConvertError, |e| match e { ConvertError::WrongType { .. } => Code::DbWrongObjectType,
    ConvertError::Payload(_) => Code::DbCorruptPayload, ConvertError::BadOp(_) => Code::DbBadEventOp });
pub fn to_object<T: Spec>(m: objects::Model) -> Result<Object<T>, ConvertError>;   // derived = Default; caller runs with_derived
pub fn spec_to_payload<T: Spec>(spec: &T) -> serde_json::Value;
pub fn object_to_event_payload<T: Spec>(o: &Object<T>) -> serde_json::Value;      // without the "derived" key
pub fn prev_state_of<T: Spec>(old: &T) -> serde_json::Value;
pub fn event_from_row<T: Spec>(r: events::Model) -> Result<Event<T>, ConvertError>;
```

### 5.3 Versions: an explicit `nextval` in one `commit()` path (D52, plan 03 §4)

Plan 03's `MutationTx::commit()` is the **only** caller of `nextval` and the only writer of
`objects`/`events`. Row locks and the version CAS (`check_version` against the locked row) happen
earlier in the transaction. `commit()` then runs:

```sql
SELECT pg_current_xact_id();                       -- 1. assign the xid BEFORE any nextval (horizon invariant)
-- 2. per staged op, in order; each v = SELECT nextval('metor_version_seq'):
INSERT INTO objects (type, name, payload, version) VALUES ($t, $name, $payload, v) RETURNING *;
UPDATE objects SET name = $name, payload = $payload, version = v, updated_at = now() WHERE id = $id RETURNING *;
DELETE FROM objects WHERE id = $id RETURNING *;    -- log_chunks go via the FK cascade
INSERT INTO events (seq, object_type, object_id, op, payload, prev_state) VALUES (v, …);  -- xid defaults
-- touch (D35): no nextval, no event
UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', to_jsonb($now::timestamptz)), updated_at = $now WHERE id = $id;
-- 3. if any event was inserted:
SELECT pg_notify('metor_events', max_seq::text);   -- delivered on COMMIT
```

- `version == seq of the object's last event` (D4/D35).
- `objects.version` has no default, so an INSERT that bypasses `commit()` fails with a NOT NULL
  error instead of silently breaking the horizon.
- A trigger is rejected because the seq is needed in application code, and because the
  xid-before-nextval ordering has to be explicit.
- There is no advisory lock (plan 03 §4.2).

## 6. Tests

**Unit tests (`metor-ci-types`)**, by module:

| Module | Key cases |
|---|---|
| wire | `job_object_golden`, `every_state_variant_golden`, `selector_wire_shape_d45`, `event_golden`, `omitted_timestamps_default`, `derived_ignored_on_input`, `envelope_field_names_do_not_collide` |
| selector | `exact_numeric_eq`, `exact_missing_key`, `contains_array_and_substring`, `empty_any_false_all_true` |
| dag | `valid_diamond`, `duplicate_key`, `unknown_dep`, `three_cycle_members`; proptests `random_dag_valid`, `back_edge_is_cycle` |
| create | `spec_validates_without_actor`, `create_calls_spec`, `name_watch_reserved`, `rejects_zero_tasks`, `rejects_reserved_env_prefix`, `job_actor_parent_must_be_self`, `runner_cannot_create_job`, `runner_name_all_digits`, `collects_all_violations` |
| update | one positive and one wrong-actor test per table row; D51: `cancel_unclaimed_with_cancelled`, `cancel_running_with_cancelling`, `wrong_cancel_form_both_directions`, `cancelling_owner_mismatch`; `claim_and_start_tasks_same_put`, `abandon_with_task_changes_rejected`, `job_token_cancel_scope`, `immutable_task_order`, `forbidden_sorted_first`, `touch_detected`, `noop_after_stamping`, `noop_still_authorizes`, `runner_rename_rejected` |
| stamp | `unchanged_states_keep_timestamps`, `client_timestamps_overwritten` |
| derive | `readiness_skip_beats_blocked`, `readiness_allow_failure_dep`, `cascade_transitive`, `result_runner_error_only_when_all`, `result_failed_beats_cancelled`, `reconcile_abandon_finalizes`, `reconcile_setup_failure_cascades`, `runner_online_threshold` |
| codes | `ledger`, `docs_up_to_date`, `names_snake_case_match_variants`, `parse_roundtrip`, `unknown_code_deserializes_to_unknown`, `validation_error_diagnostic` |

**Schema smoke tests (`metor-ci-server/tests/schema.rs`).** Each is
`#[sqlx::test(migrations = false)] async fn db_*(pool: PgPool)` and starts with
`let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone()); Migrator::up(&db, None).await?;`
(the `db_` prefix allows `--skip db_`). Cases:
- `db_migrate_up_down_up`; `db_insert_without_version_fails` (no default, D52)
- `db_commit_sql_bumps_version`, which runs the §5.3 statements by hand
- `db_touch_preserves_version`, which decodes the row back, so `to_jsonb` timestamps must parse
  as chrono
- `db_unique_name_non_job`, `db_job_object_roundtrip`
- `db_event_roundtrip` (delete CHECK, `xid` fill)
- `db_horizon_pair`: while a transaction holding seq M is open, the other session's
  `xmin < X`; after commit it is `≥ X`
- `db_event_watermark_single_row`, `db_depends_on_gin_lookup`, `db_log_chunks_pk_and_cascade`,
  `db_notify_delivered_on_commit`

## 7. Implementation steps (each ends green on `just check && just test`)

1. Workspace skeleton (empty `metor-ci-types`, `metor-ci-auth`); check sea-orm features and sqlx
   dedup.
2. Nix + just. *Verify:* `nix develop -c just db-up`, then `psql $DATABASE_URL -c 'select 1'`.
3. `codes.rs`: macro, `Coded`, `coded_diagnostic!`, 1xxx entries, `codes.lock`, `docs/errors.md`.
4. IDs, `ObjectType`, `Spec`, `Object<T>`, `Event<T>`, `Actor`, with golden tests and the wasm
   check.
5. Job/Task/Runner/Selector, the derived types, `matches`.
6. Errors, names, DAG. Then 7. create validation. Then 8. stamping, update and delete validation.
   Then 9. `derive.rs`.
10. `db/`: migration and `metor-ci-migrate`. *Verify:* `just migrate`, then `status`, then `down`.
11. Entities, `convert.rs`, `connect()`, with the round-trip tests.
12. Remaining smoke tests and the nix `checks`. *Verify:* `nix flake check`.

## 8. Acceptance criteria

- `just check` is clean (clippy `-D warnings`, plus the wasm build).
- `metor-ci-types` depends directly only on serde, serde_json, chrono (no `clock`), thiserror and
  miette (no default features).
- Every error type here implements `Coded` + `Diagnostic` through the registry, and the `ledger`
  and `docs_up_to_date` tests pass.
- Every test in §6 passes against the devshell Postgres. The golden tests pin the wire format.
  Every transition row has a positive test and a wrong-actor test.

## Resolved decisions

Q1 → D28 (server stamps) · Q2 → D25 (xid horizon) · Q3 → D27 (runner_error, abandon) · Q4 → D31
(self + direct children) · Q5 → D44.3 · Q6 → D44.2. Also applied: D34, D35, D45, D46, D47, D51, D52, D54, D58–D60.
**Open questions for the user:** none.

## Gap-fills (not stated in the overview; flag any you disagree with)

- `allow_failure` covers `Failed` with any reason. Cancelled and Skipped always poison.
- Result precedence: Failed > Cancelled > Succeeded. `Failed{runner_error}` only when every
  non-allowed failure is a `runner_error`.
- Lost job: running tasks fail with `runner_lost`, pending tasks are skipped. A cancelled
  unclaimed job's tasks become `cancelled`; a skipped job's tasks become `skipped`.
- A runner cancels tasks only while the job is `cancelling`. Runner names are immutable; admins
  and users cannot PUT runners. `Task.id` keeps its name (the URLs say `{key}`).

## Issues still open in 00-overview.md

- A runner going offline is never pushed, because touches write no events. The GUI polls or
  computes it from `/info`.
- The overview's transition table is stale (it still has the job role and If-Match, and lacks the
  D27/D51 rows). §2.8 is authoritative.

## Cross-plan notes

- **All:** register codes only in the single `codes!` invocation, per §3.5.
- **02:** `ApiError::registry()` should use `Code::parse` + `Code::info()`. `from_validation` =
  `ValidationError::code()`. Violation codes deserialize into `Code`, with unknown values becoming
  `Unknown`. `WrongCancelForm`/`OwnerMismatch` drive the `cancel()` retry.
- **03:**
  - Use the write flow in §2.11 and the SQL in §5.3. Call `with_derived` on every read and
    delivery. `Actor::Job(n)` is only for job_scope tokens.
  - Names: `finalize_lost_job` (not `reap_job`). `validate_job_update` returns `JobUpdate`.
    There is no `ValidationKind`: the status is `ValidationError::http_status()`.
  - §5.1's dependents queries must use `DEPENDS_ON_INDEX_PREDICATE`, not `state='blocked'`
    alone; add the blocked filter on top of it.
- **04:** span-carrying config errors hand-write `Diagnostic`, returning `Coded::code(self).as_str()`.
- **05:** `RunnerError { code, message }` adopted; abandon = PUT `failed{runner_lost}`, tasks unchanged.
