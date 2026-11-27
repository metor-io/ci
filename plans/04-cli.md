# Plan 04 — CLI (`metor-ci-cli`) and the `metor-ci` binary

Builds on [`00-overview.md`](00-overview.md); that file (D1–D51) wins on any conflict. The CLI
codes only against the plan 02 contract and client (`metor-ci-types::api`, `metor-ci-client`)
and the plan 03-owned `metor-ci-auth` crate (D29). There is no fake server (D42). Most of the
CLI, plus its unit, parsing and snapshot tests, is written immediately. `assert_cmd`
integration tests wait until plan 03 lands.

---

## 1. Crates, binary, config

```
crates/
  metor-ci/            # binary: main(), #[tokio::main], miette "fancy" hook
    src/main.rs        # parse → config → tracing → dispatch → ExitCode
    src/cli.rs         # top-level clap tree (composes role crates' Args)
    src/config.rs      # Config { server, runner, cli }, lookup, env overrides, ~ expansion
  metor-ci-cli/        # every command except `serve` and `runner start`
    src/lib.rs         # Command, RunnerManageCmd, GlobalOpts, run(..) -> Result<ExitCode, CliError>
    src/{config,ctx,input,follow,style,error}.rs
    src/args/{job,runner,auth,config}.rs   src/cmd/{job,runner,auth,config,version}.rs
    src/output/{mod,job,runner,logs,event,auth,version}.rs
```

**Fat binary (D42).** `metor-ci` depends on `metor-ci-server`, `metor-ci-runner` and
`metor-ci-cli`, with no cargo features. Each role crate exports clap `Args`, a config block and
an entry function:
- server: `metor_ci_server::{ServeArgs, ServerConfig, serve}`
- runner: `metor_ci_runner::{StartArgs, RunnerConfig, start}`
- cli: `Command`, `RunnerManageCmd`, `CliConfig`, `run()`

The `runner` noun is merged with clap's variant flatten, so `metor-ci-cli` never depends on
`metor-ci-runner`:

```rust
#[derive(Parser)] #[command(name = "metor-ci", version, about = "Minimal, composable CI")]
struct Cli {
    #[command(flatten)] global: metor_ci_cli::GlobalOpts,
    #[arg(long, global = true, env = "METOR_CI_CONFIG")] config: Option<PathBuf>,
    #[arg(short, long, action = ArgAction::Count, global = true)] verbose: u8,  // RUST_LOG overrides
    #[command(subcommand)] cmd: Top,
}
#[derive(Subcommand)] enum Top {
    Serve(metor_ci_server::ServeArgs),                     // [server] block
    #[command(subcommand)] Runner(RunnerCmd),
    #[command(flatten)] Cli(metor_ci_cli::Command),        // job, auth, config, version
}
#[derive(Subcommand)] enum RunnerCmd {
    Start(metor_ci_runner::StartArgs),                     // [runner] block
    #[command(flatten)] Manage(metor_ci_cli::RunnerManageCmd), // list|get|delete|watch
}
```

**Config.** Unknown top-level keys are tolerated. `[cli]` uses `deny_unknown_fields`.
```rust
pub struct CliConfig {
    pub api_url: Option<Url>,         // default http://127.0.0.1:8420
    pub token_path: Option<PathBuf>,  // default $XDG_CONFIG_HOME/metor-ci/token
    pub output: Option<OutputFormat>, pub color: Option<ColorChoice>,
}
```
- **Lookup:** `--config`, then `$METOR_CI_CONFIG`, then
  `$XDG_CONFIG_HOME/metor-ci/config.toml`. An explicit path that is missing is an error. A
  missing default file means empty defaults.
- **Precedence (flag → env → file → default):**

  | Setting | Flag | Env | File |
  |---|---|---|---|
  | API URL | `--api-url` | `METOR_CI_API_URL` | `api_url` |
  | Token | `--token-file` | `METOR_CI_TOKEN` (the value) | `token_path` |
  | Output | `-o` | `METOR_CI_OUTPUT` | `output` |

- There is no `--token <value>` flag, because the value would show up in `ps`. With no token,
  requests are sent unauthenticated and the server's 401 explains what's missing.
- **main():** `Cli::parse()` (parse errors exit 2) → load config → `tracing-subscriber` on
  **stderr** (`RUST_LOG`, else `-v`; default `warn` for CLI commands, `info` for `serve` and
  `runner start`) → miette graphical hook (honors `NO_COLOR`, `--color`) → dispatch → render
  errors (§8).

