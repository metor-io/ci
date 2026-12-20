# metor-ci Implementation Plans — Overview & Decisions

This is the source of truth that plans 01–05 build on. It records every major design
decision made during planning, plus the canonical shapes of the core types. Where a later
plan disagrees with this file, this file wins until someone changes it deliberately.

Base design: [`../DESIGN.md`](../DESIGN.md).

## Plan index & ordering

| # | Plan | Crates touched | Depends on |
|---|------|----------------|------------|
| 01 | [Shared models & schemas](01-models-and-schema.md) | `metor-ci-types`, `metor-ci-server` (migrations, entities) | — |
| 02 | [API contract & typed client](02-api-contract-and-client.md) | `metor-ci-types` (api module), `metor-ci-client` | 01 |
| 03 | [API server (Axum)](03-api-server.md) | `metor-ci-server`, `metor-ci-auth` (owns the token vocabulary), `metor-ci` | 01, 02 |
| 04 | [CLI](04-cli.md) | `metor-ci-cli`, `metor-ci` | 02 (parallel with 03) |
| 05 | [Initial runner](05-runner.md) | `metor-ci-runner`, `metor-ci` | 02, 03 (for e2e) |
| 06 | [metor-gpui extraction](06-metor-gpui.md) | metor repo: `libs/metor-gpui` (new), `libs/metor-panel` | PR metor-io/metor#81 |
| 07 | [GUI support in API, server and client](07-gui-api-support.md) | `metor-ci-types`, `metor-ci-server`, `metor-ci-client`, `metor-ci` | 01–05 (parallel with 06) |
| 08 | [Web GUI](08-web-gui.md) | `metor-ci-web` (new), `metor-ci` | 06, 07 |
| 09 | [Queues and webhooks](09-queues-and-webhooks.md) | all crates | 01–08 |
| 10 | [Sign-in through identity providers](10-oidc-login.md) | all crates | 01–09 |
| 11 | [Parents wait for their children](11-child-jobs.md) | all crates | 01–10 |
| 12 | [Dog-fooding on GitHub](12-github-dogfooding.md) | `metor-ci-cli`, `metor-ci-runner`, `example/k8s`, `.ci` | 09 |
| 13 | [One graph for jobs and tasks](13-unified-graph.md) | types, server, client, web, metor-gpui | 01–11 |
| 14 | [JobSpecs and Starlark](14-job-specs.md) | all crates | 01–13 |
| 15 | [Home, lists and run pages](15-home-and-lists.md) | web, metor-gpui, types, server | 01–14 |
| 16 | [Metadata](16-metadata.md) | all crates | 01–15 |
| 17 | [Projects](17-projects.md) | all crates | 01–16 |
| 18 | [Project isolation](18-project-isolation.md) | all crates | 17 |
| 19 | [Job page, rows and runs](19-gui-polish.md) | web, metor-gpui, types, server, client, CLI | 01–17 |
| 20 | [Job outputs](20-job-outputs.md) | all crates | 01–19 |
| 21 | [CLI contexts and private CAs](21-cli-contexts.md) | client, CLI, runner | 01–19 |
| 22 | [Design system, responsive layout and page polish](22-ui-polish.md) | web, metor-gpui, types, server, client | 01–20 |
| 23 | [Job identity tokens](23-id-tokens.md) | all crates | 01–22 |
| 24 | [Orthogonal edge routing](24-edge-routing.md) | metor-gpui (graph), example | 13, 22 |
| 25 | [Publishing the Terraform provider](25-terraform-provider-publishing.md) | terraform-provider-mci, .ci, example | 12, 14 |
| 26 | [Gates and the stage builder](26-gates.md) | all crates, metor-gpui | 11, 14, 20, 24 |

Plans 03 and 04 run in parallel. Both code against the contract and client from plan 02.

**Scope for the first pass:** the core primitives only (Job, Task, Runner), auth, events and
watch, and logs. Webhooks and Queues were deferred from the first pass and are planned in
plan 09 (D83–D102).

## Decision log

| ID | Topic | Decision |
|----|-------|----------|
| D1 | Task storage | Tasks are **embedded in the Job payload** and keyed by a user-chosen string `TaskKey`, unique within the job. `depends_on` refers to keys. |
| D2 | API style | **Pure CRUD with server-side validation.** No action endpoints. Claiming a job is a `PUT` that changes `state`. After creation, everything about a job is immutable except `state` and each task's `state`. The server validates every transition against a transition table (who may move what from where to where). |
| D3 | Concurrency | Every object row carries a **global `version`** (bigint from one Postgres sequence) plus `created_at`/`updated_at`. `PUT` requires the expected version (`If-Match` header or `version` in the body) and returns **409** on mismatch. |
| D4 | Events | Each mutation appends to an **`events` table** in the same transaction and sends `NOTIFY metor_events, '<seq>'`. Watchers can resume from a seq. Events are pruned by age. `event.seq == object.version` for that mutation, because they come from the same sequence. |
| D5 | Failure semantics | **Skip cascade + `allow_failure`.** Dependents of a failed or cancelled node go to `Skipped`. Tasks and jobs both have `allow_failure: bool`. When it is true, a failure counts as success for dependents and for the job result. |
| D6 | Logs | Runners POST **log chunks to Postgres** (`log_chunks` table, outside `objects`). Clients read them or tail them over a WebSocket. An S3 backend can be added later behind the same API. |
| D7 | Runner liveness | Runners send a heartbeat by `PUT`ting their Runner object with a new `last_seen`. A **PUT that changes only `last_seen` is a "touch"**: the row and version are updated but **no event is written**. A reaper in the server marks jobs owned by stale runners `Failed { reason: runner_lost }`. Nothing is requeued automatically. |
| D8 | Child jobs | `Job.parent: Option<JobId>`. The runner injects `METOR_CI_API_URL`, `METOR_CI_JOB_ID` and an attenuated `METOR_CI_TOKEN` into the task env, and `metor-ci job create` uses the parent automatically. ~~The parent's state does not depend on its children.~~ Replaced by D116: a parent waits for its children. |
| D9 | Scheduling | **Runner-side pull.** Runners watch for `Pending` jobs, evaluate `runner_selector` locally, and claim with a `PUT` carrying `If-Match`. A runner that loses the race gets 409 and moves on. The server never assigns jobs. |
| D10 | Selector | Runner `metadata: BTreeMap<String, serde_json::Value>`. `Exact`: JSON equality. `Contains`: array membership, or substring when the value is a string. `All([])` matches every runner and is the default selector. |
| D11 | Execution (initial runner) | A task's `cmds` are joined into one script and run with `bash -eo pipefail`. Each job gets a fresh working directory, shared by all its tasks. Tasks whose dependencies are satisfied run concurrently. |
| D12 | Crates | Virtual workspace: `metor-ci-types` (serde models and pure logic, **no DB/axum, wasm-safe** for the future gpui_web GUI), `metor-ci-server`, `metor-ci-client`, `metor-ci-cli`, `metor-ci-runner`, and `metor-ci` (the binary). |
| D13 | Auth | **Coarse biscuits from the start**, using `biscuit-auth` **pinned at 6.0** (7.0 is an alpha with breaking changes). Facts are `role(admin|runner|job)` plus right checks on (object_type, operation). Child-job tokens are attenuations of the runner token. The CLI has `auth keygen` and `auth mint`. Per-object policies come later. |
| D14 | DB layer | **SeaORM 2.0** (on sqlx 0.9) with entities for `objects`, `events` and `log_chunks`, and `sea-orm-migration` for migrations. LISTEN/NOTIFY uses the underlying sqlx `PgPool` (`PgListener`). |
| D15 | Test DB | `#[sqlx::test]` with `DATABASE_URL`, wrapping the per-test pool into a SeaORM connection. Postgres comes from the nix devshell. |
| D16 | CLI style | Composable crates: `owo-colors`, `comfy-table` or `tabled`, `indicatif`, `cliclack`. A local `style` module holds the palette. Output formats are `pretty`, `raw` and `json`. |
| D17 | Job terminal state | **Derived by the server.** Runners move jobs `Pending→Claimed→Running` and update task states. When every task is terminal, the update handler computes the job's result in the same transaction and then unblocks or skips dependent jobs. |
| D18 | Cancel & timeouts | A user PUTs `state=cancelling`; a job that hasn't been claimed goes straight to `cancelled`. The runner watches its jobs, kills process groups and marks the tasks `cancelled`, and the server derives `cancelled` for the job. `Task.timeout_secs: Option<u64>` is enforced by the runner and produces `Failed { reason: timeout }`. |
| D19 | Names | A partial unique index on `(type, name) WHERE type <> 'job'`. Runners, webhooks and queues can be addressed by name. Job names are display labels only. |
| D20 | Plan split | **Contract-first.** Plan 01 covers domain types, pure validation and the DB schema. Plan 02 covers the API contract and the typed client. Plan 03 implements the contract on the server. |
| D21 | CLI grammar | Noun-first: `metor-ci job list`, `metor-ci job run -- cargo test`, `metor-ci serve`, `metor-ci runner start`. |
| D22 | Tooling | Match the metor repo: nix flake (crane + rust-overlay) with Postgres and sqlx-cli/sea-orm-cli in the devshell, a `justfile`, `rust-toolchain.toml`, edition 2024, `[workspace.lints.clippy] all = "warn"`, thiserror in libraries, miette in the binary, clap derive, and tracing. |
| D23 | Artifacts | ~~**Deferred.** Terminal task states carry `artifacts: Vec<serde_json::Value>` (default empty) and the shape is designed later.~~ Replaced by D182: artifacts are objects. |
| D24 | Binary name | `metor-ci`. |

### Decisions from plan review (round 2)

These were settled after the five plan drafts came back. **Where one of these conflicts with an earlier row, it supersedes that row.**

