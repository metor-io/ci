# Plan 02: API contract (`metor-ci-types::api`) and typed client (`metor-ci-client`)

Builds on [00-overview.md](00-overview.md), including decisions D25–D60, which win over
earlier rows. It uses plan 01's domain types (`Spec`, `Object<T>`, `Job`, `Task`, `TaskKey`,
`JobState`/`JobStateKind`, `TaskState`/`TaskStateKind`, `JobFailure`, `TaskFailure`, `Runner`,
`RunnerSelector`, `Event<T>`, `LogStream`, `ValidationError`/`Violation`) without redefining them.

This plan owns **everything on the wire**: paths, bodies, query strings, headers, status codes,
error bodies, and WebSocket frames. Plans 03 (server), 04 (CLI) and 05 (runner) consume it.
After step 3 of §10 the contract is frozen. From then on, any change needs a fixture diff in the
same PR.

---

## 1. Crate layout

`crates/metor-ci-types/src/api/` holds these files:
- `resource.rs` (`Resource`, `Ref`)
- `routes.rs` and `headers.rs`
- `error.rs` (`ApiError`)
- `list.rs` (paging, filters, `comma_list`)
- `write.rs` (`Create*`, `Put<T>`)
- `watch.rs`, `logs.rs`, `info.rs`
- `fixtures.rs` (behind the `fixtures` feature)

Fixtures live in `tests/fixtures/api/`, and the client is `crates/metor-ci-client/`.

The `api` module depends only on serde, serde_json, chrono, thiserror and the crate's own
`codes` registry. It pulls in no http, reqwest, axum or biscuit crates, so it stays wasm-safe
(D12, D29). There is **no fake server crate** (D42).

## 2. Shared conventions

| Concern | Contract |
|---|---|
| Base path | `/api/v1`. Every path below is relative to it. |
| Content type | `application/json; charset=utf-8`. Request bodies are capped at 4 MiB and log appends at 1 MiB (413 `payload_too_large`). |
| Auth | `Authorization: Bearer <biscuit>`, where the value is `Biscuit::to_base64()` output (URL-safe base64). The same header is sent on WebSocket upgrades. Roles are `admin`, `runner` (bound by `runner("name")`) and `user` (D30). A job token is a runner token with an extra `check if job_scope(N)` block (D30/D31). Plan 03 / `metor-ci-auth` own verification. |
| Timestamps / IDs | RFC 3339 UTC (`Z`); IDs are JSON i64. **On write, every transition timestamp and `last_seen` may be omitted. Any value sent is overwritten with server time (D28).** |
| Unknown fields | Clients ignore unknown response fields. `Create*` and `AppendLogs` bodies use `deny_unknown_fields`, so a typo like `env` instead of `env_vars` fails with 400. PUT bodies ignore unknown fields, because `flatten` rules out `deny_unknown_fields`. |
| `derived` | Every `Object<T>` response carries a `derived` block (D36), computed on read. It is **ignored on write and never persisted**. |
| ETag | Single-object responses set `ETag: "<version>"`. A touch (D35) changes `last_seen`/`updated_at` without changing the version, so the ETag is a concurrency token, not a content hash. |
| Success codes | POST → 201 + `Location: /api/v1/{type}/{id}` + `Object<T>`. GET/PUT → 200 + `Object<T>`. DELETE → 204. |
| List high-water | List responses carry `as_of` in the body and mirror it in the `X-Metor-Seq` header (§6). |

### 2.1 Expected version on PUT (D33) and the PUT body

The body `version` is canonical and required. `If-Match: "<version>"` is optional (quotes
optional) and must match it. The server answers as follows:

| Condition | Response |
|---|---|
| No `version` in the body | 428 `precondition_required` |
| `If-Match` ≠ body version, `If-Match: *`, or a weak ETag | 400 `if_match_mismatch` |
| Stale version | 409 `version_conflict` with the current object |
| Body `id` ≠ path id | 400 `bad_request` |

The typed client sends both the body `version` and a matching `If-Match`. PUT bodies are
decoded leniently, so `curl` users don't need to echo the whole envelope:

```rust
#[derive(Serialize, Deserialize)] #[serde(bound = "")]
pub struct Put<T: Spec> {
    #[serde(default)] pub id: Option<T::Id>,
    #[serde(default)] pub name: Option<String>,   // if present must equal the stored name
    #[serde(default)] pub version: Option<i64>,   // None → 428
    #[serde(flatten)]  pub spec: T,               // created_at/updated_at/derived are ignored
}
```
A test checks that every `Object<T>` fixture parses as a `Put<T>`.

## 3. Resources, refs, routes