## 2. Global options and format resolution

```rust
#[derive(Args)] pub struct GlobalOpts {
    #[arg(short = 'o', long, global = true, env = "METOR_CI_OUTPUT", value_enum)] pub output: Option<OutputFormat>, // pretty|raw|json
    #[arg(long, global = true, value_enum, default_value = "auto")] pub color: ColorChoice,
    #[arg(long, global = true, env = "METOR_CI_API_URL")] pub api_url: Option<Url>,
    #[arg(long, global = true)] pub token_file: Option<PathBuf>,
    #[arg(long, global = true)] pub no_input: bool,   // also implied when stdin or stderr isn't a TTY
}
```
- **Streams:** data goes to **stdout**. Spinners, prompts, hints, status lines and errors go to
  **stderr**. Raw and json mode never put decoration on stdout.
- **Format (D43):** an explicit `-o`, env var or config value wins. Otherwise the format is
  `pretty` when stdout is a TTY and `raw` when it isn't.
- **Color** is on only when all of these hold: the format is pretty, the stream is a TTY,
  `NO_COLOR` is unset, and `--color` isn't `never`. `--color always` forces it on. It is
  computed per stream through owo-colors' `supports-colors` feature and stored as booleans in
  `Printer`. Render code calls `style::paint(enabled, ..)`, so snapshots stay deterministic.

## 3. Command tree and client calls

```
metor-ci
├── serve                                   → metor_ci_server::serve
├── version                                 client version + GET /api/v1/info
├── runner
│   ├── start                               → metor_ci_runner::start
│   ├── list    [--online|--offline] [--name N] [--limit N|--all] [--asc]
│   ├── get     <ID|NAME>
│   ├── delete  <ID|NAME>... [-y]
│   └── watch   [<ID|NAME>] [--since SEQ]
├── job
│   ├── list    [--state S,..] [--parent ID] [--runner ID|NAME] [--name N] [--limit N|--all] [--asc]
│   ├── get     <ID>
│   ├── create  -f <FILE|-> [--format json|toml] [--no-parent] [-F|--follow | -w|--wait] [--cancel-on-interrupt]
│   ├── run     [opts] [-- CMD...]
│   ├── update  <ID> (-f <FILE|-> | --edit)
│   ├── cancel  <ID>... [--wait]
│   ├── delete  <ID>... [-y]
│   ├── wait    <ID>... [--timeout DUR] [--cancel-on-interrupt]
│   ├── watch   [<ID>] [--state S,..] [--parent ID] [--since SEQ]
│   └── logs    <ID> [TASK]... [-f] [--stream stdout|stderr|system].. [--prefix|--no-prefix]
├── auth   keygen [--out-dir D] [--force] | mint --role admin|runner|user [--runner-name N] [--ttl DUR] [--private-key P]
│          inspect [TOKEN|-] [--public-key P] | save-token [TOKEN|-]
└── config path | show | init [--api-url U] [--force]
```
There is no `runner create` or `runner update`, because `runner start` registers the runner and
owns its metadata (D34). A runner reference made only of digits is an id; anything else is a
name, which is unambiguous because names can't be all digits (D34).

`C` is `Client::builder(api_url).token(..).build()`.

| Command | Client calls |
|---|---|
| `version` | `C.info()`. When the server is unreachable, it prints the client version and a warning, and exits 0. |
| `job list` | `jobs().list(&JobFilter{state,parent,runner_id,name}, &PageParams{limit,order})`. `--all` uses `list_all`. |
| `job get` | `jobs().get(id)` |
| `job create` / `run` | build `CreateJob` → `jobs().create(&spec)` |
| `job update` | `get` → edit → `jobs().update(&obj)` (the body carries `version`, D33) |
| `job cancel` | `jobs().cancel(id)` (D51) |
| `job delete` | `get` (to confirm and check it is terminal) → `delete_if(&obj)` |
| `job wait` | `watch_one(id, since = obj.version)`. D35 keeps the object version equal to the seq of its last event. |
| `job watch` | `list_watch(filter)` (snapshots plus resync), or `watch_one(id)` |
| `job logs` | `get` (to learn task keys) → `logs(id,k).read(after)` paged until `complete`. With `-f`: `.tail(None)` until `Eof`. |
| `runner …` | `runners().list(&RunnerFilter{name,online})`, `get(Ref)`, `delete_if`, `watch`/`watch_one` |
| `auth`, `config` | local only (`metor-ci-auth`, `toml_edit`) |