| ID | Topic | Decision |
|----|-------|----------|
| D25 | Event gaps (amends D4) | Use an **xid8 snapshot horizon**. Each event row stores `xid xid8 DEFAULT pg_current_xact_id()`. The watch hub delivers events in seq order, but only those whose transaction is no longer in flight (`xid < pg_snapshot_xmin(pg_current_snapshot())`). Later seqs wait in a held-back buffer while an earlier one is still uncommitted. Writes stay fully concurrent, with no global advisory lock. |
| D26 | Watch filters | Add `events.prev_state jsonb`. A filtered watch delivers an event if **either the old or the new** state/runner_id matches the filter, so watchers see objects leave a filter. |
| D27 | Runner self-fail (amends D17) | The owning runner may move a task `pending → failed{runner_error}`, for example on a setup failure; the rest of the task DAG skip-cascades and the server derives the job result as usual. The owning runner may also **abandon** a job (`claimed/running/cancelling → failed{runner_lost}`) when it restarts and finds jobs it owned before; the server finalizes the non-terminal tasks. `JobFailure` = `task_failed | runner_lost | runner_error`. |
| D28 | Timestamps | **The server stamps every timestamp** in a changed job/task state, plus `last_seen`, using its own clock. Clients may omit these fields; any value they send is overwritten. `metor-ci-types` stays clock-free (functions take `now`). |
| D29 | Auth crate (amends D12) | A new **`metor-ci-auth`** crate holds the biscuit vocabulary, `mint`, `attenuate_for_job` and verification helpers. It is shared by server, CLI and runner, which keeps biscuit out of `metor-ci-types`. |
| D30 | Roles (amends D13) | The mintable roles are **`admin`**, **`runner`** (bound by `runner("name")`) and **`user`** (humans: create/read/cancel jobs, read runners). There is **no mintable `job` role**. A job token is a runner token with an appended block: `check if job_scope(N)`. The server supplies `job_scope(N)` only while that runner owns non-terminal job N. |
| D31 | Job-token powers | A job token can create jobs whose `parent == N`, read anything, and cancel only job N or its direct children. Once job N is terminal the token is dead, and it also carries a 24h TTL as a backstop. |
| D32 | Token expiry | `auth mint --ttl` is optional and adds a datalog time check; without it the token never expires. A **DB revocation table is deferred** to a later plan; v1 has no revocation. |
| D33 | PUT version | **The body `version` is canonical and required.** `If-Match` is optional; if it is present it must match. |
| D34 | Runner registration | `POST /runners` returns 409 if the name already exists. The client helper `register()` does GET → POST or PUT. **The runner owns its metadata:** each start replaces it with detected values plus config. Runner names may not be all digits, so `/runners/{id-or-name}` is never ambiguous. |
| D35 | Touch (amends D7) | A heartbeat PUT must carry the current version, which is checked as a CAS. On success **only `last_seen`/`updated_at` change: no version bump and no event.** This keeps `version == seq of the object's last event`. |
| D36 | Derived fields | Inspired by k8s: `Object<T>` has a `derived: T::Derived` block that the server **computes on read, ignores on write and never persists**. Runner: `online: bool`. Job: room for summaries such as task counts. A read-only endpoint, `GET /api/v1/info`, also exposes the API and server version, `runner_stale_after_secs`, event retention and server time. |
| D37 | DAG scheduling | **In-job scheduling lives in the runner's shared control loop.** The `Executor` trait only prepares a per-job environment and runs/kills single task scripts in it. |
| D38 | Host env | Tasks **inherit the runner's full environment except secrets**: `METOR_CI_TOKEN` and the runner's config token are stripped. On top of that come `[runner.env]`, then the task's `env_vars`, then the injected `METOR_CI_*` vars. |
| D39 | Bg processes | SIGKILL the task's process group when its bash exits. |
| D40 | Shutdown & backpressure | On the first SIGINT/SIGTERM the runner drains: it finishes running jobs and claims nothing new. A second signal or `shutdown_timeout_secs` kills and abandons (D27). Logs buffer in memory up to 16 MiB per task; after that the task's output pipe blocks, so nothing is lost. |
| D41 | Log rules | `seq` must strictly increase per (job, task). Re-sending the same seq with identical content is a no-op; different content gets 409. Appends after the task is terminal are rejected, because the runner flushes before its final PUT. Logs live until their job is deleted. |
| D42 | Packaging (amends D12) | v1 builds one **fat binary** with no server/runner cargo features. **No fake server crate.** Plan 04 writes most of the CLI against the plan 02 client and saves integration testing until plan 03 lands. Unit and snapshot tests of the output formatting can start right away. |
| D43 | Piped output | When nothing explicit is set (`-o`, env or config) and stdout isn't a TTY, `pretty` downgrades to `raw`. |
| D44 | Small defaults (all accepted) | (1) Runner DELETE returns 409 while the runner owns active jobs. (2) Deleting a job is rejected while a non-terminal job depends on it. (3) A job needs at least one task. (4) No idempotency keys in v1. (5) Lists default to newest first, with `?order=asc`. (6) Migrations auto-run on `serve` (`run_migrations = true`). (7) Work dirs are deleted on success, kept on failure, at most 10. (8) Claims go oldest first with 0–200 ms jitter. (9) A partial GIN index on `payload->'depends_on'` for blocked jobs. (10) An `event_watermark(pruned_through)` table detects when a watcher must resync. (11) `--wait` exit codes: 0 ok, 20 failed, 21 cancelled, 22 skipped. (12) `job create -f` accepts JSON and TOML. (13) Crates live under `crates/`; `rust-toolchain.toml` is pinned to 1.100.0 (gpui 0.3 needs it; 1.98.0 until then). |
| D45 | Selector wire shape (fixes the D10 sketch) | `RunnerSelector` is internally tagged with `kind`, and its list variants are struct-like: `{"kind":"all","selectors":[...]}`, `{"kind":"any","selectors":[...]}`, `{"kind":"exact","key":"os","value":"linux"}`. |
| D47 | Errors & codes | **thiserror + miette everywhere, with globally registered numeric codes**, following metor-fsw-3's `framework_errors!` pattern. A single macro-generated registry in `metor_ci_types::codes` gives every error variant in every crate a stable `MCI-NNNN` code. Ranges: 1xxx validation/domain, 2xxx auth, 3xxx server/db/API transport, 4xxx runner, 5xxx CLI/config/client. Each error enum derives `thiserror::Error` + `miette::Diagnostic` with `#[diagnostic(code(...), help(...))]`, where the code comes from the registry. A test asserts codes are unique and listed in the registry, and retired codes are never reused. `docs/errors.md` is generated from the registry. API errors on the wire: `{"code":"MCI-1004","name":"task_cycle","message":"...","details":{...}}`. The HTTP status is a property of each registry entry. The client rebuilds the same diagnostic, so the CLI shows identical codes for local and server-side errors. |
| D48 | Duplicate runner guard | At startup, if the runner's `last_seen` is recent, wait 2×`heartbeat_secs`. If `last_seen` moved forward, exit with an error. `--takeover` skips the wait. |
| D49 | Ctrl-C while following | Detach: stop following, exit 130, and leave the job running. `--cancel-on-interrupt` opts in to cancelling. |
| D50 | Watch stalls | Accept xid-horizon stalls caused by long transactions elsewhere. Surface them in `/healthz` and logs, and document `idle_in_transaction_session_timeout`. |
| D51 | Cancel forms (clarifies D18/D46) | A user cancels an **unclaimed** job (`blocked`/`pending`) by PUTting `cancelled`, and a **claimed/running** job by PUTting `cancelling` with the job's current `runner_id`. The client helper `jobs().cancel()` picks the right form, retrying on conflict. |
| D46 | Cancelling | `Cancelling { runner_id: RunnerId, requested_at }`. `runner_id` is not optional, because only claimed/running jobs can enter `cancelling`. |

## Canonical type sketches

> **Note:** the sketches below are the round-1 shapes. Decisions D25–D46 amend them: the selector shape (D45), `Cancelling` (D46), `JobFailure.runner_error` (D27), the `derived` block on the envelope (D36), and the extra event columns (D25, D26). Plan 01 holds the authoritative definitions.

These sketches are deliberately rough. Plan 01 settles the exact serde attributes. The
wire JSON uses snake_case, and enums are internally tagged with `"state"` or `"kind"`.

```rust
// ---------- IDs ----------
// All IDs come from objects.id (bigint identity, a single global sequence).
// The typed newtypes are #[serde(transparent)] and appear as JSON numbers.
pub struct JobId(i64);
pub struct RunnerId(i64);
pub struct TaskKey(String);       // validated as [a-z0-9_-]{1,64}

pub enum ObjectType { Job, Runner, Webhook /*reserved*/, Queue /*reserved*/ }

// ---------- Object envelope ----------
// Columns hold the metadata and the payload holds T. On the wire they are flattened:
// { "id": 42, "name": "ci", "version": 1031, "created_at": ..., "updated_at": ..., ...T }
pub struct Object<T> { id, name: String, version: i64, created_at, updated_at, #[flatten] spec: T }

// ---------- Job ----------
pub struct Job {
    tasks: Vec<Task>,
    state: JobState,
    depends_on: Vec<JobId>,
    parent: Option<JobId>,
    queue: Option<QueueId>,          // reserved; must be None for now
    runner_selector: RunnerSelector, // default All([])
    allow_failure: bool,             // default false
}

#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Blocked,                                   // waiting on depends_on
    Pending,                                   // claimable
    Claimed    { runner_id: RunnerId, claimed_at },
    Running    { runner_id: RunnerId, started_at },
    Cancelling { runner_id: Option<RunnerId>, requested_at },
    Succeeded  { finished_at },
    Failed     { reason: JobFailure, finished_at },   // task_failed | runner_lost
    Cancelled  { finished_at },
    Skipped    { finished_at },                       // a dependency failed or was cancelled
}

// ---------- Task ----------
pub struct Task {
    id: TaskKey,
    name: Option<String>,            // display; defaults to id
    env_vars: BTreeMap<String, String>,
    cmds: Vec<String>,
    depends_on: Vec<TaskKey>,
    timeout_secs: Option<u64>,
    allow_failure: bool,
    state: TaskState,
}

#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Running   { started_at },
    Succeeded { finished_at, artifacts: Vec<serde_json::Value> },
    Failed    { reason: TaskFailure, finished_at, artifacts: Vec<serde_json::Value> },
              // TaskFailure: exit_code{code} | signal{signal} | timeout | runner_lost | runner_error{message}
    Cancelled { finished_at },
    Skipped   { finished_at },
}

// ---------- Runner ----------
pub struct Runner {
    metadata: BTreeMap<String, serde_json::Value>, // well-known: os, arch, core_count, memory, tags
    last_seen: DateTime<Utc>,
    // online/offline is derived from last_seen against the server's stale threshold
}

pub enum RunnerSelector {
    Exact    { key: String, value: serde_json::Value },
    Contains { key: String, value: serde_json::Value },
    Any(Vec<RunnerSelector>),
    All(Vec<RunnerSelector>),
}

// ---------- Events ----------
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Event<T> {
    Create { seq: i64, object: Object<T> },
    Update { seq: i64, object: Object<T> },
    Delete { seq: i64, id: i64 },
}
```