```rust
pub trait Resource: Spec {                                     // plan 01's Spec: TYPE, Id, Derived
    const PATH: &'static str;                                  // "jobs" | "runners"
    type Create: Serialize + DeserializeOwned + Debug + Clone + Send + Sync;
    type Filter: Serialize + DeserializeOwned + Debug + Clone + Default + Send + Sync;
    fn check_watch_filter(_: &Self::Filter) -> Result<(), ApiError> { Ok(()) } // → filter_not_watchable
}
pub trait NameAddressable: Resource {}                         // Runner only (D19)
impl Resource for Job    { const PATH = "jobs";    type Create = CreateJob;    type Filter = JobFilter; }
impl Resource for Runner { const PATH = "runners"; type Create = CreateRunner; type Filter = RunnerFilter; }
pub enum Ref<R: Resource> { Id(R::Id), Name(String) }          // From<R::Id>; From<&str>/From<String> only if NameAddressable
                                                               // Display: id decimal | name percent-encoded
// routes.rs — axum 0.8 templates relative to PREFIX, plus concrete builders for the client
pub const PREFIX: &str = "/api/v1";
pub const INFO: &str = "/info";
pub const LOGS: &str = "/jobs/{id}/tasks/{key}/logs";
pub const LOGS_WATCH: &str = "/jobs/{id}/tasks/{key}/logs/watch";
pub fn collection<R: Resource>() -> String;     pub fn collection_watch<R: Resource>() -> String; // "/jobs", "/jobs/watch"
pub fn item<R: Resource>() -> String;           pub fn item_watch<R: Resource>() -> String;       // "/jobs/{id}", "/jobs/{id}/watch"
pub fn item_path<R: Resource>(r: &Ref<R>) -> String;   pub fn item_watch_path<R: Resource>(r: &Ref<R>) -> String;
pub fn logs_path(job: JobId, key: &TaskKey) -> String; pub fn logs_watch_path(job: JobId, key: &TaskKey) -> String;
// headers.rs
pub const X_METOR_SEQ: &str = "x-metor-seq";
pub fn etag(version: i64) -> String;          pub fn parse_if_match(v: &str) -> Result<i64, ApiError>;
```
A segment made only of digits is an id. Anything else is a name, and only `NameAddressable`
types accept names (on `/jobs` a name gives 404). Runner names may not be all digits (D34).

| Method | Path | Request → Response |
|---|---|---|
| GET | `/info` | → `ServerInfo` |
| GET / POST | `/{type}` | `?PageParams&Filter` → `ListResponse<Object<T>>` / `T::Create` → 201 `Object<T>` |
| GET / PUT / DELETE | `/{type}/{ref}` | → `Object<T>` / `Put<T>` → `Object<T>` / `?version=` → 204 |
| GET (WS) | `/{type}/watch`, `/{type}/{ref}/watch` | `?WatchParams[&Filter]` → `WatchFrame<T>` frames |
| POST / GET | `/jobs/{id}/tasks/{key}/logs` | `AppendLogs` → `AppendLogsResponse` / `?LogQuery` → `LogPage` |
| GET (WS) | `/jobs/{id}/tasks/{key}/logs/watch` | `?after` → `LogFrame` frames |

Query strings **never use `#[serde(flatten)]`**, because it breaks serde_urlencoded's number
parsing. The client chains `.query(&page).query(&filter)`, and the server uses one `Query<_>`
extractor per struct.

**`/info` (D36):**
```rust
pub struct ServerInfo { pub api_version: u32, pub server_version: String, pub runner_stale_after_secs: u64,
                        pub event_retention_hours: u64, pub now: DateTime<Utc>, pub caller: CallerInfo /* whoami */ }
#[serde(tag = "role", rename_all = "snake_case")]
pub enum CallerInfo { Admin, User, Runner { name: String, runner_id: Option<RunnerId> /* None until registered */, job_scope: Option<JobId> } }
```

## 4. Errors (D47)