## 4. Job commands

### 4.1 `list` / `get`

`--state` accepts any `JobStateKind`, plus `active` (blocked, pending, claimed, running,
cancelling) and `done` (the terminal states). Lists are newest first unless `--asc` is given
(D44.5). `--runner NAME` is resolved to an id with `runners().get`. `--name` is an exact match.

**Full example (`job list`) in all three formats:**
```
pretty:
  ID   NAME     STATE          TASKS  RUNNER     AGE
  #45  deploy   ◌ blocked      0/1    —          12s
  #44  test     ● running      2/5    gpu-box-1  3m
  #42  bench    ✗ failed       3/4    cpu-2      1h
  3 jobs · 1 running · 1 failed                        (dim, stderr)
raw:
45	blocked	deploy	-	2026-11-26T10:00:48Z
44	running	test	7	2026-11-26T09:57:01Z
json:
[{"id":45,"name":"deploy","version":1102,"created_at":"…","updated_at":"…","tasks":[…],
  "state":{"state":"blocked"},"depends_on":[44],"parent":null,"runner_selector":{…},
  "allow_failure":false,"derived":{…}}, …]
```

**Column specs** for every listing (raw output has no header, uses tabs, prints `-` for an
empty value, and uses RFC 3339 UTC times):
- **Job row:** pretty `ID NAME STATE TASKS RUNNER AGE`; raw `id state name runner_id created_at`.
  - `TASKS` is terminal/total, taken from `derived` if plan 01 provides it (otherwise computed).
  - `RUNNER` names come from one cached `runners().list` call.
  - `AGE` is computed from the Printer's injected `now`.
- **`job get`, pretty:** a header card (id, name and state, then runner, parent, depends with
  state icons, selector rendered as `os = "linux" ∧ tags ∋ "gpu"`, version, allow_failure,
  created and started times as relative ages), followed by a task table with columns
  `TASK STATE DURATION DEPENDS`.
- **`job get`, raw:** the job row, then one row per task with five columns:
  `<id>/<task_key> state reason|- started_at|- finished_at|-`. The `/` in the first column
  marks a task row.
- **json:** always the exact API object (`Object<Job>`, including `derived`), or a JSON array
  of them for lists. There is no envelope, even with `--all`.

### 4.2 `create -f FILE|-`

- **Input:** a plan 02 `CreateJob`.
  - The format comes from the file extension (`.json` or `.toml`). For stdin, JSON is tried
    first, then TOML. `--format` overrides detection (D44.12).
  - Parse errors are miette diagnostics with a source span, which comes from
    `serde_json`'s line/column or from `toml`'s `span()`.
- **Local validation:** before sending, the CLI calls plan 02's `CreateJob::into_parts()` and
  then plan 01's actor-free `validate_job_spec(&Job)`. No `Actor` is needed. It checks for
  at least one task (D44.3), valid and unique keys, and no cycles in the DAG. A failure exits
  2 and shows the same registry code the server would use, e.g. `MCI-1004`.
- **Parent auto-set (D8):** if `METOR_CI_JOB_ID` is set, the spec has no `parent`, and
  `--no-parent` isn't given, the CLI sets `parent` to that job. It also prints
  `↳ child of #40` to stderr.
- **Timestamps:** the CLI never sends timestamps, and it omits `state` (D28).
- **Output:**
  - raw prints **only the id**, so `ID=$(metor-ci job create -f j.toml)` works.
  - json prints the created object.
  - pretty prints ` ✓ created job #46 "ci" (3 tasks) · blocked on #44`.

```toml
name = "ci"
depends_on = [44]
runner_selector = { kind = "all", selectors = [
  { kind = "exact", key = "os", value = "linux" },
  { kind = "contains", key = "tags", value = "gpu" } ] }
[[tasks]]
id = "build"
cmds = ["cargo build --locked"]
env_vars = { RUSTFLAGS = "-D warnings" }
[[tasks]]
id = "test"
depends_on = ["build"]
cmds = ["cargo test"]
timeout_secs = 1800
```

### 4.3 `run` (convenience)