### Job transition table (who may do what)

"Server" means the transition happens only as a side effect inside a transaction. A client
PUT that tries it is rejected with 422.

| From | To | Actor |
|------|----|-------|
| (create) | `blocked` if any `depends_on` isn't terminal-success, otherwise `pending` (`skipped` if a dependency already failed) | server (the client must create with state `pending` or omit it) |
| `blocked` | `pending` / `skipped` | server, when dependencies finish |
| `pending` | `claimed{runner_id = caller}` | runner, with If-Match |
| `claimed` | `running` | owning runner |
| `blocked`/`pending` | `cancelled` | user (admin or job role) |
| `claimed`/`running` | `cancelling` | user |
| `running`/`cancelling` | `succeeded`/`failed`/`cancelled` | server, derived when all tasks are terminal |
| `claimed`/`running`/`cancelling` | `failed{runner_lost}` | server reaper |

**Task transitions** (only by the runner that owns the job): `pending→running` (allowed only
once every dependency is succeeded or allow-failed); `running→succeeded|failed|cancelled`;
`pending→cancelled` when the job is cancelling. `pending→skipped` happens only on the
server, as part of the cascade.

## Storage sketch

```sql
CREATE SEQUENCE metor_version_seq;
CREATE TYPE object_type AS ENUM ('job', 'runner', 'webhook', 'queue');
CREATE TABLE objects (
  id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  type       object_type NOT NULL,
  name       text NOT NULL,
  version    bigint NOT NULL DEFAULT nextval('metor_version_seq'),
  payload    jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, name) WHERE type <> 'job';
CREATE INDEX objects_job_state ON objects ((payload->'state'->>'state')) WHERE type = 'job';

CREATE TABLE events (
  seq         bigint PRIMARY KEY,            -- the same value as the object's new version
  object_type object_type NOT NULL,
  object_id   bigint NOT NULL,
  op          text NOT NULL,                 -- create | update | delete
  payload     jsonb,                         -- the full Object<T> after the change; null on delete
  created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE log_chunks (
  job_id     bigint NOT NULL,
  task_key   text NOT NULL,
  seq        integer NOT NULL,               -- assigned by the runner, monotonic per (job, task)
  stream     text NOT NULL,                  -- stdout | stderr | system
  data       text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (job_id, task_key, seq)
);
-- NOTIFY channels: metor_events ('<seq>'), metor_logs ('<job_id>:<task_key>:<seq>')
```

Deviation from DESIGN.md: the design says every object gets its own NOTIFY channel. This plan
uses **one `metor_events` channel carrying the seq**. The API server fans events out to
watchers in memory, filtering by type, id and query. Postgres sees one listener connection
instead of one per watched object.

## API surface sketch (`/api/v1`)

```
GET    /{type}                    list (filters: ?state= ?parent= ?runner_id= ?name=; ?limit= ?after=<id>)
POST   /{type}                    create
GET    /{type}/{id}               get (Runner also accepts a name in place of the id)
PUT    /{type}/{id}               full replace + validation; If-Match: <version>
DELETE /{type}/{id}               delete (jobs: terminal states only)
GET    /{type}/watch              WebSocket; ?since=<seq> plus the same filters as list
GET    /{type}/{id}/watch         WebSocket for one object
POST   /jobs/{id}/tasks/{key}/logs        append chunks (owning runner only)
GET    /jobs/{id}/tasks/{key}/logs        read (?after=<seq>)
GET    /jobs/{id}/tasks/{key}/logs/watch  WebSocket tail
```
`{type}` is `jobs` or `runners` for now. Auth is `Authorization: Bearer <base64 biscuit>`.
Errors are returned as `{ "code": "...", "message": "...", "details": ... }`.

## Config sketch (one TOML file, one block per role)

```toml
[server]
listen = "0.0.0.0:8420"
database_url = "postgres://..."
root_public_key_path = "/etc/metor-ci/root.pub"   # the server only verifies; minting happens in the CLI (D52)
runner_stale_after_secs = 60
event_retention_hours = 72

[runner]
api_url = "http://ci:8420"
token_path = "/etc/metor-ci/runner.token"
name = "gpu-box-1"
work_dir = "/var/lib/metor-ci/work"
max_concurrent_jobs = 2
heartbeat_secs = 10
[runner.metadata]
tags = ["gpu", "x86"]

[cli]
api_url = "http://ci:8420"
token_path = "~/.config/metor-ci/token"
output = "pretty"
```
Config is looked up in this order: `--config`, then `$METOR_CI_CONFIG`, then `$XDG_CONFIG_HOME/metor-ci/config.toml`.
Env vars override individual fields (`METOR_CI_API_URL`, `METOR_CI_TOKEN`), which is how
tasks running inside a job reach the API.

## Review amendments (cross-plan consistency pass)

| ID | Amends | Decision |
|----|--------|----------|
| D52 | D25 | The literal per-event `xid < xmin` rule isn't sufficient on its own. **Each write transaction calls `pg_current_xact_id()` before an explicit `nextval`, inside one `commit()` path** (plan 03 §4). No write path may rely on `DEFAULT nextval`. The hub advances a horizon from (seq, xid) pairs, as described in plan 03 §7. Plan 01's SQL follows plan 03. |
| D53 | D47 | Registry strings can't go into `#[diagnostic(code(...))]` directly. Every error enum uses plan 01's **`coded_diagnostic!`** macro instead of `derive(Diagnostic)`. The allocation table below is authoritative. |
| D54 | D44(9) | The GIN index on `payload->'depends_on'` covers **all non-terminal jobs**, because the delete check (D44(2)) needs it too. Queries repeat plan 01's index predicate verbatim. |
| D55 | D36 | The `/info` field is `now`, not `server_time`. |
| D56 | config | The server needs only `root_public_key_path`. It never mints, because job tokens are attenuated by runners and other tokens are minted by the CLI. |
| D57 | D30 | Deleting a runner is **admin-only**. |
| D58 | API | A PUT that changes nothing after stamping is a **no-op**: it returns the current object with no version bump and no event. |
| D59 | create | Job `name` defaults to the constant `"job"` (names are display-only, D19). When a job token creates a job, the server fills `parent` **before** validation. At most 500 tasks per job. |
| D60 | names | `watch` is a reserved name for runners (and other addressable types). |
| D61 | D52 | The horizon probe uses a **freshly assigned xid** (`pg_current_xact_id()` in its own autocommit statement), not `pg_snapshot_xmax`. xmax is latest-completed + 1, so it can equal a still-open writer's xid. Verified against Postgres 17: with writer 1722 open, the snapshot read `1722:1722:`. Plan 03 §7.1 has the corrected algorithm. |
| D62 | task states | Finished task states (`succeeded`, `failed`, `cancelled`, `skipped`) carry `started_at: Option<DateTime>`. The server stamps it, copying it from the preceding `running` state, so it is `null` for a task that never ran. Clients can show durations. |
| D63 | plan 03 §4 | Writes go to the database immediately through `db::Tx`, a thin wrapper around the transaction with generic `lock`/`lock_many`/`insert`/`update`/`delete` over `T: Spec`. Reads shared by every type are the `ObjectQueries` extension trait, usable on the pool or the transaction. Type-specific operations (job create/update/propagate, the runner heartbeat) live in `model::<type>` as functions taking `Tx`. Replaces the staged `MutationTx` (`Staged`, the job overlay, `CommitOutcome`): reads inside the transaction see its own writes, so propagation needs no overlay. `Tx` assigns the xid once before its first `nextval`, keeping the D52/D61 horizon invariant for insert-only transactions. |
| D64 | GUI: shared crate | Shared gpui primitives move into a new crate **`metor-gpui`** in the metor repo (`libs/metor-gpui`), built on top of metor-io/metor PR #81. metor-panel is migrated to consume it **in the same change**, so there is one copy. Telemetry-specific theme methods (alarm, run-state, gradient, map, density) stay in the panel as an extension trait. metor-ci depends on metor-gpui by git rev. This replaces the name `metor-ui` in DESIGN.md. Plan 06. |
| D65 | GUI: targets & build | v1 is **web only**, built with gpui_web, **single-threaded on stable Rust**: `gpui_platform` default features are off for wasm, so no nightly and no COOP/COEP headers. The app is plain gpui, so a desktop build later is mostly a new `main`. |
| D66 | GUI: serving | `metor-ci serve` serves the GUI from `/`, same origin as `/api/v1`. `just web` builds the wasm bundle into `dist/`. The `web` cargo feature of `metor-ci` embeds `dist/` (rust-embed). Without the feature, `/` serves a short "GUI not built" page. Any non-`/api` path falls back to `index.html` (path routing). |
| D67 | GUI: auth | v1 login is **paste a token** (user or admin). It is kept in `localStorage` and sent as `Authorization: Bearer` on REST. WebSockets authenticate with the subprotocol header `Sec-WebSocket-Protocol: metor-ci.v1, bearer.<token>`; the server accepts it alongside the header form and echoes `metor-ci.v1`. Minting tokens from the GUI is **out of v1**; Settings shows the CLI command instead. |
| D68 | GUI: client | `metor-ci-client` becomes **wasm-capable**. reqwest is used on both targets, and the WebSocket transport is chosen by cfg: tokio-tungstenite natively, browser WebSocket on wasm. Watch, resume and conflict logic stay shared. |
| D69 | GUI: state | API state lives in **store entities fed by list+watch**: one per open query, keyed by filter, ref-counted by the views using it, and dropped when unused. The event → store reducers are pure and unit-tested natively. Everything is live; there is no polling except `online` on runners (heartbeats emit no events, D35). Socket drops show a "reconnecting" banner. |
| D70 | GUI: navigation | A sidebar styled like metor-panel's vertical tabs lists **Jobs, Runners, Webhooks, Queues, Settings**. Webhooks and Queues are shown disabled until they exist. Path routing with history: `/jobs`, `/jobs/{id}`, `/jobs/{id}/{tasks\|graph\|timeline\|related}`, `/jobs/{id}/tasks/{key}#L{n}`, `/runners`, `/runners/{name}`, `/settings`. |
| D71 | GUI: job list | Two sections: **active** (blocked, pending, claimed, running, cancelling), then **recently finished**, paged newest first with "load more". The list shows **root jobs only**; children nest under their parent and expand. The **table is the default**, with a toggle to cards that is remembered per browser. Filters: state, name, runner, parent. |
| D72 | GUI: job page | Buildkite-style. A header (state, id, name, runner, timings, actions), then tabs **Tasks \| Graph \| Timeline \| Related**. On Tasks, clicking a task expands its log inline with a live tail. On Graph and Timeline, selecting a task opens its log in a side panel. |
| D73 | GUI: related jobs | The Related tab shows the **neighbourhood** of a job: upstream deps, downstream dependents, parent and children, up to 2 hops (adjustable). It has both a graph view and a Gantt view. |
| D74 | GUI: graph & Gantt | Both are **generic widgets in metor-gpui**. `GraphView` takes nodes and edges and lays them out left→right in layers, with pan and zoom. Layout uses an existing crate if one fits (wasm-safe, no threads, about 500 nodes, edge routing); otherwise a hand-rolled Sugiyama layout. `Gantt` has **one lane per item**, ordered topologically. Bars run `started_at → finished_at`; running bars grow to a live "now" line, and queued time is drawn faintly. Dependency arrows can be toggled. The Gantt reuses the panel timeline's `Interval` model. |
| D75 | GUI: logs | The log viewer is virtualized with a live tail: it follows at the bottom and has a jump-to-bottom button. It also supports ANSI SGR colors, find with next/prev and a filter-to-matches mode, linkable line numbers (`#L120`), per-chunk timestamps you can toggle, and stdout/stderr marking. |
| D76 | GUI: actions | v1 has two write actions. **Cancel** (D51 forms) asks for confirmation. **Re-run** creates a new job with the same name, tasks, `runner_selector` and `allow_failure`, drops `depends_on` and `parent`, and opens the new job. |
| D77 | GUI: settings & theme | The Settings page has three sections. **Connection & token**: API URL if not same-origin, replace or clear the token, and the decoded token info. **Server info**: `/info` and `/healthz` watch status. **Appearance**: theme, density, relative/absolute timestamps and local/UTC. All metor-gpui palettes ship, with DARK as the default. Job and task state colors are theme tokens. |
| D78 | Job history | Terminal job states (succeeded, failed, cancelled, skipped) gain `runner_id: Option<RunnerId>` and `started_at: Option<DateTime>`; both are `None` if the job never ran. The server stamps them from the preceding owned state, as D62 does for tasks. `JobFilter` gains `ran_by`, which matches `runner_id` in any state. This is a wire change, so fixtures are updated. |
| D79 | Job filters | `JobFilter` gains `root: Option<bool>` (`parent IS NULL`) and `depends_on: Option<JobId>`, which uses the D54 GIN index. Both are watchable, with the usual old-or-new matching (D26). |
| D80 | GUI: runners | A table shows name, online/stale, last seen, tags and metadata summary, and current jobs. The detail page shows the full metadata as a JSON tree, active jobs, recent jobs via `ran_by` (D78), and admin delete. |
| D81 | GUI: testing | Pure logic (reducers, layout, ANSI parser, routing, Gantt math) has native unit tests. Views get gpui `TestAppContext` tests against `spawn_test_server`. There are no visual snapshots or browser tests in v1. |
| D82 | GUI: text input | metor-gpui's `TextField` is ported to gpui's `EntityInputHandler` during extraction, so gpui_web's IME and clipboard paths work. The panel gets the same fix. |