Every error uses plan 01's registry `metor_ci_types::codes` (§3 there): `Code` (with `as_str()`,
`name()`, `http_status()`, `help()`, `parse()`, `info() -> Option<&'static CodeInfo>`). Numbers follow
the overview's allocation table. The wire body:

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("[{code}] {message}")]
pub struct ApiError {
    #[serde(rename = "code")] pub raw_code: String,      // always the wire value, e.g. "MCI-3005"
    #[serde(skip)] pub code: Code,                        // Code::parse(&raw_code), Unknown if not in this build
    pub name: String,                                     // "version_conflict"
    pub message: String,                                  // human text; not stable
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub details: serde_json::Value,
}
impl ApiError {
    pub fn new(code: Code, msg: impl Into<String>) -> Self;    // code = code.as_str(), name = code.name()
    pub fn with_details(self, d: impl Serialize) -> Self;
    pub fn info(&self) -> Option<&'static CodeInfo>;          // self.code().info()
    pub fn http_status(&self) -> u16;                          // self.code().http_status() (Unknown → 500)
    pub fn details_as<D: DeserializeOwned>(&self) -> Option<D>;
    pub fn from_validation(e: &ValidationError) -> Self;       // see below
}
```

**Unknown codes (newer server):** `raw_code` always keeps the wire string, and `code` is
`Code::Unknown` when this build doesn't know it. Deserialization fills `code` from `raw_code`. The
client diagnostic's `code()` returns `raw_code`, and the message includes the wire `name`, so the CLI
still prints e.g. `MCI-3016 some_new_error` instead of `MCI-0000`.

**Validation (1xxx, plan 01):** `from_validation` sets the top-level `code`/`name` to the
**first** violation's registry code, for example `MCI-1004 task_cycle`. The HTTP status comes
from that entry: 422 for invalid input, 403 for not-owner or role entries.
`details.violations` lists every violation as `{path, code, name, message}` (`path` is a JSON
pointer). Plan 01's `Violation` has no `name`, so `from_validation` builds this JSON itself, using
`v.code.name()`.

**2xxx/3xxx entries used on the wire** (numbers per the overview allocation table):

| Code | name | HTTP | When | `details` |
|---|---|---|---|---|
| MCI-2001 | `unauthenticated` | 401 | missing or unparseable token, bad signature | — |
| MCI-2002 | `token_expired` | 401 | TTL check failed (D32) | — |
| MCI-2003 | `token_scope_invalid` | 401 | job token whose job is terminal or not owned by its runner (D31) | — |
| MCI-2004 | `forbidden` | 403 | role or right missing for (type, op) | `{required}` optional |
| MCI-3001 | `bad_request` | 400 | malformed JSON or query, unknown field in `Create*`/`AppendLogs`, body id ≠ path id | `{reason}` |
| MCI-3002 | `if_match_mismatch` | 400 | `If-Match` ≠ body version, `*`, or weak ETag | — |
| MCI-3003 | `filter_not_watchable` | 400 | e.g. `online` on a runner watch | `{field}` |
| MCI-3004 | `not_found` | 404 | unknown id, name or task key; name on `/jobs` | — |
| MCI-3005 | `version_conflict` | 409 | stale PUT/DELETE version | `{expected, current: Object<T>}` |
| MCI-3006 | `already_exists` | 409 | `(type, name)` taken | `{id}` |
| MCI-3007 | `job_not_terminal` | 409 | DELETE of a non-terminal job | `{state}` |
| MCI-3008 | `job_has_dependents` | 409 | DELETE while non-terminal jobs depend on it (D44.2) | `{ids}` |
| MCI-3009 | `runner_busy` | 409 | runner DELETE while it owns active jobs (D44.1) | `{ids}` |
| MCI-3010 | `log_seq_conflict` | 409 | re-sent seq with different content (D41) | `{seq}` |
| MCI-3011 | `log_seq_not_increasing` | 400 | seqs within one request not strictly increasing | `{seq}` |
| MCI-3012 | `task_terminal` | 409 | log append after the task is terminal (D41) | `{state}` |
| MCI-3013 | `resync_required` | 410 | watch `since` < watermark (D44.10) | `{oldest_seq}` |
| MCI-3014 | `payload_too_large` | 413 | over the body cap | `{limit_bytes}` |
| MCI-3015 | `precondition_required` | 428 | PUT without body `version` (D33) | — |
| MCI-3090 | `internal` | 500 | bug or DB error (sanitized) | — |
| MCI-3091 | `unavailable` | 503 | DB down or shutting down | — |

```json
{ "code": "MCI-1004", "name": "task_cycle", "message": "tasks form a cycle: build → test → build",
  "details": { "violations": [ { "path": "/tasks/0/depends_on/0", "code": "MCI-1004", "name": "task_cycle",
                                 "message": "tasks form a cycle: build → test → build" } ] } }
```
Elsewhere this plan refers to errors by `name`, for example "409 `version_conflict`".

## 5. Per-object semantics

### 5.1 Job

**Create** — `POST /jobs`
```rust
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(deny_unknown_fields)]
pub struct CreateJob {
    #[serde(default)] pub name: Option<String>,             // default constant "job" (D59); ≤ 256 chars
    pub tasks: Vec<CreateTask>,                             // 1..=500 (D44.3, D59)
    #[serde(default)] pub depends_on: Vec<JobId>,
    #[serde(default)] pub parent: Option<JobId>,
    #[serde(default)] pub runner_selector: RunnerSelector,  // default {"kind":"all","selectors":[]}
    #[serde(default)] pub allow_failure: bool,
    #[serde(default)] pub queue: Option<QueueId>,           // must be null (queues deferred) → 422
    #[serde(default)] pub state: Option<JobState>,          // if present must be `pending`
}
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(deny_unknown_fields)]
pub struct CreateTask {
    pub id: TaskKey,
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub env_vars: BTreeMap<String, String>,
    pub cmds: Vec<String>,
    #[serde(default)] pub depends_on: Vec<TaskKey>,
    #[serde(default)] pub timeout_secs: Option<u64>,
    #[serde(default)] pub allow_failure: bool,
    #[serde(default)] pub state: Option<TaskState>,          // if present must be `pending`
}
```
```rust
impl CreateJob {
    /// Server defaults applied: name → "job", every task state → Pending, job state → Pending
    /// (the server then recomputes blocked/pending/skipped). Returns (name, spec) for plan 01.
    pub fn into_parts(self) -> (String, Job);
}
impl CreateTask { pub fn into_task(self) -> Task; }
```
Server order (D59): (1) if the caller holds a job token for job N and `parent` is omitted, set
`parent = N`; (2) `into_parts()`; (3) plan 01 create validation, which rejects a `parent` other
than N with 403 (D31); (4) assign id/version and compute the initial state. Creation is **not idempotent** (D44.4), so a retried POST
creates a duplicate.

```json
// POST /api/v1/jobs
{ "name": "ci",
  "tasks": [ { "id": "checkout", "cmds": ["git clone https://x/y.git ."] },
             { "id": "test", "cmds": ["cargo test"], "depends_on": ["checkout"], "timeout_secs": 1800 } ],
  "runner_selector": { "kind": "contains", "key": "tags", "value": "gpu" } }