```rust
#[derive(Args)] pub struct JobRun {
    #[arg(long, short)] name: Option<String>,             // default "job" (D59)
    #[arg(long = "task", value_parser = parse_task)] tasks: Vec<(TaskKey, String)>, // KEY=SHELL, parallel
    #[arg(short = 'c', long = "cmd")] cmds: Vec<String>,  // extra lines for the main task, run first
    #[arg(short, long = "env", value_parser = parse_kv)] env: Vec<(String, String)>,   // all tasks
    #[arg(short = 's', long = "selector", value_parser = parse_selector)] selectors: Vec<RunnerSelector>,
    #[arg(long = "depends-on")] depends_on: Vec<JobId>,
    #[arg(long)] allow_failure: bool,
    #[arg(long, value_parser = humantime::parse_duration)] timeout: Option<Duration>, // all tasks
    #[arg(long, default_value = "main")] task_key: TaskKey,
    #[arg(long)] no_parent: bool,
    #[arg(short = 'F', long, conflicts_with = "wait")] follow: bool,
    #[arg(short = 'w', long)] wait: bool,
    #[arg(long)] cancel_on_interrupt: bool,               // D49
    #[arg(last = true)] command: Vec<String>,             // shlex::try_join → one bash line (D11)
}
```
- At least one of `CMD`, `-c` or `--task` is required.
- **Selectors:** `key=value` becomes an `exact` selector and `key~value` becomes `contains`.
  - Repeated `-s` flags are wrapped in `{"kind":"all","selectors":[…]}` (D45).
  - A value is parsed as JSON when it is valid JSON, otherwise it is a string: `core_count=8`
    is the number 8, `gpu=true` is a bool, `os=linux` is the string "linux", and `v='"8"'` is
    the string "8".
  - `any` is only available in a job file.
- Examples: `job run -- cargo test`; `job run -n gpu -s os=linux -s tags~gpu -F -- cargo test`;
  `job run --task fmt='cargo fmt --check' --task clippy='cargo clippy' --wait`.
- Output is the same as for `create`.

### 4.4 Follow / wait

`follow.rs` has two parts:
- **A pure `Follower`** that consumes `Event<Job>` items and `(TaskKey, LogChunk | Eof)` items,
  emits render actions, and produces a `JobOutcome`.
- **An async driver** that feeds it:
  1. `watch_one(id, since = created.version)`.
  2. With logs on, `logs(id,k).tail(None)` for every task, merged with `select_all`.
  3. It prints transitions to stderr, such as `● #44 running on gpu-box-1` and
     `✓ build succeeded (1m 52s)`. Log lines go to stdout (§4.7).
  4. It finishes when the job is terminal **and** every tail has reached `Eof`. This is exact
     because runners flush logs before the final PUT (D41).

**Exit codes (D44.11):** succeeded → 0, failed → 20, cancelled → 21, skipped → 22. A job with
`allow_failure` already comes back as succeeded (D5).

**Ctrl-C (D49):** detaches. The CLI stops following, prints `detached; job #44 still running`,
and exits 130. With `--cancel-on-interrupt`, it calls `jobs().cancel(id)` first and then exits
130.

**`job wait <ID>...`:** waits for all the given jobs and returns the worst result, ranked
failed > cancelled > skipped > succeeded. A timeout exits 24. This enables fan-out followed by
a join:
`ids=$(for t in a b c; do metor-ci job run -n "shard-$t" -- ./t.sh $t; done); metor-ci job wait $ids`.

### 4.5 `update`, `cancel`, `delete`

- **`update`** is admin plumbing, because only states are mutable (D2).
  - `--edit` dumps the object (without `derived`) as TOML into `$VISUAL`/`$EDITOR`, falling back
    to `vi`. It then PUTs the result with the original `version` (D33). Any timestamps are
    ignored by the server (D28).
  - A 409 is reported and never retried: "job changed since you opened it (v1093 → v1101)".
- **`cancel`** calls `jobs().cancel(id)` (D51) for each id.
  - The client chooses `cancelled` or `cancelling{runner_id}` and retries on conflict.
  - When the job is already cancelling or terminal, the client returns it unchanged and the CLI
    says so (e.g. "#44 already succeeded"), exiting 0.
  - `--wait` follows the job without logs and exits 0 once it is terminal.
  - Output: pretty `⊘ #44 cancelling (runner gpu-box-1)`, raw `44\tcancelling`, json the
    resulting object.
- **`delete`**
  - It GETs the job first. A non-terminal job fails locally with `MCI-3007` (exit 4) and the help text
    "cancel it first".
  - In an interactive session, a cliclack confirm runs unless `-y` is given.
  - It then calls `delete_if`. The server returns a 409 when non-terminal jobs depend on this
    one (D44.2), and the CLI renders that with the dependent ids taken from `details`.
  - Output: raw prints the id, json the last-known object, pretty `✓ deleted #42`.