### Queues and webhooks (plan 09)

| ID | Topic | Decision |
|----|-------|----------|
| D83 | Queue model | **Waiting jobs are not objects.** A queue holds an ordered `entries` array of job specs (`CreateJob`). A job object is created only when the queue pops an entry into a free slot, in the same transaction that freed it (DESIGN.md §Model Layout). `Job.queue` on a job means it was popped from, or inherits a slot in, that queue. There is **no new job state**. |
| D84 | Queue object | `Queue { concurrency: u32 (≥ 1, default 1), paused: bool, entries: Vec<QueueEntry>, active: Vec<JobId> }`. `active` is server-owned. **No cap on `entries`.** While `paused`, nothing is popped; active jobs finish and enqueues are still accepted. |
| D85 | Enqueue | **`POST /jobs` with `queue` set** (an id or a name, stored as the id). If the queue isn't paused, has no entries and has a free slot, the job is created at once (201, `Object<Job>`). Otherwise the server appends an entry and answers **202** with `{queue_id, entry_id, position}`. An entry's id is the seq of the write that enqueued it. A popped job records `queue_entry` and `enqueued_at`. |
| D86 | Entry removal | **`PUT` the queue without the entry.** Users may remove any entry, and job tokens only entries whose `parent` is their job. Admins may also reorder entries (the stand-in for priority) and change `concurrency`/`paused`. Nobody adds entries or edits their contents through PUT, and `active` is server-owned. |
| D87 | Queues and `depends_on` | **A job with `queue` set may not have `depends_on`**, whether enqueued or inheriting. Dependency propagation therefore never touches a queued job, and a queue row is always locked before its jobs (queue ids are smaller), keeping plan 03's ascending lock order with no new exception. |
| D88 | Slot inheritance | A job created by job token N with `queue = Q`, where job N is non-terminal and has `queue = Q`, is **created directly** under its ancestor's slot. It never enqueues and isn't added to `active`. This avoids a parent waiting on its own child. |
| D89 | Pop rules | FIFO in array order. Any terminal state of an `active` job releases its slot, including the reaper's `runner_lost`. The queue pops while `!paused`, `active.len() < concurrency` and entries remain: after a release, an enqueue, an entry removal, a concurrency raise or an unpause. Lowering concurrency drains without cancelling. Pop doesn't revalidate: an entry whose parent was deleted is still created (D8). |
| D90 | Queue admin | Admins create and delete queues and change their config. Anyone who can create jobs may enqueue to any queue. Delete returns **409 `queue_busy`** while the queue has entries or active jobs. |
| D91 | Webhook templates | The webhook's `job` is a `CreateJob` whose **string leaves are minijinja templates, `cmds` included**, rendered one at a time, so a payload can't add structure. Identifiers stay literal: task ids, task `depends_on` and env var names. Undefined values are **strict** errors. A `shell_quote` filter (alias `sh`) is provided. The template may not set `parent`. |
| D92 | Context and filter | The template context is `body`, `query`, `headers` (lowercase names), `webhook {id, name}` and `delivery {id, received_at}`. An optional `when` expression is evaluated first; if it's false, the server answers 200 `{delivery_id, skipped: true}` and creates no job. |
| D93 | Sender verification | A per-webhook `verify` mode: `none`, `token {header}` (constant-time compare), `hmac_sha256 {header, prefix}`, and the presets `github` (`x-hub-signature-256`, `sha256=`) and `gitlab` (`x-gitlab-token`). `none` is allowed, with warnings in the CLI and GUI. The verify header is never stored. |
| D94 | Webhook secrets | Kept in a **`webhook_secrets` table, write-only over the API** (`PUT`/`DELETE /webhooks/{ref}/secret`). They never appear in objects or events. The webhook payload carries a server-owned `secret_set_at` so watchers see rotations. |
| D95 | Delivery history | A **`webhook_deliveries` table** outside `objects`, pruned after `delivery_retention_hours` (default 168). It records headers, body, outcome and job id. Deliveries that fail verification are **recorded without a body**. Read via `GET /api/v1/webhooks/{ref}/deliveries[/{id}]`. There is no watch. |
| D96 | Receiving endpoint | **`POST /hooks/{name}`**, outside `/api/v1`, with no bearer auth. 201 `{delivery_id, job_id}` (or `entry_id` when the job is enqueued), 200 when skipped, 401 when verification fails, 422 when rendering or validation fails, 404 for an unknown name. |
| D97 | Provenance | `Job.trigger: Option<Trigger>`, server-set and immutable: `{kind: "webhook", webhook_id, delivery_id}`. The runner injects `METOR_CI_WEBHOOK_ID` and `METOR_CI_WEBHOOK_DELIVERY` for such jobs, and tasks fetch the full payload from the API. `JobFilter` gains `queue` and `webhook`. This is a wire change. |
| D98 | Body formats | `body_format: auto \| json \| form \| text`, default `auto` (chosen by Content-Type). |
| D99 | Webhook admin and actor | Only admins create, update or delete webhooks and set secrets. Everyone may read webhooks and deliveries. Jobs are created as **`Actor::Webhook(WebhookId)`**: root jobs only, otherwise validated like `User`. |
| D100 | Duplicate deliveries | **Deferred**, like D44(4): a redelivery creates another job. |
| D101 | Renderer | The renderer and template validator live in **`metor-ci-types` behind a `template` feature**, shared by the server, `webhook test` and the GUI. |
| D102 | Plan shape | **One plan (09), GUI included**, built queues first, then webhooks. The sidebar entries are enabled, and D70's routes gain `/queues`, `/queues/{name}`, `/webhooks` and `/webhooks/{name}`. |

### Sign-in through identity providers (plan 10)

