# Plan 05 — Initial runner (`metor-ci-runner`, `metor-ci runner start`)

**Depends on:**
- 01: types and pure functions (`RunnerSelector::matches`, task DAG helpers).
- 02: `metor-ci-client` (CRUD, gap-free watch streams with resume, log append, `retry_on_conflict`, `register()`).
- 03: the server and `metor-ci-auth` (transition validation, derived job state, skip cascade, reaper, abandon,
  `attenuate_for_job`).

Source of truth: [`00-overview.md`](00-overview.md). D25–D51 supersede the earlier rows. Decision IDs (D#)
refer to it. All runner questions are resolved.

---

## 1. Goals and non-goals

**Goals**: one shared **control loop** (registration, heartbeat, acquisition, claiming, in-job DAG
scheduling, state reporting, logs, cancellation, timeouts, restart recovery) that later VM, k8s and
container runners reuse unchanged (D37); one **`LocalExecutor`** (D11: a fresh work dir per job, each task
run as `bash -eo pipefail` in its own process group); and correct use of the CRUD-only API (D2, D33), with
one actor serializing all PUTs for a job.

**Non-goals (first pass)**: artifacts (D23), queues and webhooks, cgroup/namespace isolation, caching,
more than one executor per process, and a `run_job` executor override (D37).

---

## 2. Architecture

`Runner<E: Executor>`: `register()` → `RunnerHandle{id, name, metadata, version}`, then four tasks:
**Heartbeat** (CAS touch, D35), **Acquirer** (pending list + watch → candidates → jitter → claim),
**OwnJobs watcher** (`?runner_id=me` → actors), **Supervisor** (job slots, `JoinSet<JobActor>`, drain or
abort). Each claimed job gets one **JobActor**, the sole writer of that job. It holds a `JobSync`
(serialized PUTs), the pure `Scheduler`, N `TaskDriver`s (spawn, timeout, kill → LogShipper) and an
`E::Env`.

### 2.1 Control loop vs. executor boundary (D37)

| Concern | Owner |
|---|---|
| Registration, metadata merge, heartbeat | control loop |
| Watching, selector matching, capacity, claiming | control loop |
| Task DAG scheduling within a job | control loop |
| Task state PUTs, conflict handling, re-reading the job after the cascade | control loop |
| Env assembly, job token minting | control loop (the executor may rewrite `METOR_CI_API_URL`) |
| Timeout deadlines and cancellation decisions | control loop |
| Log chunking, seq assignment, shipping, flushing | control loop |
| Preparing and tearing down the job environment | executor |
| Running one task script with an env and a cwd, streaming bytes | executor |
| Delivering a signal to "everything that task started" | executor |
| Executor-specific metadata and startup cleanup of leftovers | executor |

### 2.2 Executor traits (`executor/mod.rs`)

The runner is generic over `E: Executor`, which avoids `dyn` and async-trait. It uses native `async fn`
in traits, with `Send` bounds through `trait_variant::make`. The binary picks the concrete type with
`match cfg.executor { Local => ... }`.

```rust
pub trait Executor: Send + Sync + 'static {
    type Env: JobEnv;
    fn kind(&self) -> &'static str;                                  // metadata["executor"]
    fn detect_metadata(&self) -> BTreeMap<String, serde_json::Value>;
    /// Once at startup, before claiming: kill/clean leftovers of a previous process.
    async fn recover(&self) -> Result<RecoveryReport, ExecError>;
    /// Create the per-job environment. Must not touch the API.
    async fn prepare(&self, job: &JobContext) -> Result<Self::Env, ExecError>;
}

pub trait JobEnv: Send + Sync + 'static {
    type Task: TaskHandle;
    fn workdir(&self) -> &str;                                       // METOR_CI_WORKDIR as tasks see it
    fn task_api_url(&self, runner_api_url: &Url) -> Url { runner_api_url.clone() }
    /// Start one task; output pushed into `spec.output` (bounded ⇒ backpressure).
    async fn spawn(&self, spec: TaskSpec) -> Result<Self::Task, ExecError>;
    async fn cleanup(self, keep: bool) -> Result<(), ExecError>;
}

pub trait TaskHandle: Send + 'static {
    /// Cancel-safe; resolves once the root process exited, the group was killed (D39) and output closed.
    async fn wait(&mut self) -> Result<ExitOutcome, ExecError>;
    async fn signal(&self, sig: StopSignal) -> Result<(), ExecError>;   // whole task tree
}

pub struct JobContext { pub job_id: JobId, pub name: String, pub task_keys: Vec<TaskKey> }
pub struct TaskSpec {
    pub key: TaskKey,
    pub script: String,                       // cmds.join("\n")
    pub env: BTreeMap<String, String>,        // complete env; executor adds nothing (§5.3)
    pub output: mpsc::Sender<OutputChunk>,    // bounded
}
pub struct OutputChunk { pub stream: Stream /* Stdout|Stderr */, pub bytes: Bytes }
pub enum ExitOutcome { Exited(i32), Signaled(i32) }
pub enum StopSignal { Terminate, Kill }       // SIGTERM / SIGKILL for local
```

---

## 3. Startup and registration

### 3.1 Sequence (`registration.rs`)

```
start(cfg):
  token  = read(cfg.token_path)              (METOR_CI_TOKEN env overrides, per overview config rules)
  client = metor_ci_client::Client::builder(&cfg.api_url).token(token).build()?
  info   = client.info()  (with backoff 1s→30s, forever, until the API answers)          // D36
           warn if heartbeat_secs > info.runner_stale_after_secs / 3
  executor.recover()                          // §7.1
  meta   = merge(detect_common(), executor.detect_metadata(), cfg.metadata)              // §3.2
  match client.runners().get(cfg.name) { Ok(o) => duplicate_guard(o), Err(e) if e.is_not_found() => {}, Err(e) => return Err(e) }  // §3.3
  obj    = client.runners().register(&cfg.name, meta)                                  // D34: POST, on 409 GET → PUT
  handle = RunnerHandle{ id: obj.id, name, metadata: obj.metadata, version: obj.version }
  recover_orphans(handle)                     // §7.2, before the Acquirer starts
  spawn Heartbeat, OwnJobsWatcher, Acquirer, Supervisor
```
Runner names may not be all digits (D34). Config validation rejects such names before any request goes out.

### 3.2 Metadata detection and merge (`metadata.rs`)

The detected keys must match plan 01's well-known list:

| key | value | source |
|---|---|---|
| `os` | `"linux"` / `"macos"` | `std::env::consts::OS` |
| `arch` | `"x86_64"` / `"aarch64"` | `std::env::consts::ARCH` |
| `core_count` | number | `std::thread::available_parallelism()` |
| `memory` | number, **bytes** | `/proc/meminfo` MemTotal on linux, `sysctl hw.memsize` on macOS |
| `hostname` | string | `gethostname` |
| `runner_version` | string | `env!("CARGO_PKG_VERSION")` |
| `executor` | string | `Executor::kind()` |

Merge precedence, from lowest to highest: common detected → executor detected → `[runner.metadata]`.
Precedence works **per top-level key with no deep merge**, so `tags = [...]` replaces rather than
appends. To drop a detected key, list it in `metadata_omit = ["hostname"]`. The runner is authoritative
(D34): every start replaces `metadata` wholesale. Metadata never changes after startup.

### 3.3 Duplicate-instance guard (D48)

If an existing object's `last_seen` is within `2 × heartbeat_secs` of the server time (`info.now`, D55),
another live process may own the name, or this may be our own process that crashed a moment ago. The
runner waits `2 × heartbeat_secs` and GETs again. If `last_seen` moved, it exits with
`MCI-4004 runner "<name>" is live elsewhere`. If not, it proceeds. Without the guard,
orphan recovery (§7.2) would abandon jobs that belong to a live twin. `--takeover` skips the wait.

---

## 4. Heartbeat and job acquisition

### 4.1 Heartbeat (`heartbeat.rs`, D35)

```
every heartbeat_secs (tokio interval, MissedTickBehavior::Delay):
  match client.runners().touch(&cached):   // body version = cached.version; last_seen stamped by the server (D28)
    Ok(o)        → cached = o            // success: version unchanged, no event
    Err(409)     → (touch already adopted `current` and retried once) cached = GET id; warn!("runner object modified externally")
                   // the merged metadata is not re-asserted; the next restart does that
    Err(404)     → fatal "runner object deleted" → shutdown(abort)   // never re-create: jobs reference the old id
    Err(net/5xx) → warn; next tick retries; metric consecutive_failures
```
The body is identical to the stored object, so the server treats the PUT as a touch. Because a
successful touch leaves `version` alone, the cached version stays valid indefinitely, and a GET happens
only after an external edit. The `derived` block (`online`) is ignored on write (D36), so the client may
send whatever it read.

### 4.2 Candidates (`acquire.rs`)

```rust
struct Candidates { by_id: BTreeMap<JobId, Object<Job>> }   // BTreeMap ⇒ oldest id first (ids follow creation order)
```
- **Initial**: page through `GET /jobs?state=pending&order=asc`, insert jobs where
  `runner_selector.matches(&handle.metadata)`, and keep the seq the list response reports, for the
  watch's `since`.
- **Watch**: `client.jobs().watch(filter{state: pending}, since)`. Delivery is gap-free and in seq order
  (D25), and the client resumes on reconnect. Because the filter matches the old *or* the new state (D26),
  the runner also sees jobs **leave** pending.
  - `Create` or `Update` with a pending, matching object: upsert it.
  - Any other `Update`, or a `Delete`: remove it.
  - `ResyncRequired` (watermark passed, D44(10)): clear and re-list.
- Selector mismatches are logged at `debug`, once per job id.

### 4.3 Claim loop (D9, D44(8))

```
loop:
  wait until supervisor.free_slots() > 0 ∧ !candidates.is_empty() ∧ !draining
  (id, obj) = candidates.first()
  sleep(rand(0..=claim_jitter_ms))                     // 0–200 ms
  if candidates.get(id).version != obj.version { continue }
  body = obj with state = Claimed{ runner_id: me }      // claimed_at omitted, server stamps (D28)
  match client.jobs().update(&body):      // body version = obj.version (D33)
    Ok(o)     → candidates.remove(id); supervisor.start_job(o)
    Err(409)  → candidates.remove(id)    // lost the race; the watch re-inserts it if it's still pending
    Err(422|404) → candidates.remove(id); warn on 422
    Err(net)  → backoff; keep it
```
Claimed jobs count against `max_concurrent_jobs` immediately.

### 4.4 Own-jobs watcher

`client.jobs().watch(filter{runner_id: me}, since)` routes each event to `JobActor[id].events`, a
channel that keeps only the newest version. The filter covers `Claimed`, `Running` and
`Cancelling{runner_id}` (D46). D26 means the runner also gets the final terminal event, when the job
leaves the filter. Events for unknown ids are ignored.

---

## 5. In-job execution

### 5.1 JobActor state machine (`job/mod.rs`)

```
 claim ok   ┌──────────┐ PUT job→running ┌─────────┐ all tasks terminal ┌──────────┐
 ─────────► │ Claimed  │ ──────────────► │ Running │ ─(server derives)─► │ Finished │
            └──────────┘                 └─────────┘                    └──────────┘
               │ prepare() fails ⇒ roots pending→failed{runner_error} (D27) ─────▲
               │ sees Cancelling ──────────┐                                     │
               ▼                           ▼                                     │
            ┌──────────────────────────────────┐ all local tasks gone,           │
            │ Cancelling (local): kill tasks,  │ pending→cancelled ──────────────┘
            │ no new starts                    │
            └──────────────────────────────────┘
 any state: server shows terminal (reaped/derived) ⇒ kill local tasks, cleanup, exit
 abort (second signal / shutdown timeout) ⇒ kill, abandon → failed{runner_lost} (D27, D40)
```

```rust
async fn run(mut self) -> JobOutcome {
    self.sync.mutate(|j| { j.state.require(Claimed)?; j.state = Running{runner_id}; Ok(()) }).await?;
    let env = match executor.prepare(&ctx).await {
        Ok(e) => e,
        Err(e) => return self.fail_setup(e).await,   // §7.3
    };
    loop {
        self.schedule(&env).await;                   // §5.2
        if self.job.is_terminal() { break; }         // derived by the server from our last PUT
        tokio::select! {
            Some(obj) = self.events.recv()            => self.observe(obj),   // a newer version wins
            Some((key, res)) = self.tasks.join_next() => self.finish_task(key, res).await,
            _ = self.next_deadline()                  => self.on_deadline().await,   // timeout or grace
            _ = self.shutdown.aborted()               => return self.abandon().await,
        }
        if self.job.state.is_cancelling() && !self.cancelling { self.begin_cancel().await; }  // §6.1
    }
    env.cleanup(retention.keep(&self.job.state)).await.log_err();
    outcome
}
```

Job PUT before `prepare`: that order keeps a slow prepare (e.g. a VM boot) visible as `running`, and it
satisfies the task-transition precondition, which is assumed to be job `running` (Cross-plan note 2).

### 5.2 Scheduling (`job/schedule.rs`, pure, unit tested)

```rust
/// Prefer plan 01's DAG helper (`Job::ready_tasks`) if it exists.
fn ready(job: &Job, local: &HashSet<TaskKey>) -> Vec<TaskKey>    // task declaration order
  = tasks where state == Pending ∧ key ∉ local ∧ ∀ dep: Succeeded ∨ (Failed ∧ dep.allow_failure)
  ; [] unless job.state == Running
fn cancellable(job: &Job) -> (running: Vec<TaskKey>, pending: Vec<TaskKey>)
fn map_result(killed_for: Option<KillReason>, res: Result<ExitOutcome, ExecError>) -> TaskState
```

`schedule()`:
1. `keys = ready(&self.job, &self.local)`, truncated if `max_concurrent_tasks` is set. If nothing is
   ready, return.
2. **One PUT for the whole batch**: `sync.mutate(|j| for k in keys: if ready(j).contains(k) { k → Running })`.
   The closure re-checks against the fresh object on every 409 retry. A task the server skipped in the
   meantime, or every task once the job is cancelling, drops out. If nothing is left, no PUT goes out.
3. From the PUT **response** (the authoritative post-cascade object), spawn exactly the keys this
   mutation moved to `Running`. `mutate` returns that list. No spawn happens without a successful PUT.
4. A spawn error is handled like a finished task with `Failed{runner_error{code: "MCI-4002", message}}`.

`finish_task(key, res)`:
1. **`shipper[key].flush().await`, with no timeout** (D40, D41). The terminal PUT must follow the last
   accepted chunk, so if the API is down the job waits here (§7.4).
2. `map_result`, taking the first rule that matches:
   - timeout kill → `Failed{timeout}`
   - cancel kill → `Cancelled`
   - exec error → `Failed{runner_error}`
   - `Exited(0)` → `Succeeded{artifacts: []}`
   - `Exited(c)` → `Failed{exit_code{c}}`
   - `Signaled(s)` → `Failed{signal{s}}`
   - `finished_at` is omitted (D28).
3. `sync.mutate(|j| { j.task(key).require(Running)?; set })`. Results that finish close together are
   coalesced into one PUT. The response may show dependents `Skipped` or the job terminal (D17), and the
   loop picks up both through `self.job = response`.
4. allow_failure needs no runner logic, because `ready()` already treats an allow-failed dependency as
   satisfied.

### 5.3 Task environment (`env.rs`, D38)

Layers, where later layers win:
1. **The runner's full process environment**, minus secrets: every `METOR_CI_*` variable (this covers
   `METOR_CI_TOKEN`, `METOR_CI_CONFIG` and `METOR_CI_API_URL`; the needed ones are re-injected in layer 4),
   plus every name in `env_strip` (default `[]`, for operator secrets such as cloud keys).