### 4.6 `watch`

- **List mode, pretty:** a live `job list` table on `console::Term::stdout()`.
  - It redraws with `clear_last_lines`, at most 10 Hz.
  - Running rows show a spinner glyph on a 100 ms tick.
  - The state filter defaults to `active`. Jobs that turn terminal stay for 30 s and are then
    removed.
  - `resync_required` is handled transparently by `list_watch`.
  - No ratatui.
- **Single-job mode, pretty:** the `job get` view, redrawn live. It exits when the job is
  terminal, using the §4.4 exit codes.
- **raw:** one line per event, `seq op id state name`. The initial snapshot rows use `-` for
  seq and `create` for op.
- **json:** NDJSON of the API `Event<Job>` values. The snapshot is emitted as
  `{"op":"snapshot","objects":[…]}`.
- `--since` is passed through. The last seq is printed to stderr on exit.

### 4.7 `logs`

- **Without `-f`:** prints each task to `complete`, in task-definition order.
- **With `-f`:** interleaves tasks by arrival and exits 0 at `Eof` on all of them. The exit
  code doesn't reflect the job's result; use `job wait` for that.
- Each task keeps a line buffer, and only whole lines are prefixed. Whatever is left in the
  buffer is flushed at `Eof`.
- **pretty:** `build │ Compiling foo` with the key padded and a stable per-task color.
  - stderr lines get a dim red `│`; `system` lines are dim italic.
  - There is no prefix when only one task is shown.
- **raw:** `data` printed verbatim, prefixed with `KEY\t` when more than one task is shown.
  `--prefix` and `--no-prefix` override this.
- **json:** NDJSON, `{"task_key":"build","seq":3,"stream":"stdout","data":"…","created_at":"…"}`.

## 5. Runner commands and `version`

- **`runner list`:** `--online/--offline` are applied on the server (`RunnerFilter.online`).
  The status shown comes from `derived.online` (D36).
  - pretty columns: `ID NAME STATUS LAST-SEEN OS ARCH CORES TAGS`
  - raw columns: `id name online|offline last_seen metadata_json`
  - json: an array of `Object<Runner>`
- **`runner get`:** pretty shows a card listing all metadata as key/value pairs.
- **`runner delete`:** admin-only (D57); any other token gets exit 5. It confirms first. The server returns a 409 while the runner owns active
  jobs (D44.1), and the CLI renders it with the job ids.
- **`runner watch`:** shows registrations, metadata changes and deletes. Heartbeats produce no
  events (D35), so pretty list mode also re-lists every 10 s to refresh LAST-SEEN.
- **`version`:** pretty `metor-ci 0.1.0 (client) · server 0.1.0 · api v1 · stale 60s · skew +0.4s`;
  raw `client_version server_version api_version skew_secs`; json
  `{"client_version":…,"server":<ServerInfo>|null}`. An `api_version` mismatch warns on stderr.
  Plain `--version` works offline.

## 6. Auth and config commands

All key and token logic lives in `metor-ci-auth` (D29). The CLI only handles files, formatting
and prompts.

- **`auth keygen`**
  - Calls `generate_root()`, then `write_root(&kp, dir, force)`. This writes both `root.key`
    (mode 0600) and `root.pub` (D56).
  - `dir` defaults to `$XDG_CONFIG_HOME/metor-ci/`. The file format belongs to the auth crate.
  - Without `--force`, existing files raise `MCI-2008 key_exists` from the auth crate.
  - pretty prints a hint to set `[server].root_public_key_path`. The server holds only the
    public key.
  - Output: raw prints the public key; json `{private_key_path, public_key_path, public_key}`.
- **`auth mint --role admin|runner|user`** (D30)
  - Calls `mint(&KeyPair::from(&load_private_key(p)?), &MintSpec{role, runner_name, ttl}, now)`.
  - The key comes from `--private-key`, else `$XDG_CONFIG_HOME/metor-ci/root.key`. A bad key
    file raises `MCI-2006`.
  - **Runner name:** `--runner-name` is required with `runner`, rejected with other roles, and
    can't be all digits.
  - **TTL:** `--ttl` is optional; without it the token never expires (D32).
  - The token goes to stdout in every format. json is
    `{token, role, runner_name, expires_at}`.
  - pretty adds a hint: `pipe to: metor-ci auth save-token -`.