| ID | Topic | Decision |
|----|-------|----------|
| D103 | Providers | Three provider kinds: **generic `oidc`** (discovery; covers Google, Okta, Keycloak, Cognito), **`entra`** (single tenant) and **`github`** (OAuth2 plus the REST API, since GitHub has no OIDC for user sign-in). Built on the **`openidconnect`** crate and its `oauth2` re-export. AWS IAM Identity Center (SAML) is **deferred**. |
| D104 | Session key (amends D56) | The server signs session tokens with its own **session key**, trusted through a **root-signed delegation certificate** made offline by `auth delegate`. The server still never holds `root.key`. Session tokens use biscuit `root_key_id` 1. |
| D105 | Grants | A binding grants a **role (admin or user) and/or scoped rights**: `{op, resource, name?}`, where `name` is a glob on named resources (queue, webhook, runner) and jobs are resource-wide. Rights become `right(..)` authority facts, and `POLICY` gains rules that allow on them. |
| D106 | Storage | **`identity_provider` and `role_binding` are object types** (versioned, evented, watchable, CRUD from the CLI and GUI). Provider client secrets live in a write-only table, as in D94. Admins write; everyone reads. |
| D107 | Matching | A binding names a **subject**: a user by the provider's stable id, a verified email, or a group (Entra group id, OIDC groups claim, GitHub `org` or `org/team`). An optional minijinja **`when`** over the normalized claims can only narrow the match. |
| D108 | No match | Each provider has an optional **`default_grant`** for anyone it authenticates. With no default and no matching binding, sign-in is refused. |
| D109 | Sessions | After the callback, the token goes to the GUI in the URL fragment and is **kept in `localStorage`** like a pasted token (D77). A **`sessions` table** backs every session token (`session(id)`): rights are fixed at sign-in, and logout and admin revoke take effect on the next request. Mapping changes apply at the next sign-in. |
| D110 | Identity | Session tokens carry **`identity(provider, subject)`**, and `Job` and `QueueEntry` record a server-set **`created_by`** principal. This is a wire change. |
| D111 | Entra groups | Group ids come from the ID token's `groups` claim. On **overage**, they come from Microsoft Graph `getMemberObjects`. |
| D112 | CLI sign-in | **`metor-ci auth login`** uses a loopback redirect to `127.0.0.1` and saves the session token. |
| D113 | Session TTL | A fixed lifetime, **`session_ttl_hours`, default 12**, then sign in again. No refresh. |
| D114 | Certificate cap | The delegation certificate pins a **maximum role and an expiry**. Session tokens beyond the cap are refused at verify time. |
| D115 | Plan shape | **One plan (10), GUI included**, on the stacked branch `oidc`. Object names are `identity_provider` and `role_binding` (`/identity_providers`, `/role_bindings`). |

### Parents wait for their children (plan 11)

| # | Decision | Choice |
|---|---|---|
| D116 | Waiting parents (replaces D8) | When a job's own tasks finish while it has **non-terminal children**, it moves to a new non-terminal state **`waiting`** instead of a terminal one. No runner owns a waiting job: its runner's slot is free, and the reaper ignores it. It settles when its last child does. This recurses, so a job waits for its whole subtree. `depends_on` and queue slots (D89) see a waiting job as unfinished. |
| D117 | Outcome | A parent settles to **the worse of its own tasks and its children**. Any child that ends `failed` or `cancelled` makes a parent whose tasks succeeded end **`failed {child_failed}`**, a new `JobFailure`. Skipped children don't count. |
| D118 | Cancel cascade | Cancelling a job **cancels its whole non-terminal subtree**, whether the job is running or waiting, using the D51 form each child's state needs. A waiting job that is cancelled ends `cancelled` at once. |
| D119 | Plan shape | **Plan 11, GUI included**, on the stacked branch `child-jobs` off `oidc`. |

### One graph for jobs and tasks (plan 13)

| # | Decision | Choice |
|---|---|---|
| D120 | Family graph | The job page's graph shows the job's whole **family**, walked all the way up and down. Each job is a **collapsible box** with its tasks inside as nodes. Task→task arrows run inside a box, and job→job arrows run between boxes (solid for `depends_on`, dashed for parent→child). |
| D121 | Widget (extends D74) | **metor-gpui's `GraphView` gains groups**: a node may contain a sub-graph, laid out recursively (inner graph first, then the box's size feeds the outer layout), with a header and a collapse toggle. The work happens on metor's `metor-gpui` branch through a path dependency; the user pushes it before the rev is bumped. |
| D122 | Fetching (amends D73) | New **`GET /jobs/{id}/family`**: one recursive query, capped, that reports truncation. New watchable multi-id `JobFilter` fields keep every member live and discover new children and dependents. This is a wire change. |
| D123 | Tabs (amends D70, D72) | **Graph** (the family) is the **default tab**, then Tasks and Timeline. Related is folded into Graph. Clicking a task in any box opens its log in the side panel; clicking another job's header opens that job. |
| D124 | Expanded boxes | Initially expanded: the job being viewed, plus every job that is unfinished or failed. Toggles stick while the page is open. |
| D125 | Tasks in the jobs list | An expanded job row shows its **tasks as rows**, above its child jobs. A task row opens that task's log. |
| D126 | Plan shape | **Plan 13** on the stacked branch `unified-graph` off `github-dogfooding`. |

### JobSpecs and Starlark (plan 14)

| # | Decision | Choice |
|---|---|---|
| D127 | Language (replaces D91, D92's template, D107's `when` syntax) | **Starlark replaces minijinja everywhere**: JobSpec programs, webhook `when` and `args`, and role binding `when`. minijinja is removed. |
| D128 | Migration | **Break and recreate.** Existing jinja webhooks and expressions aren't converted; they are recreated by hand. |
| D129 | Where it runs | **Server only.** Stored specs, webhooks and `when` expressions are evaluated by the server. In-repo dynamic pipelines stay scripts that call `metor-ci job create`. |
| D130 | Output | A program returns a **tree of jobs**: one or more jobs, each with optional `children`, and `depends_on` that may name other jobs of the same program. The server creates the tree in one transaction. |
| D131 | Name | **`job_spec`**: `/job_specs`, `metor-ci spec …`, "Specs" in the GUI. |
| D132 | Webhooks (amends D91–D93) | A webhook is a **trigger for a spec**: `spec`, a Starlark `when`, and a Starlark `args` expression over the delivery. It no longer builds jobs itself. |
| D133 | Params | A spec's params are the **typed signature of its `main` function**. The server reads it on save and stores it in `derived`; args are checked against it before running. |
| D134 | Shared code | **No `load()` in v1.** A spec is self-contained apart from the builtins. |
| D135 | Re-runs | **Re-run replays** a run's stored output exactly, as a new run number. **"Run with latest"** re-evaluates the newest spec version with the same args. |
| D136 | Numbering | **Per spec, per run**, assigned when the run is requested. Every job the program creates records `{spec, version, number}`. Counters live outside the spec object. |
| D137 | Rights (extends D105) | New op **`run`** on resource **`job_spec`**, with name globs. Running creates exactly what the program returns, without needing `create job`. Users may run every spec; job tokens may run specs, and the tree becomes children of their job. |
| D138 | History | Every saved version of a spec's program is kept. A run records the version it used. |
| D139 | Sandbox | starlark-rust, with type annotations checked. No I/O, clock or randomness, so the same version and args always give the same jobs. Step and memory limits apply. Builtins: `job()`, `task()`, selector helpers, `json`, `struct`. |
| D140 | Plan shape | **Plan 14** on the stacked branch `job-specs` off `unified-graph`. |
| D141 | Inputs (amends D133) | A spec declares its inputs with **input builtins as `main`'s defaults**: `string`, `integer`, `number`, `boolean`, `choice` and `choices`, each taking `default`, `description` and kind-specific options. Choices and choices lists take `options`; numbers take `min` and `max`; strings take `pattern` and `multiline`. The server evaluates the defaults on save, so the program stays the one source of truth; `main` receives plain values. |
| D142 | Input kinds | v1: one-line and multi-line strings, integers and floats with optional bounds, booleans as checkboxes, a choice as a dropdown, and a multi-select over options. Server-object pickers and masked inputs are deferred. |
| D143 | Run dialog | The GUI's **Run** dialog is generated from the inputs and **always starts from the defaults**, with no prefill from past runs. Re-run (D135) replays without a dialog. |
| D144 | Other surfaces | `metor-ci spec run` **prompts** for missing required inputs when stdin is a terminal, with choices shown as a picker, and `spec get` lists the inputs. Webhook `args` are **validated with the same rules**, and a delivery that fails is recorded with the inputs it failed on. |

### Home, lists and run pages (plan 15)

| # | Decision | Choice |
|---|---|---|
| D145 | List rows | A shared **list of two-line row cards** in the style of Buildkite's list view: a status icon, a title over a muted subtitle, right-aligned metadata (runner or owner, duration, age) and a chevron. The chevron expands the row in place; a click elsewhere opens the item. It is a generic widget in **metor-gpui** (extends D74). |
| D146 | List or table (amends D71) | **Every list page has a List/Table toggle**, remembered per page in the browser: jobs, specs, webhooks, queues and runners. The jobs page's Cards view is replaced by List. |
| D147 | Home | A **home screen at `/`**; the jobs list moves to `/jobs`. It shows **Now**, then **Recently finished**. Now holds running and waiting spec runs, standalone root jobs, and queue entries still waiting. A spec run is one row, with its jobs hidden. It is live. |
| D148 | Run page | A spec run has its own page, **`/specs/{name}/runs/{n}`**: its args, trigger and state, its jobs as the family graph (every job of the run, linked or not), and re-run buttons. A run row's chevron lists its top-level jobs. |
| D149 | Plan shape | **Plan 15** on the stacked branch `home-and-lists` off `job-specs`. |

### Metadata (plan 16)