2. `[runner.env]`.
3. `task.env_vars`.
4. **Injected last.** Plan 01 rejects `METOR_CI_*` keys in task `env_vars` at create time, so nothing can
   collide with these. `CI` is still set last and wins.
   - `CI=true`
   - `METOR_CI=true`
   - `METOR_CI_API_URL=env.task_api_url(cfg.task_api_url.unwrap_or(api_url))`
   - `METOR_CI_JOB_ID`, `METOR_CI_TASK_KEY`, `METOR_CI_RUNNER_NAME`
   - `METOR_CI_WORKDIR=env.workdir()`
   - `METOR_CI_TOKEN=<job token>`

**Job token (`token.rs`, D30, D31)**: `metor_ci_auth::attenuate_for_job(&runner_token_b64, job_id, now)` (plan 03 §9).
It returns `Result<String, AuthError>`, and a failure is handled as `MCI-4009` (§7.7). It appends a block with `check if job_scope(N)` plus a 24h time check. It is minted once per
job and shared by all of the job's tasks. The runner holds no datalog of its own. Powers come from the
server: create jobs with `parent == N`, read anything, cancel N or its direct children. The token stops
working as soon as N is terminal.

### 5.4 JobSync: serialized writes (`job/sync.rs`)

- The actor owns `job: Object<Job>`, the newest object seen across PUT responses and watch events,
  ordered by `version`.