- **`auth inspect`** runs locally.
  - It reads the configured token unless one is given.
  - With `--public-key` it calls `inspect_verified(b64, &load_public_key(p)?)`. Otherwise it
    calls `inspect(b64)` (unverified). A bad token raises `MCI-2005 token_malformed`.
  - It shows the role, runner name, expiry and attenuation blocks, e.g. `job_scope(42)` with
    context `metor-ci:job:42`.
- **`auth save-token`** writes the token to `token_path` (mode 0600) and creates parent
  directories.
- **`config path`** prints the resolved path and whether the file exists.
- **`config show`** prints the effective `[cli]` values and the source of each. The token is
  masked as `…last6`.
- **`config init`** is a cliclack flow (intro → API URL, checked live with `C.info()` behind a
  spinner → default output → optional token paste → outro). It merges into `[cli]` with
  `toml_edit`, preserving comments and other blocks.

## 7. Output layer and style

```rust
pub struct Printer { fmt: OutputFormat, color_out: bool, color_err: bool, width: u16, now: DateTime<Utc> }
pub trait Render: Serialize {          // json is always Serialize, i.e. the exact API object
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()>;
    fn raw(&self, w: &mut dyn Write) -> io::Result<()>;
}
impl Printer {
    pub fn print<T: Render>(&self, v: &T) -> Result<()>;        // value, or list as a JSON array
    pub fn stream_item<T: Render>(&self, v: &T) -> Result<()>;  // NDJSON in json mode; flushes
    pub fn status(&self, msg: impl Display);                     // stderr, pretty only
    pub fn spinner(&self, msg: &str) -> Option<ProgressBar>;     // pretty+tty, shown after 150 ms
}
```
- **Libraries:** comfy-table 8 (`UTF8_HORIZONTAL_ONLY`, dynamic width), owo-colors, indicatif
  (spinners), cliclack (`config init`, confirms), console (TTY, width, line clearing).
- Raw output is plain `writeln!` with `\t`. Durations and ages ("1m 52s", "3m ago") use local
  helpers. `now` is injected, so `metor-ci-types` stays clock-free (D28).

**Palette:**
- `ACCENT` is `Rgb(255,95,175)` (charm pink) and is used for headers, ids and prompts.
- `MUTED` is `Rgb(108,108,108)`.
- State colors use the 16 named ANSI colors so they follow the terminal theme.
- `task_color(key)` picks one of 6 colors, stable per key.
- Icons are shown even when color is off. Raw output has no icons.

| State | Icon | Color | Notes |
|---|---|---|---|
| blocked | `◌` | dim | |
| pending | `○` | yellow | |
| claimed | `◔` | cyan | |
| running | `●` or a spinner | blue bold | spinner in watch and follow views |
| cancelling | `⊘` | magenta | |
| succeeded | `✓` | green | |
| failed | `✗` | red bold | reason labels below; with `allow_failure`, yellow "failed (allowed)" |
| cancelled | `⊘` | dim | |
| skipped | `↷` | dim | |
| runner online / offline | `●` / `○` | green / dim | |

Failure reason labels:
- Task: `exit 101`, `signal 9`, `timeout`, `runner lost`, `runner error: <msg>` (D27).
- Job: `task failed`, `runner lost` (from the reaper or an abandoned job, D27), `runner error`.

## 8. Errors (D47) and exit codes

**Errors are diagnostics.** Every error the CLI raises is a `thiserror::Error` variant of
`CliError` or `ConfigError`. Each is made a `miette::Diagnostic` by plan 01's
`coded_diagnostic!` macro (D53). Each variant
has a registry code from `metor_ci_types::codes` and a `help`. There is no other error path:
`main` always renders a `miette::Report`. Remote API errors pass through unchanged as the
client's error, which plan 02 rebuilds as the same registry diagnostic with the server's code,
message and help. So local and remote errors look identical:
```
Error: MCI-1004 task dependency cycle
  × tasks build → test → build form a cycle
  help: remove one of the depends_on edges
```

**`-o json` errors:**
- Remote errors print the wire `ApiError` JSON verbatim, as one line on stderr:
  `{"code":"MCI-1004","name":"task_cycle","message":"…","details":{…}}`.
- Local errors use the same shape, with their own code and name.
- stdout stays empty.