| # | Decision | Choice |
|---|---|---|
| D150 | Shape | `metadata` is a **JSON object** (`BTreeMap<String, Value>`), like a runner's. Rendering comes from **well-known keys** and from **typed values** recognized by shape; anything else is plain. |
| D151 | Well-known keys | v1: `git.repo`, `git.commit`, `git.branch`, `git.tag`, `github.pr`, `github.issue`, `github.actor`, rendered as linked short SHAs, ref pills and `#42` PR links. |
| D152 | Typed values | **Links** `{url, label?}` and **status values** `{value, unit?, label?, tone?}`, with the unit driving formatting and the tone the color. |
| D153 | Where it lives | On **specs, spec runs, jobs and tasks**. |
| D154 | Starlark | `main` may return **`run(jobs, metadata = {...})`**; `job()` and `task()` take `metadata =`. |
| D155 | Writes | Set **at creation**, then **merged**: a running job's token may merge into **its job, its tasks and its spec run**, and users with `update` may too. Merges are live events. |
| D156 | Filters | Jobs and runs **filter by metadata**, exact match on top-level keys (`?meta.git.branch=main`), watchable. |
| D157 | Task env | Tasks see their run's, job's and own metadata as **`METOR_CI_META_*`** env vars at start. |
| D158 | GUI | **Pills in list rows** for well-known and typed entries, and a **Metadata section** on run, job and spec pages listing everything. |

### Runs, GitHub statuses and the runner image

D159–D168 are taken by plan 17 (projects), still on its own branch.

| # | Decision | Choice |
|---|---|---|
| D169 | Run membership (amends D148) | A job created under a parent that belongs to a spec run **joins that run**, so the run's graph, Jobs tab and `?spec_run=` lists hold every job below the ones it created. New jobs only; nothing is backfilled. |
| D170 | GitHub statuses | Besides `metor-ci/<job>`, the reporter posts each **root job as `metor-ci`**, the push's whole result (D117), to require in branch protection. Reporting stays in `reporter.sh`; moving it into the server is deferred. |
| D171 | Runner image | **Debian (trixie-slim) pinned by digest** as `fromImage`, with Nix layers for metor-ci, tini, Nix and the tools slim lacks, linked into `/usr/local/bin`. |

### Projects (plan 17)

| # | Decision | Choice |
|---|---|---|
| D159 | Membership | **Every job, spec, webhook and queue belongs to a project.** The migration creates a **`default`** project for existing objects; it is an ordinary project, and nothing falls back to it on the API. |
| D160 | Names | Names are **unique per project**. Refs take `name` within the current project or **`project/name`**; ids stay global. |
| D161 | Project object | An object type with **name, description and metadata** (plan 16; its `git.repo` links the whole project). Admins create; no rename; delete only when empty; `default` can't be deleted. |
| D162 | Crossing | **Nothing crosses projects**: children, `depends_on`, queues, spec runs and webhooks' specs all stay in one project. |
| D163 | Runners | (Plan 18.) Runners have an **optional project from their token**; none means **global**. Global runners claim any project's jobs, project runners only their own. Selectors still apply. |
| D164 | Access | (Plan 18.) A role binding's role and rights gain an **optional project glob**; unscoped grants mean every project. Lists show only readable projects. Per-project admins are deferred. |
| D165 | API | **Nested routes for names** (`/projects/{p}/job_specs/{name}`, `/hooks/{p}/{name}`); flat routes by id; flat lists cover every project and take `?project=`. **No default routes**: creates and name lookups are always nested, and `default` is `/projects/default/…`. |
| D166 | GUI | A **project selector** replaces the "metor-ci" label; URLs are **`/projects/{p}/…`**, with an **All projects** view for Home and Jobs. Runners, Access and Settings stay server-wide. Old name routes are gone; `/jobs/{id}` redirects. |
| D167 | CLI | **`--project`, then `$METOR_CI_PROJECT`** (set in every task), then config, then `default`. `project` commands. |
| D168 | Plan shape | **Plan 17** (namespacing) on the stacked branch `projects` off `metadata`; **isolation (D163, D164) split into plan 18**, built next. |

### Job page, rows and runs (plan 19)

| # | Decision | Choice |
|---|---|---|
| D172 | Plan split | The GUI backlog is **plan 19** (job page, rows, runs) on the branch `gui-polish`. Artifacts, test results, annotations and actions are **plan 20**. |
| D173 | Selection is the subject | Clicking a task or a job header in any family-graph box makes that job the page's **subject**: the header, Tasks and Timeline switch to it and the URL follows, while the page, graph and panel **stay mounted**. A task click also opens its log in the side panel. |
| D174 | Job list | A **left column listing the family** (root, indented children, dependencies) with state, duration and subtree progress, on **every tab**, resizable and collapsible. Selecting a row makes it the subject. The Tasks tab keeps its expanding rows for the subject's tasks. |
| D175 | Tabs | The job page's tabs become the standard **sliding switch** (`selector`), as on the run page. |
| D176 | Header | Line 1 is a **breadcrumb ending in the title** (`release #3 › #42 build`), then the state pill and a live, counted note ("Waiting on 3 child jobs"), with actions on the right. Line 2 is **one wrapping row of compact fields**. Parent, children and dependencies leave the header for the job list and graph. |
| D177 | Row arguments | List rows show **metadata pills, not arguments**, plus a short **arguments hash pill** that shows the full arguments on hover. The run page shows them in full. |
| D178 | Progress | **Root jobs store their subtree's task counts** in a server-owned payload field, `Job.subtree`, recomputed in every transaction that writes a job in the tree, with a version bump and event. Runs sum their root jobs, and the job page sums non-root subtrees from the family. Shown as a segmented bar. (Planned as a column read into `derived`; changed while building, so D36 stands.) |
| D179 | Run cancel | **`POST /job_specs/{ref}/runs/{n}/cancel`** cancels every non-terminal job of the run in one transaction (D51 forms, D118 cascade). It needs `cancel` on jobs, or the token of a job in the run. CLI `spec cancel`, and buttons on the run page and row menus. |
| D180 | Metadata card | One **shared metadata card** on spec, run, job and task views, listing **own and inherited entries** with a source tag. Closer keys hide inherited ones. Rich entries come first, then plain ones, with click to copy. |
| D181 | Row menus | Rows for jobs and runs get a **right-click menu and a hover `⋯`**, with Open, **Re-run / Re-run with latest**, **Cancel**, **Copy link** and **Copy id**. Home and jobs rows also show Re-run on hover. |
| D192 | One page for runs and jobs | The run page and the job page are **one page whose subject is the run or one of its jobs**. A job from a spec run holds **every job of the run**: the job list starts with the run's row, and selecting it shows the run's header with Graph and Jobs tabs. Switching subjects keeps the page, graph and job list mounted (D173). A job outside a run holds its family as before. URLs stay `/runs/…` and `/jobs/…`. |

### Job outputs (plan 20)

| # | Decision | Choice |
|---|---|---|
| D182 | Artifact object (replaces D23) | **`artifact` is an object type** owned by a job (and optionally a task), with kinds **file, test report, annotation and action**. Versioned, evented, watchable, filtered by job, task, kind and run, and deleted with its job. D23's placeholder field leaves `TaskState`, which is a wire change. |
| D183 | Storage | `[server.artifacts]` configures an **S3-compatible store; there is no filesystem store**. The server holds the credentials and **hands out presigned URLs**, so bytes go between clients and S3 directly. Postgres holds only the objects. |
| D184 | Upload | **Both** declared globs (`task(artifacts=[…], junit=[…])`, uploaded by the runner when the task ends, even on failure) and **`metor-ci artifact upload`** from inside a task with the job token. |
| D185 | Retention | Artifacts are deleted with their job, and their bytes **expire after `retention_days`** (default 30, 0 never). Expired artifacts stay listed. |
| D186 | Test reports | **The runner or CLI parses JUnit** and posts a test report. **Every case** is kept: counts in the object, the full case list as the report's blob in the store. |
| D187 | Annotations | **Markdown cards** (info, success, warning, error) set by `metor-ci annotate`, replaced by context, attached to the **job**. On the one run and job page (D192), a run shows every job's, a job its own, and a root job its family's too, labelled by job. |
| D188 | Actions | A task publishes a spec with **`metor-ci action add`**, checked like a spec. It is a **button, not a gate**: reusable for as long as its job exists. Running one creates **plain root jobs** with `trigger: action`, and no spec run. First drafted as "offers". |
| D189 | Action rights | **`run` on resource `artifact`, globbed by the action's label** (actions are artifacts, so no new resource kind), given to `admin` and `user` by default. Job tokens can't run actions. |
| D190 | GUI | The job page gains **Artifacts and Tests tabs**. Annotations are cards under the header, actions are header buttons beside Re-run, and task rows show file and test-count pills. With a **run** as the page's subject (D192) the tabs show every job's outputs, labelled by job; with a **job**, its own, with a toggle for its family. |
| D191 | Download links | **Every download goes through a short-lived presigned S3 GET**: `POST /artifacts/{id}/link` returns it, valid for minutes. The CLI and the browser both use it. |
| D202 | Uploads | **Presigned PUT.** Creating a file or test report declares its size and sha256; the server returns a PUT URL signed with both, so S3 rejects other bytes. `POST /artifacts/{id}/complete` HEADs the object and sets it `ready`. |
| D203 | No store configured | **Files and test reports are disabled** (`artifacts_disabled`), and the runner logs and skips declared globs. Annotations and actions still work. |
| D204 | Dev and test store | **MinIO from `nix develop`**, started by `just s3-up` like Postgres, and by CI's test task. |

### CLI contexts and private CAs (plan 21)