// 201  Location: /api/v1/jobs/42  ETag: "1031"
// → full Object<Job> (fixture objects/job_pending.json), every task pending, plus "derived": {"task_counts": {…}}
```

**Get** `GET /jobs/{id}` (no name lookup, D19). **Update** `PUT /jobs/{id}` with a `Put<Job>`:
1. Version check (§2.1).
2. Plan 01's `validate_job_update(old, new, actor)`. It rejects changes to immutable fields (the
   whole spec except `state` and `tasks[*].state`), and it rejects any job or task transition the
   actor may not make (D2/D17/D18/D27). The result is 422 or 403 with `violations`. One PUT may
   carry several task transitions plus a job transition, for example the claim → running PUT that
   also starts the first tasks.
3. Server effects run in the same transaction: timestamp stamping (D28), skip cascade, job result
   derivation, dependent unblock, and abandon finalization (D27). The response is the object
   *after* those effects.
4. A no-op PUT returns 200 with the current object. It writes no version bump and no event.

Transitions at a glance (plan 01 is authoritative):

| Actor | Allowed via PUT |
|---|---|
| owning runner | job `pending→claimed{runner_id=self}`, `claimed→running`; task `pending→running`, `running→succeeded/failed/cancelled`, `pending→cancelled` (job cancelling), **`pending→failed{runner_error}`** (D27); **abandon** job `claimed/running/cancelling→failed{runner_lost}` (D27, server finalizes tasks) |
| user / admin / job token (own job N or its children) | job `blocked/pending→cancelled`, `claimed/running→cancelling{runner_id}` |
| server only | everything else (`blocked→pending/skipped`, terminal derivation, reaper) |

Cancel (D51): PUT `cancelled` for `blocked`/`pending` jobs. PUT `cancelling{runner_id}` for claimed or running jobs. `jobs().cancel()` (§9) picks the right form.

```json
// Claim: PUT /api/v1/jobs/42   If-Match: "1031"   (rest of the object unchanged; timestamps omitted, D28)
{ "id": 42, "version": 1031, "tasks": ["…"], "state": { "state": "claimed", "runner_id": 7 } }
// 200  ETag: "1044"   "state": {"state":"claimed","runner_id":7,"claimed_at":"2026-11-26T22:00:01Z"}
// Lost race → 409 {"code":"MCI-3005","name":"version_conflict","message":"job 42 is at version 1040",
//                  "details":{"expected":1031,"current":{"id":42,"version":1040,"…":"…"}}}
```

**Delete** — `DELETE /jobs/{id}[?version=N]` (or with `If-Match`). The job must be terminal
(409 `job_not_terminal`), and no non-terminal job may depend on it (409 `job_has_dependents`,
D44.2). Its log chunks are deleted in the same transaction, and a `delete` event is written.

**Filters:**
```rust
#[derive(Default, Serialize, Deserialize, Clone, Debug)]   // every field: #[serde(default, skip_serializing_if = "Option::is_none")]
pub struct JobFilter { #[serde(with = "comma_list::option")] pub state: Option<Vec<JobStateKind>>, // ?state=pending,blocked
    pub parent: Option<JobId>, pub runner_id: Option<RunnerId> /* owner */, pub name: Option<String> /* exact */ }