- `mutate(f)` is the **only** write path for a job. There is at most one PUT in flight. Queued closures
  are applied in order to the freshest object, so several mutations go out in one PUT (coalescing).
- It wraps plan 02's `jobs().retry_on_conflict_from(current, f)`, where `f: FnMut(&mut Object<Job>) ->
  Result<Mutate>`. Each queued mutation reports whether it still applies. One that doesn't (the task was
  skipped, the job was reaped) is dropped. The combined closure returns `Mutate::Write` if any mutation
  applied and `Mutate::Skip` otherwise, so no PUT goes out when nothing applied. Timestamps are left as read. The server overwrites changed states (D28), and
  `derived` is ignored (D36).
- 409s come only from other writers: a user cancelling, the reaper, or an admin. The cascade runs inside
  *our* transaction.
- 422 means a rejected transition, i.e. a bug or a terminal state. The runner GETs, logs `MCI-4006` at `error`, and
  adopts the server's object. If the job is terminal, it kills its tasks and exits.
- Network/5xx: jittered exponential backoff from 250 ms to 30 s, unbounded, while the actor lives.

### 5.5 Local executor (`executor/local.rs`)

```
{work_dir}/jobs/{job_id}/                      ← workspace: cwd + METOR_CI_WORKDIR (created empty, so `git clone .` works)
{work_dir}/meta/{job_id}/scripts/{task_key}.sh
{work_dir}/meta/{job_id}/pids/{task_key}.pgid  ← crash recovery (§7.1)
```

**`spawn(spec)`**: write the script (mode 0700) and run `Command::new(cfg.bash_path)` with
`["--noprofile","--norc","-eo","pipefail", script]`, `.current_dir(ws)`, `.env_clear().envs(spec.env)`,
stdin `/dev/null`, piped stdout/stderr and `.process_group(0)` (pgid == pid). On Linux, `pre_exec` sets
`PR_SET_PDEATHSIG=SIGKILL`. Then write the pgid file. Two reader tasks read up to 64 KiB each and
`send().await` into `spec.output`; a full channel blocks the reader, which is the backpressure.

**`wait()`** (D39): wait for bash to exit, `killpg(pgid, SIGKILL)` so stray children can't hold the pipes
open, drain the readers (bounded at 5 s), and delete the pgid file.

**`signal`**: `nix::sys::signal::killpg(pgid, SIGTERM|SIGKILL)`. ESRCH counts as success.

**`cleanup(keep)`**: the workspace is removed unless `keep`. `meta/{id}` is always removed.

**Retention** (D44(7)): the workspace is kept when the job ends anything other than `succeeded`.
`max_kept_work_dirs = 10`. At startup and after each job, the oldest kept dirs (by mtime) beyond the cap
are deleted.

### 5.6 Log shipping (`logs.rs`, D6, D40, D41)

There is one `TaskLog` per running task: `sink` (an mpsc channel with capacity 64) feeds a `Chunker`,
which feeds a `Shipper`.

- **Chunker**: emits `LogChunk{seq, stream, data}` when the buffer reaches `log_chunk_max_bytes` (64 KiB),
  after `log_flush_ms` (250 ms) since the first byte, or when the stream closes. It cuts at the **last
  `\n`**. An incomplete trailing code point is held back, `from_utf8_lossy` is applied, and **then** the 64 KiB cap is enforced on the resulting `String` (lossy replacement can grow it), splitting at a char boundary.
- **seq**: an `i32` per (job, task) from 0, **shared by stdout, stderr and system**. Assigned at chunk
  creation and never reused; it strictly increases (D41), and chunks are sent in seq order.
- **System lines**: task started (with the script echo), `exited with code N after T`, timeout and cancel
  notices, `log upload lagging`, and runner errors with their `MCI-4xxx`
  code.
- **Shipper**: a FIFO of unacked chunks, POSTed up to 256 chunks or 1 MiB per request. On network/5xx it
  re-sends the identical chunks (a no-op on the server, D41) with backoff from 250 ms to 10 s. A 409
  (same seq, different content) is a runner bug: log it at `error` (the server returns `MCI-3010 log_seq_conflict`) and drop that chunk. A
  rejection because the task is terminal (`MCI-3012`) can only follow a reap: drop the rest and let the actor's
  terminal handling take over.
- **Backpressure** (D40): unacked plus pending bytes are capped at 16 MiB per task
  (`log_buffer_max_bytes`). At the cap the chunker stops pulling, the readers block, the pipe fills, and
  the task's writes block. Nothing is dropped.

`flush()` closes the input and waits until the queue is empty.

---

## 6. Cancellation and timeouts

### 6.1 Cancel (job enters `Cancelling{runner_id: me}`, D18, D46)

```
begin_cancel():
  self.cancelling = true                                         // ready() now returns []
  sync.mutate(|j| for t in pending(j): t → Cancelled)            // pending→cancelled allowed while cancelling
  for t in local running: t.killed_for = Cancel; signal(Terminate); system log
  arm grace deadline now + kill_grace_secs (10)