| # | Decision | Choice |
|---|---|---|
| D193 | What is trusted | Trust on first use saves the **top certificate the server presents** (its CA, or a self-signed certificate) and trusts it **alongside the OS store** for that context, hostnames still checked. A later mismatch is an error; `auth login` re-prompts showing both fingerprints. |
| D194 | One TLS setup | HTTP and websockets share **one rustls config**: rustls-platform-verifier plus the extra CAs. Watches stop using the bundled Mozilla roots. |
| D195 | Contexts | **Named contexts**, kubectl-style, under `[cli.contexts.NAME]`: `api_url`, `token` or `token_path`, `project`, and `ca_cert_pem` (inline, with `ca_fingerprint`) or `ca_cert` (a path). `[cli] context` is current; `--context` and `METOR_CI_CONTEXT` pick one. A context's token and CA go only to its own URL. |
| D196 | Tokens in the config | Tokens live **in the config file**, written 0600 with `toml_edit` to **whichever file is in use**; the CLI warns when a file holding a token is readable by others. |
| D197 | Login and contexts | `auth login` and `auth save-token` create or update `--context`, else the current context when no URL is given, else one **named after the URL's host**, and make it current. |
| D198 | Migration | Old `[cli]` keys and saved token files **migrate into a context named `default`** on first load, and the old keys and files are removed. |
| D199 | Context commands | `context list`, `use`, `show` and `remove` (`--sign-out`). |
| D200 | Scripted trust | `--ca-cert` / `METOR_CI_CA_CERT` name a PEM for one run; `--trust-ca sha256:…` accepts a matching CA without a prompt. |
| D201 | Runners | `[runner] ca_cert` or `ca_cert_pem`, passed to tasks as `METOR_CI_CA_CERT`. |

### Design system, responsive layout and page polish (plan 22)

| # | Decision | Choice |
|---|---|---|
| D205 | Plan shape | **Plan 22** on the branch `ui-polish`, **stacked on `job-outputs`**, from the 2026-12-06 UI audit. |
| D206 | Primitives | The shared pieces (**`Pill`, `PageHeader`, `selector` padding, `Table` minimum widths and scrolling, the `link` theme role**) go in **metor-gpui**, pinned by rev. |
| D207 | Colour roles | A theme **`link` role**: `text_primary`, underlined on hover. Orange means only **running, the primary action and the selected control**; the graph's focus ring becomes `text_secondary`. |
| D208 | Rows | List rows are **neutral**: the normal card background and border, with colour only in the status tile. |
| D209 | Pills | One `Pill` with **four variants**: `State(tone)`, `Meta`, `Count(tone)` and `Toggle`, replacing every pill helper and badge. |
| D210 | Status glyphs | **By density:** an icon tile in list and table rows, a State pill in page headers and the Tests table, a bare dot in graph nodes and Gantt rows. Never two at once. |
| D211 | Page header | One **`PageHeader`**: a title row (breadcrumb or title, State pill, actions, danger buttons for destructive ones), an optional meta row, an optional tabs row, fixed heights and a divider on every page. Access and Runner pages get titles. |
| D212 | Tabs | D175's **sliding switch on every page**, Access and Spec included, with equal segment padding and sideways scrolling when narrow. |
| D213 | Minimum width | Fully usable down to **360 px**. |
| D214 | Sidebar | **Auto-collapses to the icon rail below 1100 px, and to an overlay drawer behind a menu button below 700 px**; a manual collapse is remembered above those widths. |
| D215 | Narrow tables | Columns keep their **minimum widths and the table scrolls sideways**; nothing is dropped. |
| D216 | Allowed failures | A **muted, hatched "allowed" tone** and the text `1 failed (allowed)`. Allowed tasks count as done, so every count agrees. |
| D217 | `allowed` count | **`TaskCounts.allowed`**: tasks that failed or were cancelled with `allow_failure`, apart from `failed` and `cancelled`, `#[serde(default)]`. A deliberate wire change. |
| D218 | Running progress | Running tasks fill **their share with a pulse** (static without motion); only finished tasks fill solid. |
| D219 | Row text | Rows **drop the state word** and show the task summary only when it adds information; the header's test-count pill drops its second red border. |
| D220 | Typography | **Monospace stays**, as in metor-panel; prose is quieter (secondary colour, smaller, a maximum line length), and backticked commands render as code. |
| D221 | Re-run | **Only on finished jobs**; active jobs show Cancel. |
| D222 | Timeline axis | **Rounded offsets from the job's start**, the domain fitted to its span, the wall-clock start shown once. |
| D223 | Spec rows | The **last run's status tile, number and time**, the description, and a hover **Run…**; run rows get the status tile and progress bar. |
| D224 | `last_run` | Specs gain a server-derived **`last_run: { number, state, created_at }`**, updated with their runs and kept live by events. A deliberate wire change. |
| D225 | Theme picker | A **select with a swatch**, previewing as you move through it. |
| D226 | Run dialog | Name and description, no type words: **a sliding switch for a single choice, `Toggle` pills for a multi choice, the switch for booleans, a number field with steppers for integers**. *Single choices became dropdowns in plan 26.* |
| D227 | Filter popover | **Below its button with elevation**, states **grouped Active / Waiting / Finished** with group toggles, **Clear** and a primary Apply, and a count on the Filter button. |
| D228 | Project switcher | On server-wide pages it shows the **last project**. |
| D229 | Switch knob | Fixed in metor-gpui: **knob radius = track radius minus padding**. |
| D230 | Neutral fill | No third grey: neutral pills, inline code and tracks use the **control look**, `bg_elevated` fill with a `border_primary` border, radius 3. Inline code gets padded, rounded boxes. |
| D231 | Progress bar | A **bordered track**: 8 px, radius 3, `border_primary` border on the control fill, solid segments inside. |
| D232 | Tests pill | A **state-style pill in the worst tone**, worded failure first: "tests: 1 failed · 1 passed · 1 skipped". |
| D233 | Metadata section | **Git chips on one header line, everything else in one property list**: muted sentence-case labels, plain values, provenance in a muted trailing column. Args become rows. |

### Job identity tokens (plan 23)