**Codes introduced here** follow the overview's allocation table. Auth file and token errors
(2005, 2006, 2008) are raised by `metor-ci-auth`. A non-terminal job detected locally raises
3007. Client transport errors are 50xx.

| Code | Name | When | Exit |
|---|---|---|---|
| MCI-5101 | `usage` | invalid argument combination not caught by clap | 2 |
| MCI-5102 | `job_file_parse` | JSON/TOML parse error (with span) | 2 |
| MCI-5103 | `job_file_format` | unknown extension or undetectable stdin format | 2 |
| MCI-5104 | `bad_selector` | malformed `-s` expression | 2 |
| MCI-5105 | `bad_kv` | malformed `--env` or `--task` (`KEY=VALUE` expected) | 2 |
| MCI-5106 | `edit_aborted` | editor exited non-zero or the file was unchanged | 1 |
| MCI-5107 | `wait_timeout` | `job wait --timeout` elapsed | 24 |
| MCI-5108 | `interrupted` | Ctrl-C while following or watching | 130 |
| MCI-5109 | `io` | stdout/stderr/stdin I/O failure | 1 |
| MCI-5201 | `config_not_found` | an explicit `--config` or `$METOR_CI_CONFIG` path is missing | 2 |
| MCI-5202 | `config_parse` | TOML error (with span) or an unknown `[cli]` key | 2 |
| MCI-5203 | `config_block_missing` | `serve` or `runner start` without its block | 2 |
| MCI-5204 | `token_file_unreadable` | `token_path` exists but can't be read | 5 |
| MCI-5205 | `config_invalid` | the config parses but a value is invalid (bad URL or path) | 2 |

**Exit codes** are a property of the error, via `CliError::exit_code()`. Remote errors map by
their registry entry's HTTP status.

| Exit | Meaning |
|---|---|
| 0 | success, or the job succeeded |
| 1 | internal, I/O or unexpected error |
| 2 | usage, local validation or config error (51xx, 52xx, 1xxx caught locally, 2006) |
| 3 | 404 |
| 4 | 409 (version conflict, 3007 non-terminal job (also raised locally), dependents, busy runner, duplicate name) |
| 5 | 401/403, or the token is unreadable |
| 6 | 50xx client errors (connect, timeout, TLS, decode), after the client's retries |
| 7 | 400/422 rejected by the server |
| 20 / 21 / 22 | followed or waited job failed / cancelled / skipped (D44.11) |
| 24 | wait timeout |
| 130 | SIGINT (D49) |

## 9. Testing

**Available now** (needs only the plan 01/02 types and client to compile):
1. **Parsing:**
   - `Cli::command().debug_assert()`
   - `try_parse_from` cases: the trailing `--`, `--task`, selectors serialized to the D45 shape
     (`os=linux`, `core_count=8`, `tags~gpu`, `v='"8"'`), durations, follow/wait conflicts,
     `--runner-name` rules, and `runner start` and `runner list` coexisting.