```
All of these fields work on watch. `state` and `runner_id` match the old **or** new state (D26).

### 5.2 Runner

**Create = registration** — `POST /runners` (D34)
```rust
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(deny_unknown_fields)]
pub struct CreateRunner { pub name: String, #[serde(default)] pub metadata: BTreeMap<String, serde_json::Value> }
```
The server stamps `last_seen`. If the name is taken it returns 409 `already_exists{id}`. A runner
token may only create and update the runner named in its `runner("name")` fact.
`register()` (§8) does GET by name → 404 → POST (on a 409 race, GET again), or exists →
`retry_on_conflict` that **replaces** `metadata` with the runner's freshly detected values. The
runner owns its metadata.

```json
// POST /api/v1/runners
{ "name": "gpu-box-1", "metadata": { "os": "linux", "arch": "x86_64", "core_count": 32, "tags": ["gpu", "x86"] } }
// 201 → Object<Runner> with "last_seen" stamped and "derived": {"online": true} (fixture objects/runner.json)
```

**Get** by id or name. **Update** `PUT /runners/{ref}` with a `Put<Runner>`. `metadata` is mutable, `name` is
immutable (422), and `last_seen` is always restamped. **Touch** (D35): if nothing but
`last_seen` differs, the version is still CAS-checked, but on success only
`last_seen`/`updated_at` change. The **version stays the same** and no event is written. The
response carries the unchanged version, so a heartbeat loop can PUT the cached object
indefinitely without a GET.

**Delete** — **admin only** (D57; others get 403 `forbidden`). It returns 409 `runner_busy` (with
`ids`) while the runner owns a claimed/running/cancelling job (D44.1).

**Filters:** `RunnerFilter { name: Option<String> /* exact */, online: Option<bool> }`. `online`
is **list-only**: a watch with it set gets 400, because touches emit no events.

## 6. Lists and pagination

```rust
#[derive(Default, Serialize, Deserialize, Clone, Debug)]
pub struct PageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub limit: Option<u32>,   // default 100, clamp 1000
    #[serde(default, skip_serializing_if = "Option::is_none")] pub after: Option<i64>,   // exclusive id cursor
    #[serde(default, skip_serializing_if = "Option::is_none")] pub order: Option<Order>, // default desc (D44.5)
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)] #[serde(rename_all = "snake_case")]
pub enum Order { Asc, #[default] Desc }

#[derive(Serialize, Deserialize, Debug)] #[serde(bound = "T: Serialize + DeserializeOwned")]
pub struct ListResponse<T> {
    pub items: Vec<T>,
    pub next_after: Option<i64>,   // pass as `after`; null = last page
    pub as_of: i64,                // event high-water at read time; also header X-Metor-Seq
}
```
`after` follows `order`: under `desc`, the next page has `id < after`. Use `as_of` as the watch
`since` for a gap-free list then watch. For **collection** watches, never derive `since` from
object versions. For a **single-object** watch (`/{type}/{ref}/watch`), `since = obj.version` is
valid, because D35 keeps `version` equal to the seq of that object's last event.
```

## 7. Watch protocol (WebSocket)

`GET /{type}/watch?since=<seq>&<filter>` or `GET /{type}/{ref}/watch?since=<seq>`, sent with the
`Authorization` header. Errors known before the upgrade come back as plain HTTP with an
`ApiError` body: 400, 401, 403, 404, and **410 `resync_required`**.

```rust
#[derive(Default, Serialize, Deserialize)]
pub struct WatchParams { #[serde(default, skip_serializing_if = "Option::is_none")] pub since: Option<i64> }

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case", bound = "")]
pub enum WatchFrame<T: Spec> {
    /// Once, after replaying the backlog (events with seq > since). `seq` = cursor reached.
    CaughtUp { seq: i64 },
    Event { event: Event<T> },
    /// Every 15 s; `seq` = hub head. Clients advance their resume cursor to it.
    Heartbeat { seq: i64 },
    /// `since` is older than the watermark. Server closes with code 4410 after sending.
    ResyncRequired { oldest_seq: i64 },
    /// Fatal; server closes (1008 for auth/scope, 1011 for internal).
    Error { error: ApiError },
}
```

Guarantees that both sides rely on:
1. **Ordered and gap-free (D25).** Seqs strictly increase per connection, and every committed
   matching event with `seq > since` is delivered exactly once. The xid8 horizon holds back
   later seqs while an earlier transaction is still in flight, so a cursor taken from `as_of`,
   `CaughtUp`, `Heartbeat` or the last `Event` is always safe to resume from. Skipped seq
   numbers (rollbacks) are not lost events.
2. Without `since`, the watch is live from the hub head and `CaughtUp` arrives immediately.
3. **Filters (D26)** match on the old **or** the new state/runner_id (`prev_state`). Deletes
   are matched against the previous state, and item watches always see their own delete.
4. Touches (D35) produce no frames. `derived` is computed when the frame is serialized.
5. **Resync (D44.10):** if `since < pruned_through`, the server sends 410 or the frame, with
   `oldest_seq = pruned_through + 1`.
6. The client sends no application frames. If it hears nothing for 45 s, it reconnects.

```json
{"type":"caught_up","seq":1050}
{"type":"event","event":{"op":"update","seq":1051,"object":{"id":42,"version":1051,"...":"..."}}}
{"type":"event","event":{"op":"delete","seq":1060,"id":40}}
{"type":"heartbeat","seq":1077}
{"type":"resync_required","oldest_seq":2200}
```

## 8. Logs (D6, D41)

```rust
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(deny_unknown_fields)]
pub struct LogChunkIn { pub seq: i32, pub stream: LogStream, pub data: String } // data ≤ 64 KiB, UTF-8, no NUL
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(deny_unknown_fields)]
pub struct AppendLogs { pub chunks: Vec<LogChunkIn> }                           // 1..=256, ≤ 1 MiB
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppendLogsResponse { pub accepted_through: i32 }                     // highest stored seq

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LogChunk { pub seq: i32, pub stream: LogStream, pub data: String, pub created_at: DateTime<Utc> }
#[derive(Default, Serialize, Deserialize)]
pub struct LogQuery { pub after: Option<i32>, pub limit: Option<u32> }          // default 1000, clamp 5000
#[derive(Serialize, Deserialize, Debug)]
pub struct LogPage { pub chunks: Vec<LogChunk>, pub next_after: Option<i32>, pub complete: bool }

#[derive(Serialize, Deserialize, Debug)] #[serde(tag = "type", rename_all = "snake_case")]
pub enum LogFrame {
    Chunk(LogChunk),                  // {"type":"chunk","seq":3,"stream":"stdout","data":"…","created_at":"…"}
    Heartbeat,                        // every 15 s while idle
    Eof { last_seq: Option<i32> },    // task terminal and everything sent; server closes 1000
    Error { error: ApiError },
}
```
Append rules:
- Only the owning runner may append (403 otherwise), and the task key must exist (404).
- `seq` must strictly increase per (job, task) and within each request (400 if a request isn't
  increasing). Gaps are allowed.
- A seq ≤ the stored max that has identical stream and data is a no-op (idempotent retry). With
  different content it gets 409 `log_seq_conflict`.
- **Appends after the task is terminal are rejected** (D41) with 409 `task_terminal`. The runner
  must therefore flush before its final task-state PUT.
- Logs live until their job is deleted.

Read: `?after=N` returns `seq > N` in ascending order. `next_after` is the last returned seq
whenever chunks came back and the page isn't complete; otherwise it is null. `complete = true`
once the task is terminal and nothing remains after this page. Tail: `…/logs/watch?after=N` replays the backlog as `Chunk`
frames, streams new ones, and sends `Eof` when the task becomes terminal (immediately after the
backlog if it already is).

```json
// POST /api/v1/jobs/42/tasks/test/logs
{ "chunks": [ { "seq": 0, "stream": "system", "data": "$ cargo test\n" }, { "seq": 1, "stream": "stdout", "data": "running 12 tests\n" } ] }
// 200 { "accepted_through": 1 }
```

## 9. `metor-ci-client`

**Dependencies:**
- `reqwest 0.13` with `json` and `query`. rustls is the default in 0.13, and `query` is now opt-in.
- `tokio-tungstenite 0.30` with `rustls-tls-webpki-roots` (confirm the feature name at
  implementation time).
- `tokio`, `futures-util`, `async-stream`, `url`, `thiserror 2`, `miette`, `tracing`, `rand`.
- Dev: `wiremock 0.6`. It serves canned fixture responses and is not a fake server (D42).

`Client::new` installs the default rustls `CryptoProvider` once, so the first WS connect can't
panic.

```rust
#[derive(Clone)] pub struct Client { inner: Arc<Inner> }  // http, base …/api/v1/, token
impl Client {
    pub fn new(base_url: impl AsRef<str>, token: impl Into<String>) -> Result<Self>;
    pub fn builder(base_url: impl AsRef<str>) -> ClientBuilder; // .token .timeout .user_agent .http_client
    pub fn from_env() -> Result<Self>;    // METOR_CI_API_URL, METOR_CI_TOKEN (job scope travels in the token, D30)
    pub fn jobs(&self) -> Api<Job>;  pub fn runners(&self) -> Api<Runner>;  pub fn api<R: Resource>(&self) -> Api<R>;
    pub fn logs(&self, job: JobId, task: TaskKey) -> LogsApi;
    pub async fn info(&self) -> Result<ServerInfo>;
}
impl<R: Resource> Api<R> {
    pub async fn list(&self, filter: &R::Filter, page: &PageParams) -> Result<ListResponse<Object<R>>>;
    pub fn list_all(&self, filter: R::Filter, order: Order) -> impl Stream<Item = Result<Object<R>>> + Send;
    pub async fn get(&self, r: impl Into<Ref<R>>) -> Result<Object<R>>;
    pub async fn create(&self, body: &R::Create) -> Result<Object<R>>;
    pub async fn update(&self, obj: &Object<R>) -> Result<Object<R>>;       // body version + If-Match
    pub async fn delete(&self, r: impl Into<Ref<R>>) -> Result<()>;
    pub async fn delete_if(&self, obj: &Object<R>) -> Result<()>;           // ?version=
    pub async fn retry_on_conflict<F>(&self, r: impl Into<Ref<R>>, f: F) -> Result<Object<R>>
        where F: FnMut(&mut Object<R>) -> Result<Mutate>;
    pub async fn retry_on_conflict_from<F>(&self, current: Object<R>, f: F) -> Result<Object<R>>
        where F: FnMut(&mut Object<R>) -> Result<Mutate>;
    pub fn watch(&self, filter: R::Filter, since: Option<i64>) -> WatchStream<R>;
    pub fn watch_one(&self, r: impl Into<Ref<R>>, since: Option<i64>) -> WatchStream<R>;
    pub fn list_watch(&self, filter: R::Filter) -> impl Stream<Item = Result<ListWatchEvent<R>>> + Send;
}
impl Api<Job> { pub async fn cancel(&self, id: JobId) -> Result<Object<Job>>; }   // D51, see below
impl Api<Runner> {
    pub async fn register(&self, name: &str, metadata: BTreeMap<String, Value>) -> Result<Object<Runner>>;
    pub async fn touch(&self, me: &Object<Runner>) -> Result<Object<Runner>>; // PUT cached obj; on 409 adopt `current`, retry once
}
pub enum Mutate { Write, Skip }
pub enum ListWatchEvent<R: Spec> { Snapshot { items: Vec<Object<R>>, as_of: i64 }, Event(Event<R>) }
impl LogsApi {
    pub async fn append(&self, chunks: &[LogChunkIn]) -> Result<AppendLogsResponse>;
    pub async fn read(&self, q: &LogQuery) -> Result<LogPage>;
    pub fn tail(&self, after: Option<i32>) -> impl Stream<Item = Result<LogChunk>> + Send; // ends at Eof; resumes from last seq
}
```

**`retry_on_conflict`:**
1. Start from `current`, or GET the object.
2. Call `f(&mut obj)`. On `Skip`, return the object. On `Write`, PUT it.
3. On 409 `version_conflict`, take `details.current` (or GET if it doesn't decode) and go back
   to step 2.

It tries at most 10 times, with full-jitter backoff (5 ms base, ×2 each time, 500 ms cap). Any
other error is returned immediately. `f` must be a pure function of the object it is given, and
may return `Err(Error::Aborted(..))` to stop. This exists because concurrent task updates on
the same job conflict on its version.

**`jobs().cancel(id)` (D51)** runs inside `retry_on_conflict`:

| Current state | Action |
|---|---|
| `blocked` / `pending` | PUT `cancelled` |
| `claimed` / `running` | PUT `cancelling{runner_id}`, with the job's current runner |
| `cancelling` / terminal | `Skip` |

**`WatchStream<R>`** is a `Stream<Item = Result<Event<R>>>`, and `seq()` returns its cursor.
- The cursor advances on every `Event`, `CaughtUp` and `Heartbeat`.
- On close, error or 45 s of silence it reconnects with `since = cursor`, backing off from
  250 ms to 30 s with jitter. The backoff resets on `CaughtUp`.
- Only events are yielded to the caller.
- 400, 401, 403 and 404 are terminal: they are yielded once and the stream ends. A 410 or a
  `resync_required` frame becomes `Error::ResyncRequired`, also terminal.
- Transient failures reconnect, with a `tracing` warning.

**`list_watch`** runs `list_all` and yields a `Snapshot` carrying the first page's `as_of`. It
then calls `watch(since = as_of)`, and on `ResyncRequired` starts over with a fresh list.

```rust
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A server error. The miette code, help and severity come from the registry entry for
    /// `error.code`, so the CLI renders remote and local errors identically (D47).
    #[error("{}", error.message)] Api { status: u16, error: ApiError },
    #[error("watch cursor {since:?} older than retention (oldest {oldest_seq})")] ResyncRequired { since: Option<i64>, oldest_seq: i64 },
    #[error("cannot reach server: {0}")] Connect(#[source] reqwest::Error),
    #[error("request timed out")] Timeout(#[source] reqwest::Error),
    #[error("http: {0}")] Http(#[source] reqwest::Error),
    #[error("websocket closed: {0}")] WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("unexpected response ({status}): {body}")] Unexpected { status: u16, body: String },
    #[error("cannot decode server response: {0}")] Decode(#[from] serde_json::Error),
    #[error("invalid url: {0}")] Url(#[from] url::ParseError),
    #[error("missing environment variable {0}")] MissingEnv(&'static str),
    #[error("aborted: {0}")] Aborted(String),
}
// D53: Diagnostic via plan 01's macro, never derive(Diagnostic).
coded_diagnostic!(Error, |e| match e {
    Error::Api { error, .. } => error.code(),            // remote code → identical CLI rendering (Unknown → client_unknown_code help)
    Error::ResyncRequired { .. } => Code::ResyncRequired, Error::Connect(_) => Code::ClientConnect,
    Error::Timeout(_) => Code::ClientTimeout, Error::Http(_) => Code::ClientHttp, Error::WebSocket(_) => Code::ClientWsClosed,
    Error::Unexpected { .. } => Code::ClientUnexpectedResponse, Error::Decode(_) => Code::ClientDecode,
    Error::Url(_) => Code::ClientInvalidUrl, Error::MissingEnv(_) => Code::ClientMissingEnv, Error::Aborted(_) => Code::ClientAborted,
});
impl Error { pub fn is(&self, c: Code) -> bool;   // `Coded::code()` comes from the macro
             pub fn is_conflict(&self) -> bool; pub fn is_not_found(&self) -> bool; pub fn is_transient(&self) -> bool; }
pub type Result<T, E = Error> = std::result::Result<T, E>;
```

**Client codes** (5001–5010 per the allocation table; the CLI maps them to exit code 6):

| Code | name (variant) | Code | name (variant) |
|---|---|---|---|
| MCI-5001 | `client_connect` (`Connect`: DNS, refused, TLS) | MCI-5006 | `client_decode` (`Decode`) |
| MCI-5002 | `client_timeout` (`Timeout`) | MCI-5007 | `client_invalid_url` (`Url`) |
| MCI-5003 | `client_http` (`Http`, other reqwest errors) | MCI-5008 | `client_missing_env` (`MissingEnv`) |
| MCI-5004 | `client_ws_closed` (`WebSocket`, abnormal close) | MCI-5009 | `client_aborted` (`Aborted`, from a retry closure) |
| MCI-5005 | `client_unexpected_response` (`Unexpected`, e.g. a non-JSON proxy page) | MCI-5010 | `client_unknown_code` (help text for a remote code this build doesn't know) |

Plain CRUD calls are never retried automatically, because job creation isn't idempotent.

## 10. Contract tests

**Golden fixtures** (`crates/metor-ci-types/tests/fixtures/api/`): `objects/` (job_pending, job_running,
job_failed_runner_error, job_cancelling, runner), `write/` (create_job_min/full, create_runner,
put_job_claim_minimal), `errors/` (one per §4 code + a validation error), `list/`, `watch/`, `logs/`.

`tests/api_fixtures.rs` checks three things:
- Every fixture round-trips with `serde_json::Value` equality.
- Every `Object<T>` fixture parses as a `Put<T>`.
- Every §4 and §9 code exists in the registry with the listed status.

The `fixtures` feature exports them as `include_str!` consts.

**Exchange scenarios** (`exchanges/NN-name.json`) are ordered
`{request:{method,path,headers?,body?}, response:{status,headers?,body}}` steps. A ~100-line
matcher supports `"$any"`, `"$i64"`, `"$timestamp"`, `"$capture:x"` and `"$ref:x"`.

| # | Scenario | # | Scenario |
|---|---|---|---|
| 1 | create → get | 7 | duplicate runner name 409 |
| 2 | claim race: 200, then 409 with `current` | 8 | touch keeps the version |
| 3 | immutable-field 422 | 9 | delete blocked by non-terminal state or by dependents |
| 4 | illegal task transition 422 | 10 | log retry, log conflict, `task_terminal` |
| 5 | `pending→failed{runner_error}` → job failed | 11 | paging with `order` and `as_of` |
| 6 | abandon → `failed{runner_lost}` | 12 | PUT without version → 428 |

**Who runs what:**
- **Before plan 03 lands:** client unit tests use wiremock with the fixtures to check request
  shape, decoding and miette codes. A ~50-line in-test tokio-tungstenite listener plays
  scripted frames to check reconnect and resume (no lost or duplicated seq), 410 →
  re-snapshot, and `Eof`.
- **After plan 03 lands:** plan 03 runs every scenario against its `Router` in
  `#[sqlx::test]`. The client's `tests/e2e.rs` (gated on `DATABASE_URL`) adds two tests:
  - 8 concurrent `retry_on_conflict` writers on distinct tasks of one job all land.
  - A watch survives 5 forced disconnects and still delivers contiguously.

## 11. Implementation steps

1. `api` types, once plan 01's types and registry land.
2. Fixtures, `api_fixtures.rs`, wasm32 build check.
3. Matcher and the 12 scenarios. **Contract freeze: plans 03, 04 and 05 unblock here.**
4. Client core, including the request helper, `info()` and the `Diagnostic` impl.
5. CRUD, `cancel`, `register`, `touch`.
6. `retry_on_conflict`.
7. Watch and `list_watch`.
8. Logs.
9. Unit tests and rustdoc.
10. After plan 03: e2e tests.

## 12. Acceptance criteria

- `cargo tree -p metor-ci-types -e normal` shows no reqwest, axum, http, hyper or biscuit, and the wasm32 build passes.
- The fixture round-trip tests pass, and every §4 and §9 code is registered.
- A test shows the same failure rendering an identical `MCI-NNNN` code and help through miette,
  whether plan 01's validators raise it locally or the server returns it.
- Unit tests pass without a server. After plan 03, the scenarios and e2e tests pass. Clippy is clean.

## Cross-plan notes

- **Plan 01:**
  - Register the §4 and §9 codes as in the allocation table (3001–3015, 3090–3091, 5001–5010).
  - Add `Spec::Derived` + `Object<T>.derived` (`#[serde(default)]`): `RunnerDerived { online }`,
    and a proposed `JobDerived { task_counts }`.
  - Transition timestamps and `last_seen` must deserialize when absent (D28).
  - Forbid the runner name `watch` (D60).
  - `JobStateKind` needs `FromStr`/`Display`.
- **Plan 03:**
  - Build every error with `ApiError::new(Code, ..)`, taking the status from the registry.
  - Frames: `caught_up`, and one `chunk` per log frame. Heartbeat every 15 s.
  - Return `as_of` in the body plus `X-Metor-Seq`.
  - Lists default to desc, limit 100, clamped to 1000.
  - Put `current` in `version_conflict` details.
  - Add `caller` to `/info`.
  - PUT without a body `version` → 428.
  - Fill `parent` from the job token before create validation (D59). Runner DELETE is admin-only (D57).
- **Plan 04:**
  - Use `CreateJob`, `jobs().cancel()` (D51), `info().caller`, `derived.online` and `LogFrame::Eof`.
  - The client `Error` already implements miette's `Diagnostic`.
  - Test with wiremock and the fixtures until plan 03 lands.
- **Plan 05:**
  - Use `register()`, `touch()` (the version is stable) and `list_watch(state=pending)`. Jobs
    leaving `pending` arrive as updates (D26).
  - Use `retry_on_conflict_from` for task transitions.
  - Flush logs before the terminal PUT.

## Issues found in 00-overview.md (still open)

1. **Stale type sketches.** The overview's sketches are still round-1: no `derived`,
   `Cancelling` shows `Option`, and `Event::Delete` uses `id: i64`.
2. **Byte-exact logs.** `log_chunks.data text` can't hold non-UTF-8 or NUL bytes, so the runner
   converts lossily. A later move to `bytea` + base64 is a wire change.
3. **Version skew on full-replace PUT.** Old clients silently reset future *mutable* fields.
   Such fields need "absent = keep" semantics, or a later PATCH.
4. **Browser WebSocket auth.** Browsers can't send `Authorization` on a WebSocket upgrade.
   Deferred to the GUI.

## Resolved decisions

Q1 → D33. Q2 → D34. Q3 → D44.1. Q4 → D42 (no fake). Q5 → D26. Q6 → D44.4. Q7 → D44.5. Q8 → D36. Q9 → D41. Errors follow D47 and D53, and cancel follows D51. Review amendments D52–D60 are applied.

## Open questions for the user

None. Small choices made without asking: `current` in conflict details, `caller` in `/info`, and
wiremock.