| # | Decision | Choice |
|---|---|---|
| D234 | Plan shape | **Plan 23**, GUI included, on the branch `id-tokens` **stacked on `ui-polish`**. |
| D235 | Availability | **Every job may request OIDC ID tokens**, as on Buildkite; no project or job switch. Only job N's own token may mint for job N, and only while N is claimed, running or cancelling. |
| D236 | Delivery | **On demand:** `POST /api/v1/jobs/{id}/id_tokens {audience?, lifetime_secs?, task?}` with the job token; CLI `metor-ci oidc token`. No new env vars. |
| D237 | Signing | **RS256 with RSA-2048 key files** held by the server (`[server.oidc] key_path`), not root-delegated. `kid` is the JWK thumbprint; `previous_key_paths` stay in the JWKS for rotation. `auth keygen --oidc`. |
| D238 | Issuer | **`public_url`**, with `/.well-known/openid-configuration` and `/.well-known/jwks` served unauthenticated by the server. `metor-ci oidc jwks` exports the JWKS for providers that take an upload. |
| D239 | Lifetime | **300 s by default**; a request may ask for 60 s up to `max_lifetime_secs` (default 3600). |
| D240 | Claims | **Server-set provenance only, flat snake_case, each name with an `_id` twin:** project, job, parent and root, the root's trigger and `created_by`, spec, revision, run number, run trigger and args, and the runner with its scope. Absent claims are omitted. |
| D241 | Metadata | **Never a claim**, because a job can write its own. |
| D242 | Run args | A **`run_args`** object claim, beside **`run_trigger`**, which says whether a verified webhook or a user chose them. |
| D243 | Subject | Default **`project:<p>:spec:<s or none>:trigger:<kind>[:<name>]`**. A project may replace it with **`Project.id_token_sub`**, a list of claim keys joined as `key:value` (GitHub's `include_claim_keys`), set by admins. A wire change. |
| D244 | Audience | **One per token; default `{public_url}/projects/{p}`**, otherwise whatever the request names. |
| D245 | Audit | An **`id_tokens` table** (jti, job, self-reported task, audience, sub, times; never the token), deleted with the job, listed by `GET /jobs/{id}/id_tokens`, `job get` and the job page. |
| D246 | Runners | Tokens carry **`runner_name`, `runner_id` and `runner_scope`**; plan 18 stays separate and makes `project` scope real. |
| D247 | Deferred | **Log redaction, AWS session tags, a GCP credential file and an AWS `credential_process` helper.** |
| D248 | Private issuer | **`[server.oidc] issuer` overrides `public_url` as the issuer**, for servers the internet can't reach. `metor-ci oidc export` writes the discovery document and JWKS as static files to host there, such as S3. The default audience follows the issuer. Amends D238. |
| D249 | Surfaces | **One hierarchy, metor-panel's**: the page, sidebars and panes sit on `bg_secondary`; headers, the selected sidebar item and tab, and list rows and cards are raised to `bg_primary`; `selection_bg` for hover and open rows; controls and floating layers on `bg_elevated`; inputs and code inside cards sink back to `bg_secondary`. |
| D250 | Progress bar | **Borderless**: solid segments with the pill radius (3) at the ends, no track border. Amends D231. |

### Orthogonal edge routing (plan 24)

| # | Decision | Choice |
|---|---|---|
| D251 | Plan shape | **Plan 24, one milestone**, on metor branch **`sphw/graph-routing` stacked on `sphw/gpui-ui-polish`**, through a path dependency, with the rev bumped once pushed. |
| D252 | Style | **Orthogonal routing replaces the curves everywhere**, between boxes and inside them. |
| D253 | Algorithm | **Sander's layered orthogonal hyperedge routing**, as in ELK Layered: per-gap buses, tracks ordered by cycle breaking, gaps sized to fit. |
| D254 | Merge rule | **Complete groups only:** a bus joins sources S to targets T only when every S × T edge exists, so it never implies a false edge. Built by a greedy biclique cover. |
| D255 | Mixed styles | Edges merge **only with the same bundle key** (style); dashed and solid never share a bus. |
| D256 | Gap width | **Grows with tracks:** `max(48, 2 × margin + (slots − 1) × track_gap)`. |
| D257 | Track spacing | **8 px**. |
| D258 | Corners | **Adaptive, at most 6 px**: shrunk to half the shorter adjacent segment. |
| D259 | Ports | **Group boxes attach in their header row, nodes at their centre**, as `NodeSpec.port`, an offset from the top. |
| D260 | Small jogs | **Placement aligns ports**, then a **snap pass** straightens jogs under `2 × corner` where the move is free. |
| D261 | Long edges | Long edges from **one source with one bundle key share a lane** through skipped columns, and split in the gap before their target. |
| D262 | Track order | **Sander greedy:** pairwise crossing costs (a critical conflict costs 1000), Eades–Lin–Smyth cycle breaking, longest-path slots. |
| D263 | Track position | The block of tracks is **centred in its gap**. |
| D264 | Painting | Layout emits **deduplicated `Segment`s**, each painted once, so dashes stay in step. Rounding happens at paint time. |
| D265 | Focus | The focused node's edges' **full routes are painted on top** in `text_secondary`; the rest of a bus stays dim. |
| D266 | Junctions | **Rounded tees, no dots.** |
| D267 | Back edges | **Loop around** through a channel above or below, the side with **fewer crossings, below on ties**. |
| D268 | API | **`EdgeSpec { from, to, bundle }`**, **`NodeSpec.port`**, `Route` kept as an orthogonal corner polyline, plus **`segments`** and **`arrows`** on `Layout`. |
| D269 | Tests | **Random-graph invariants**: orthogonality, bends only in gaps, no box intrusions, track spacing, no false edges, no overlapping stubs, determinism. |
| D270 | Demo | **`example/jobs/wide-family.toml`**, a real family with fan-outs, fan-ins, a complete group, a near-complete group and column-skipping edges. |
| D271 | Merging (amends D254) | After a look in the browser: **fan-outs and fan-ins only**. A bus is one source's edges or one target's, never a complete group, so a trunk never has branches on both sides. |
| D272 | Crossings | **Gaps at crossings:** where two lines cross without joining, the vertical one breaks for a few pixels. Lines join only where an edge turns. |
| D273 | Tees (amends D266) | **Square T's**, no shoulders; only a line that turns gets a rounded corner. |
| D274 | Parent edges | The family graph draws parent→child **only for a child with no `depends_on` link in the family**; its dependencies already connect the others. |

### Publishing the Terraform provider (plan 25)

| # | Decision | Choice |
|---|---|---|
| D275 | Source | **This repository stays the source.** `metor-io/terraform-provider-mci` is a generated snapshot of `terraform-provider-mci/` plus the wire fixtures, one commit per export, never committed to by hand. |
| D276 | Name | **`mci`**: `registry.terraform.io/metor-io/mci`, resources `mci_*`, as the provider already serves. Permanent once published. |
| D277 | Signing | **GitHub Actions in the external repository** signs releases with GoReleaser; the GPG key is its Actions secret and never enters the cluster. The deployer holds only a deploy key for that repository. |
| D278 | License | **MIT OR Apache-2.0**, matching the workspace. |

### Gates and the stage builder (plan 26)

| # | Decision | Choice |
|---|---|---|
| D279 | Gates | A run pauses at a **gate: a kind of job that waits for a person without holding a runner**. The jobs its submission creates are its children, and its dependents wait for them. With no inputs it is an approval. |
| D280 | Authoring | Gates come from **specs (`gate(...)`) and the CLI** (`metor-ci gate create -f`, for scripts). Their forms and blocks are written in Starlark either way. |
| D281 | Plans | The stage builder makes an **arbitrary graph of stages**, not only a sequence. |
| D282 | Editors | **Canvas and list from the start**, as two views of one plan. Canvas layout is automatic; positions aren't stored. |
| D283 | Adding a block | It goes **after the selected stage, else after every end stage**. |
| D284 | Connections | They mean **order only**. Stages share data through artifacts. |
| D285 | Blocks | **Functions or saved specs, listed by the author on the gate.** Hardware choices are the author's fixed options. |
| D286 | Presets | **In code only for now**, in a form that leaves room for user-saved presets. |
| D287 | Who submits | **A right globbed by the gate's name**, given to `user` and `admin` by default. Job tokens can't submit. |
| D288 | Required or optional | **One setting.** A required gate is part of its run. An **optional** one is a root job outside it, linked by `depends_on`, and never affects the run. Declining is Cancel. |
| D289 | Timeout | Gates **wait forever unless the author sets a timeout**, which cancels them. |
| D290 | Re-run | The gate **asks again, prefilled** with the previous submission. |
| D291 | Follow-ons (replaces D188, D189) | **Optional gates replace actions**, which are removed. Running one again makes a new gate, prefilled. |
| D292 | A stage fails | **The stages after it are skipped**, as for any job. No per-stage setting; independent stages go side by side. |
| D293 | Status while paused | It **follows from D288**: GitHub shows pending for a required gate and ignores an optional one. |
| D294 | Queues | **Deferred.** The direction is to let queued jobs have `depends_on`, replacing D87. |
| D295 | Place in line | Before submitting, a **preview shows the jobs a submission or run would create and each one's place in line**, as an estimate. |
| D296 | Spec blocks | **Pinned to the spec's revision** when the gate is created. |
| D297 | Block rights | **Submitting a gate needs no `run` right on the specs its author offers** as blocks. |
| D298 | Submissions | **Final.** To change one, cancel and run the gate again, prefilled. |
| D299 | Approvals in ID tokens | A **required gate's jobs keep the run's claims**. Only an optional gate's token names the gate and who submitted it. |
| D300 | Inputs that depend on each other | **Immediate mode:** `def main(v = form(fields))`, where `fields(v)` takes the current values and returns the inputs to show. **The server reruns it** after every change. One function asks and another builds the jobs. |
| D301 | Where gates are edited | **In the run itself:** an open gate's box in the graph, and its row in the Jobs tab, hold the planned stages with buttons to add and submit. Settings are in a side panel. **There is no gate page.** |
| D302 | After submitting | The jobs appear **after the gate's box**, which shrinks to its header, not inside it. |

The type sketches and the transition table near the top of this file are superseded by D25–D60 wherever they conflict. That includes If-Match (now D33), the "job role" (now D30) and the cancel forms (now D51).

## Error code allocation (authoritative; plan 01 §3 holds the registry)

| Code(s) | Name | HTTP | Owner |
|---|---|---|---|
| 0 | unknown | 500 | 01 |
| 1001–1020, 1100–1108 | as in plan 01 §3 (create validation, transitions) | 422 (1106–1108: 403) | 01 |
| 2001 | unauthenticated | 401 | auth |
| 2002 | token_expired | 401 | auth |
| 2003 | token_scope_invalid | 401 | auth |
| 2004 | forbidden | 403 | auth |
| 2005 | token_malformed | — | auth |
| 2006 | key_file_invalid | — | auth |
| 2007 | mint_invalid | — | auth |
| 2008 | key_exists | — | auth |
| 3001 | bad_request | 400 | 02 |
| 3002 | if_match_mismatch | 400 | 02 |
| 3003 | filter_not_watchable | 400 | 02 |
| 3004 | not_found | 404 | 02 |
| 3005 | version_conflict | 409 | 02 |
| 3006 | already_exists | 409 | 02 |
| 3007 | job_not_terminal | 409 | 02 |
| 3008 | job_has_dependents | 409 | 02 |
| 3009 | runner_busy | 409 | 02 |
| 3010 | log_seq_conflict | 409 | 02 |
| 3011 | log_seq_not_increasing | 400 | 02 |
| 3012 | task_terminal | 409 | 02 |
| 3013 | resync_required | 410 | 02 |
| 3014 | payload_too_large | 413 | 02 |
| 3015 | precondition_required | 428 | 02 |
| 3020 | migration_failed | — | 03 |
| 3021 | bind_failed | — | 03 |
| 3090 | internal | 500 | 02 |
| 3091 | unavailable | 503 | 02 |
| 3095 | db_wrong_object_type | 500 | 01 |
| 3096 | db_corrupt_payload | 500 | 01 |
| 3097 | db_bad_event_op | 500 | 01 |
| 4001 | executor_prepare_failed | — | 05 |
| 4002 | task_spawn_failed | — | 05 |
| 4003 | task_wait_failed | — | 05 |
| 4004 | runner_name_live_elsewhere | — | 05 |
| 4005 | runner_object_deleted | — | 05 |
| 4006 | unexpected_transition_rejected | — | 05 |
| 4007 | work_dir_unusable | — | 05 |
| 4008 | recovery_failed | — | 05 |
| 4009 | job_token_mint_failed | — | 05 |
| 5001–5010 | client_connect, client_timeout, client_http, client_ws_closed, client_unexpected_response, client_decode, client_invalid_url, client_missing_env, client_aborted, client_unknown_code | — | 02 (client) |
| 5101–5104 | usage, job_file_parse, job_file_format, bad_selector | — | 04 |
| 5105–5109 | bad_kv, edit_aborted, wait_timeout, interrupted, io | — | 04 |
| 5201–5205 | config_not_found, config_parse, config_block_missing, token_file_unreadable, config_invalid | — | 04 (used by 03 and 05) |
| 1021–1026 | unknown_queue, queue_with_depends_on, bad_concurrency, template_syntax, webhook_parent, bad_header_name | 422 | 09 |
| 1109 | queue_edit_not_allowed | 403 | 09 |
| 1110 | server_owned_field | 422 | 09 |
| 2009 | webhook_signature_invalid | 401 | 09 |
| 2010 | webhook_secret_missing | 401 | 09 |
| 3016 | queue_busy | 409 | 09 |
| 3017 | webhook_render_failed | 422 | 09 |
| 1027–1029 | bad_right, bad_subject, bad_provider | 422 | 10 |
| 1030 | depends_on_ancestor | 422 | 11 |
| 1031–1033 | spec_invalid, bad_args, bad_spec_output | 422 | 14 |
| 2011 | delegation_invalid | — / 401 | 10 |
| 2012 | grant_exceeds_delegation | 401 | 10 |
| 2013 | session_revoked | 401 | 10 |
| 2014 | login_failed | 401 | 10 |
| 2015 | login_no_access | 403 | 10 |
| 3018 | provider_in_use | 409 | 10 |
| 3019 | provider_secret_missing | 409 | 10 |
| 3022 | provider_unreachable | 502 | 10 |
| 3023–3024 | spec_failed, spec_limit | 422 | 14 |
| 5110–5111 | login_timeout, browser_open_failed | — | 10 |

The numbering is compacted, with no unissued gaps, because `codes.lock` doesn't exist yet. The CLI exit code for 50xx client errors is 6. A job found locally to be non-terminal raises 3007.