2. **Input and config:**
   - JSON and TOML produce the same `CreateJob`.
   - Diagnostics with spans (snapshotted with miette's narratable handler).
   - Parent auto-set.
   - Precedence.
   - The D43 format matrix.
3. **Rendering (insta):**
   - Fixtures cover every job and task state and every failure reason (including runner_error
     and abandon), allow_failure, `derived.online`, and long or empty names.
   - Fixed `now`, at 80 and 120 columns.
   - Each Render impl is snapshotted as pretty without color, pretty with ANSI, raw, and json.
     The json snapshots round-trip to equal values and reuse plan 02's golden fixtures where
     they overlap.
4. **Follower:**
   - Synthetic sequences check exit codes 0, 20, 21 and 22.
   - Wait for `Eof` after the terminal event.
   - Partial-line buffering and interleaving.
5. **Errors:**
   - Every `CliError` variant's code is present in the registry (shared test from plan 01).
   - The exit-code mapping.
   - Snapshots of a remote `ApiError` rendered as pretty and as json.
6. **Auth:** keygen → mint → inspect `--public-key` round-trips, 0600 file permissions, and
   role/flag validation.

**After plan 03 lands** (`assert_cmd`, `crates/metor-ci/tests/e2e/`):
- **Harness:** `auth keygen` into a tempdir; spawn `metor-ci serve` on port 0 against a
  per-test database (plan 03's helper or the devshell's `DATABASE_URL`); mint admin, user and
  runner tokens; drive runner transitions through the client with the runner token, so the
  tests don't need plan 05.
- **Cases:**
  - The CRUD cycle, cancel in both forms, and delete blocked by dependents.
  - Log follow until `Eof`.
  - Every exit code.
  - stdout/stderr separation, ANSI-free piped output, and `NO_COLOR`.
  - The `MCI-1004` output rendered identically locally and remotely.
  - A user token gets exit 5 on `runner delete`.
- **After plan 05:** `job run -F -- echo hi` through a real `runner start` exits 0 and prints
  `hi`.

## 10. Implementation steps

| # | Step | Acceptance |
|---|---|---|
| 1 | Skeleton: binary, `Cli`/`Top`/`RunnerCmd` (with stub role Args until plans 03 and 05 export theirs), config, tracing, miette hook, `CliError`/`ConfigError` with codes, `config path\|show` | `--help` shows the full tree; parse, precedence and code-registry tests pass |
| 2 | Output core: format resolution, `Printer`, `style`, Render impls for jobs and runners | insta snapshots committed |
| 3 | `input.rs`: job files, KV, selectors, task flags, shlex, parent auto-set | input tests pass |
| 4 | Commands against the client: job list/get/create/run/update/cancel/delete, runner list/get/delete, `version`, exit mapping | compiles against plan 02; mapping tests pass |
| 5 | Streams: `Follower` and driver, follow/wait, `job wait`, both watch commands, `logs`, Ctrl-C (D49) | follower tests and NDJSON snapshots pass |
| 6 | Auth commands on `metor-ci-auth`; `config init`, confirms, spinners | auth round-trip passes; non-interactive runs never prompt |
| 7 | e2e harness and cases (once plan 03 lands); `just e2e` in CI | all §9 e2e cases pass |
| 8 | Runner e2e (once plan 05 lands) | `job run -F` works end to end |

**Done when** every human-facing API operation is reachable in all three formats, errors carry
registry codes, exit codes follow §8, and clippy is clean.

## Resolved decisions (former open questions)

| Former | Topic | Resolution |
|---|---|---|
| Q1 (r1) | Piped output | D43: downgrade to raw |
| Q2 (r1) | Cargo features | D42: fat binary; no fake server |
| Q3 (r1) | Job file formats | D44.12: JSON and TOML |
| Q4 (r1) | Mint TTL | D32: optional; never expires; no revocation in v1 |
| Q5 (r1) | Follow exit codes | D44.11: 0/20/21/22 |
| Q6 (r1) | Minting code location | D29: `metor-ci-auth` (plan 03) |
| Q1 (r2) | Ctrl-C while following | D49: detach, with `--cancel-on-interrupt` |
| — | Selector shape, timestamps, runner online, job role, cancel form, error format | D45, D28, D36, D30, D51, D47 |

## Cross-plan notes

- **Plan 01:**
  - Expose `JobStateKind: FromStr` for `--state`.
  - Actor-free `validate_job_spec(&Job)`, which the CLI calls through 02's `CreateJob::into_parts()`.
  - Task counts in `Job::Derived` are nice to have.
  - Register 5101–5109 and 5201–5205 per the allocation table. `ConfigError` (52xx) lives in
    `metor-ci-cli`, where plans 03 and 05 can reuse it.
- **Plan 02:**
  - The CLI relies on `Client::builder`, `list`/`list_all`, `list_watch`, `watch_one`,
    `jobs().cancel()`, `delete_if`, `logs().read`/`tail` (`tail` must end only on `Eof` and
    surface errors otherwise), `info()`, and an error type that implements
    `miette::Diagnostic` with the server's registry code.
  - The client also needs `ApiError` access for json-mode error output.
  - Drop `metor-ci-fake` (D42).
- **Plan 03:**
  - Export `metor_ci_server::{ServeArgs, ServerConfig, serve}`.
  - The CLI uses `metor-ci-auth` as defined in plan 03 §9, plus `inspect_verified(b64, &PublicKey)`.
  - Provide a test helper that boots `serve` on a test database.
- **Plan 05:** export `metor_ci_runner::{StartArgs, RunnerConfig, start}`.

## Issues found in 00-overview.md

- **I1:** the canonical sketches and the transition table are stale. The table still says
  "user (admin or job role)" for cancels, which D30/D31/D51 replace with: admin, user, or a job
  token scoped to that job or its parent, using the D51 forms. `Runner` also lacks `derived`.

## Open questions for the user

None. Every consequential choice in this plan is covered by D1–D51.