on grace deadline: signal(Kill) to every task still running
```
`map_result` gives `Cancelled` for `killed_for = Cancel`, whatever the exit status turns out to be. Once
the last task is terminal, the server derives the job result. If a cancel arrives while the job is still
`Claimed` (prepare in progress), the actor tears down the env after prepare returns, and every task
becomes cancelled.

### 6.2 Timeout (D18)

Each spawned task with `timeout_secs` gets `deadline = spawn_instant + timeout` in a
`BTreeMap<Instant, TaskKey>`. On expiry it sets `killed_for = Timeout`, sends Terminate, arms the grace
deadline, and then sends Kill. The result is `Failed{timeout}`. A cancel during a timeout grace period
does not override `Timeout`.

---

## 7. Failure, restart and shutdown

### 7.1 Executor recovery (local, at startup)

For each `meta/*/pids/*.pgid`, the runner first checks that `/proc/<pgid>/environ` contains
`METOR_CI_JOB_ID=<id>`, because pgids get recycled. Then it runs `killpg(pgid, SIGKILL)` (ESRCH is
fine), removes `meta/*`, and applies the retention GC.

### 7.2 Orphaned jobs (D27)

The runner lists `GET /jobs?runner_id=me`, filtered locally to `claimed|running|cancelling`. For each
job it PUTs `state = Failed{reason: runner_lost}` (abandon), using `retry_on_conflict`, and the server
finalizes the non-terminal tasks. A `cancelling` job is abandoned the same way. That path is simpler
than cancelling each task, and either way the job is over. If the restart happened within the stale
window the reaper would never fire, so this step is required. The Acquirer starts only after it finishes.

### 7.3 Setup failure (D27)

If `prepare()` fails, the runner PUTs `pending → failed{runner_error{code: "MCI-4001", message}}` for every **root** task
(no `depends_on`), and the system log for each one records the message. Dependents skip-cascade on the
server. Every non-allowed failure is then a `runner_error`, so plan 01 §2.10 derives the job as
**`failed{runner_error}`**. No requeueing happens (D7).

### 7.4 API unreachable mid-job

While the API is down:
- Running tasks continue, and logs buffer up to the cap (§5.6).
- No new task starts, because every start requires its PUT to succeed first.
- Finished tasks wait in `flush()`, then in JobSync, retrying forever.
- Heartbeats fail and get logged.

When the API returns, one of two things happens:
- **The reaper already failed the job.** The next PUT returns 409, and the GET shows a terminal state.
  The actor kills its local tasks, drops the unsent logs, cleans up (the dir is kept, since the job
  failed), and exits.
- **The job is still alive.** Everything resumes.

### 7.5 Graceful shutdown (D40)

1. **First SIGINT/SIGTERM**: the Acquirer stops claiming, and the runner logs
   `draining N jobs (send again to abort)`. Jobs run to completion, and heartbeats continue. When the
   last actor finishes, the runner exits 0. `shutdown_timeout_secs` (default 0, meaning no limit) can
   bound the drain.
2. **Second signal, or the drain timeout**: abort. Each actor sends Terminate, waits the grace period,
   sends Kill, and abandons its job → `failed{runner_lost}`. The runner flushes logs for at most 5 s and
   exits 130.

### 7.6 Process crash
`PR_SET_PDEATHSIG` takes bash down with the runner; §7.1 and §7.2 clean up on the next start, or the reaper
fails the job after `runner_stale_after_secs` if the runner never restarts.

### 7.7 Errors and codes (D47)

`RunnerError` (`error.rs`) and `ExecError` derive `thiserror::Error`. Their `Diagnostic` impl comes from
plan 01's `coded_diagnostic!(RunnerError, |e| match e { .. => Code::ExecutorPrepareFailed, .. })` (D53),
not from `derive(Diagnostic)`. Client and transport errors pass through with their own 3xxx/5xxx codes.
Codes owned by this plan (authoritative allocation table in the overview):

| Code | Name | Where it shows up |
|---|---|---|
| MCI-4001 | `executor_prepare_failed` | setup failure (§7.3) → `runner_error` on the root tasks |
| MCI-4002 | `task_spawn_failed` | spawn/IO failure → `runner_error` on that task |
| MCI-4003 | `task_wait_failed` | lost the child or its pipes mid-task → `runner_error` |
| MCI-4004 | `runner_name_live_elsewhere` | duplicate guard (§3.3, D48); exit 1 |
| MCI-4005 | `runner_object_deleted` | heartbeat 404 (§4.1); abort |
| MCI-4006 | `unexpected_transition_rejected` | JobSync 422 (§5.4); logged, server object adopted |
| MCI-4007 | `work_dir_unusable` | startup: work_dir missing/unwritable; exit 1 |
| MCI-4008 | `recovery_failed` | executor recover or orphan abandon failed at startup; exit 1 |
| MCI-4009 | `job_token_mint_failed` | `attenuate_for_job` failed → setup failure with this code (§7.3) |

Server codes the runner handles: `MCI-3010 log_seq_conflict` (§5.6), `MCI-3012 task_terminal` (§5.6),
`MCI-3005 version_conflict` (JobSync), and `MCI-3013 resync_required` (§4.2).

Task-level failures report `TaskFailure::runner_error { code: "MCI-4xxx", message }` (Cross-plan note 6),
and the same code goes on a `system` log line. Config validation errors (invalid name, unknown field) use
the 5xxx config codes from plan 01's registry.

## 8. Config (`[runner]`, `config.rs`)

```toml
[runner]
api_url = "http://ci:8420"          # required
token_path = "/etc/metor-ci/runner.token"   # required unless METOR_CI_TOKEN is set
name = "gpu-box-1"                  # default: hostname; must not be all digits (D34)
executor = "local"                  # enum; only "local" for now
work_dir = "/var/lib/metor-ci/work" # default: $XDG_STATE_HOME/metor-ci/work
max_concurrent_jobs = 1
max_concurrent_tasks = 0            # per job; 0 = unlimited (D11)
heartbeat_secs = 10
claim_jitter_ms = 200               # D44(8); 0 disables
kill_grace_secs = 10
max_kept_work_dirs = 10             # D44(7)
shutdown_timeout_secs = 0           # 0 = drain forever (D40)
bash_path = "bash"
task_api_url = ""                   # optional: URL tasks use if they reach the API differently
env_strip = []                      # extra host env names withheld from tasks (METOR_CI_* always stripped)
metadata_omit = []
log_chunk_max_bytes = 65536
log_flush_ms = 250
log_buffer_max_bytes = 16777216     # D40
[runner.env]                        # static env for all tasks
[runner.metadata]                   # overrides detected keys (per top-level key)
tags = ["gpu", "x86"]
```
`RunnerConfig` uses `#[serde(deny_unknown_fields)]` with defaults. Validation errors are `thiserror`
types, and the binary renders them with miette. CLI: `metor-ci runner start [--config] [--name]
[--takeover]`, parsed into `StartArgs` (owned here, imported by plan 04). The flags override config fields.

---

## 9. Crate layout

```
crates/metor-ci-runner/
  Cargo.toml        # metor-ci-types, metor-ci-client, metor-ci-auth, tokio(full), futures, bytes, tracing,
                    # thiserror, serde, toml, url, rand, nix(signal,process), libc, gethostname, trait-variant
  src/lib.rs        # pub use: StartArgs (clap args), RunnerConfig, start(args, cfg) -> miette::Result<()>; Runner<E>, executor::*
  src/config.rs  src/metadata.rs  src/registration.rs  src/heartbeat.rs
  src/acquire.rs    # Candidates, claim loop
  src/own_jobs.rs   # runner_id watch → actor routing
  src/supervisor.rs # slots, JoinSet, drain/abort
  src/job/{mod.rs, schedule.rs, sync.rs, task.rs}
  src/logs.rs  src/env.rs  src/token.rs  src/error.rs   # RunnerError, ExecError (D47)
  src/recovery.rs   # orphan abandon (§7.2)
  src/api.rs        # trait ControlPlane (subset of client calls) + impl for metor_ci_client::Client
  src/executor/{mod.rs, local.rs}
  src/testing.rs    # #[cfg(any(test, feature = "testing"))] FakeControlPlane, FakeExecutor
  tests/e2e.rs
crates/metor-ci/src/main.rs        # `runner start` → metor_ci_runner::start (plan 04 wires StartArgs)
```
`ControlPlane` is a narrow trait over the client: info, runners get/register/touch, jobs
list/watch/get/update/retry_on_conflict_from, and append logs.

`FakeControlPlane` is in-memory. It applies plan 01's pure transition validation and DAG helpers, plus
plan 03's cascade/derivation if they are exported as pure fns; otherwise it uses a minimal test copy. It
can inject 409s, network errors and concurrent "user" writes, and it stamps timestamps itself. It is a
unit-test double inside this crate, so it does not conflict with D42, which forbids a fake *server crate*.

`FakeExecutor` runs scripted outcomes: exit code, delay, output, or hang until signalled.

---

## 10. Tests

### Unit (`cargo test -p metor-ci-runner`)
- **metadata**: `detect_populates_well_known_fields`, `config_overrides_detected_per_key`, `metadata_omit_removes_key`
- **config**: `defaults_roundtrip`, `rejects_unknown_fields`, `name_defaults_to_hostname`, `rejects_all_digit_name`
- **schedule**: `ready_respects_deps`, `ready_allow_failure_dep_satisfies`, `ready_ignores_skipped_and_running`,
  `ready_empty_when_cancelling`, `ready_preserves_declaration_order`, `result_mapping_table`
- **acquire**: `candidates_oldest_first`, `selector_mismatch_not_inserted`, `leaving_pending_removes`,
  `resync_clears_and_relists`, `capacity_blocks_claim`, `conflict_drops_candidate`, `jitter_rechecks_version`,
  `claim_body_has_no_timestamps`
- **sync**: `serializes_single_inflight_put`, `coalesces_queued_mutations`, `reapplies_closure_on_409`,
  `skip_drops_mutation_without_put`, `adopts_server_object_on_422`
- **job**: `batches_ready_tasks_into_one_put`, `does_not_spawn_task_skipped_by_server`, `spawns_only_after_put_success`,
  `spawn_error_marks_runner_error`, `prepare_failure_fails_root_tasks`, `cancel_marks_pending_and_kills_running`,
  `cancel_while_claimed_cancels_all`, `timeout_kills_and_marks_timeout`, `reaped_job_kills_local_tasks`,
  `flush_logs_before_terminal_put`, `abort_abandons_job`
- **logs**: `chunk_splits_on_last_newline`, `chunk_splits_at_max_bytes_on_utf8_boundary`, `chunk_flushes_after_latency`,
  `seq_strictly_increasing_across_streams`, `retry_resends_identical_chunk`, `backpressure_blocks_at_buffer_limit`
- **env**: `inherits_host_env`, `strips_metor_ci_vars_and_env_strip`, `layer_precedence`, `injected_vars_set_last`
- **token**: `job_token_is_runner_token_plus_one_block` (round-trips through `metor_ci_auth`)
- **heartbeat**: `touch_keeps_cached_version`, `refetches_on_409`, `fatal_on_404`
- **errors**: `codes_registered_and_unique`, `runner_error_carries_code`
- **registration**: `register_creates_when_missing`, `register_replaces_metadata`, `duplicate_guard_exits_when_last_seen_advances`,
  `takeover_skips_guard`
- **recovery**: `abandons_claimed_running_cancelling`, `ignores_terminal_jobs`
- **local**: `runs_script_with_pipefail` (`false | true` fails), `cwd_and_env_applied`, `exit_code_reported`,
  `signal_reported`, `kill_terminates_grandchildren`, `stray_background_killed_on_exit`, `stdin_is_dev_null`,
  `recover_kills_leftover_pgid`, `cleanup_respects_keep`

### E2E (`tests/e2e.rs`, `#[sqlx::test]`)

Setup: plan 03's `testing::spawn_test_server(pool)` → `TestServer{url, admin_token, mint(role,
runner_name)}`, plus an in-process `Runner::<LocalExecutor>::run` with a tempdir work dir.

| Area | Tests |
|---|---|
| Registration | `e2e_registers_and_heartbeats` (`last_seen` advances; version and events don't change), `e2e_reregister_adopts_existing_runner` (same id, metadata replaced), `e2e_duplicate_runner_exits` |
| Task DAG | `e2e_multi_task_dag_succeeds` (diamond `a → {b, c} → d`: all succeeded, b and c overlap, d starts after both, logs in order and complete), `e2e_failed_task_skips_dependents`, `e2e_allow_failure_task_does_not_fail_job` |
| Cancel / timeout | `e2e_cancel_running_job` (process gone within grace + 1 s), `e2e_cancel_marks_pending_tasks_cancelled`, `e2e_term_ignoring_task_is_sigkilled` (`trap '' TERM`), `e2e_task_timeout` (`failed{timeout}`, job `failed{task_failed}`) |
| Claiming | `e2e_two_runners_claim_race` (2 runners, 20 jobs, each claimed exactly once), `e2e_selector_mismatch_not_claimed`, `e2e_capacity_limit_respected` |
| Env / token | `e2e_task_env_injected` (`METOR_CI_*` present, host var inherited, runner token absent), `e2e_job_token_scoped` (child create ok; claim and log append 403; dead once the job is terminal) |
| Restart / shutdown | `e2e_restart_abandons_orphaned_jobs`, `e2e_setup_failure_fails_roots` (unwritable work dir; job `failed{runner_error}`, task code `MCI-4001`), `e2e_graceful_shutdown_drains`, `e2e_api_outage_resumes` (pausable TCP proxy, 3 s pause; no seq gaps) |
| `metor-ci` crate | `e2e_child_job_via_cli` (task runs `metor-ci job create`; child `parent` = job) |

---

## 11. Implementation steps and acceptance criteria

| # | Step | Acceptance criteria |
|---|---|---|
| 1 | Crate skeleton, config, metadata, error enums and codes | config, metadata and `errors::*` tests pass; `metor-ci runner start --help` works |
| 2 | Executor traits and LocalExecutor | `local::*` pass on Linux; `kill_terminates_grandchildren` passes 100 runs in a row |
| 3 | Logs (Chunker, Shipper) against `FakeControlPlane` | `logs::*` pass |
| 4 | Scheduling and JobSync | `schedule::*`, `sync::*` pass |
| 5 | JobActor, env, token (stub `attenuate_for_job` until plan 03 lands) | `job::*`, `env::*`, `token::*` pass |
| 6 | Registration, heartbeat, acquirer, own-jobs watcher, supervisor | corresponding unit tests pass |
| 7 | Recovery and shutdown (§7.1, §7.2, two-stage signals) | `recovery::*` pass |
| 8 | Binary wiring | `metor-ci job run -- echo hi` runs end to end against `metor-ci serve` |
| 9 | E2E suite | all of §10 E2E is green under `just test`; the claim race passes 20 runs in a row |

**Done when** steps 1–9 pass and `cargo clippy --workspace -- -D warnings` is clean.

---

## Resolved decisions (former open questions)

| Former Q | Topic | Decision |
|---|---|---|
| Q1 | DAG scheduling location | D37: shared control loop, no `run_job` override for now |
| Q2 | Orphaned jobs on restart | D27: abandon `→ failed{runner_lost}` at startup; plus `pending→failed{runner_error}` for setup failures |
| Q3 | Host env leakage | D38: inherit the full env minus secrets, then `[runner.env]`, then task env, then `METOR_CI_*` |
| Q4 | Work dir retention | D44(7): delete on success, keep on failure, at most 10 |
| Q5 / Q6 | Shutdown, log backpressure | D40: drain, abort on a second signal; 16 MiB per task, then block the pipe |
| Q7 | Metadata ownership | D34: runner-authoritative via `register()` |
| Q8 | Background processes | D39: SIGKILL the group when bash exits |
| Q9 | Job token lifetime/scope | D30/D31: `job_scope(N)`, dead once N is terminal, 24h TTL |
| Q10 | Claim ordering | D44(8): oldest first, 0–200 ms jitter |
| Q1 (round 2) | Duplicate-instance guard | D48: wait 2×heartbeat, exit if `last_seen` advanced; `--takeover` skips |

## Cross-plan notes

1. **Plan 02** (as specified there): `runners().register(name, metadata)`, `runners().touch(&obj)`,
   `jobs().update(&obj)`, `retry_on_conflict_from(current, f)` with `f -> Result<Mutate>`, `info().now`,
   `Error::is_not_found()`, and a list response or `list_watch` snapshot (`as_of`) that gives the `since`
   seq. The watch must surface `MCI-3013 resync_required` (D44(10)).
2. **Plan 03, transitions**: confirm that task `pending→running` requires job `running` (the runner sends
   `claimed→running` first). `pending→failed{runner_error}` (D27) only needs to be allowed while the job
   is `running`.
3. **Plan 03, authz**: the `runner("name")` token may POST/PUT only the runner object with that name.
   Claim checks map the name to the `runner_id`. A job token must be denied claim, runner PUT, task PUT
   and log append.
4. **Plan 03 §9**: `attenuate_for_job(token_b64, job_id, now)` adds the 24h TTL check itself (D31).
5. **Plan 01**: timestamp fields in `JobState`/`TaskState` must be optional on deserialize (D28). Task
   `env_vars` with the `METOR_CI_` prefix are rejected at create (D38 nuance).
6. **Plan 01 (D47)**: `TaskFailure::RunnerError { code, message }`, as already adopted in plan 01. Codes
   4001–4009 are registered there per the allocation table.
7. **Plan 03**: `testing::spawn_test_server(pool) -> TestServer{url, admin_token, mint(role, runner_name)}`.
8. **Plan 04**: imports `metor_ci_runner::{StartArgs, RunnerConfig, start}`.

## Issues found in 00-overview.md

1. **The transition table is stale.** It still lists the "job role" for `blocked/pending → cancelled`
   (D30 removed that role), and "If-Match" for claims (D33). It also lacks the D27 rows.
2. **The API sketch** still says `PUT ... If-Match: <version>`; D33 makes the body `version` canonical.
