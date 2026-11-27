# Plan 03: API server (`metor-ci-server`, `metor-ci-auth`, `metor-ci serve`)

Builds on [00-overview.md](00-overview.md) (source of truth, including round-2 decisions
D25–D51), [01](01-models-and-schema.md) (domain types, pure validation/derivation, migrations,
entities) and [02](02-api-contract-and-client.md) (wire types, error codes, watch frames, routes).
Nothing owned by 01 or 02 is redefined here. Anything this plan needs from them is listed in
§13 "Cross-plan notes".

Pinned: axum 0.8.9 (`ws`), sqlx 0.9.1, sea-orm 2.0.4 + sea-orm-migration 2.0.x,
biscuit-auth `=6.0.0`, tokio 1, tower 0.5, tower-http 0.6, tokio-util (CancellationToken,
TaskTracker), futures-util, chrono, serde_json, thiserror, tracing. Crates live under `crates/`
(D44.13). The `metor-ci` binary is a fat binary with no cargo features: `serve` is always
compiled in (D42).

## 1. Crate layout

```
crates/metor-ci-auth/src/{lib,keys,vocab,mint,verify,policy}.rs     §9 (D29)
crates/metor-ci-server/src/
  lib.rs        pub use {ServeArgs, ServerConfig, serve}; router(state); pub mod testing (§12)
  config.rs  state.rs (AppState { db, pool, root_pub, hub, log_hub, cfg })
  error.rs      ServerError (thiserror + miette::Diagnostic, codes from metor_ci_types::codes) + IntoResponse (§11)
  db/{mod.rs (connect, Migrator, SQLSTATE), tx.rs (Tx, with_retry), query.rs (ObjectQueries), sql.rs (all raw SQL consts)}
  model/        DESIGN.md "schema module": job.rs, runner.rs, deps.rs, derived.rs (D36), queue.rs (stub)
  auth.rs       `Authed` extractor, job_scope resolution, Actor mapping
  http/{mod.rs, objects.rs, watch.rs, logs.rs, info.rs (/info, /healthz), headers.rs}
  hub/{mod.rs, listener.rs, horizon.rs (§7.1), filter.rs (D26), logs.rs}
  tasks/{reaper.rs, prune.rs}
  tests/{common, pipeline, deps, auth, http_crud, watch, logs, reaper, concurrency}.rs
```

**Role entry points (plan 04 §1).** The `metor-ci` binary only dispatches
`Top::Serve(args)` → `metor_ci_server::serve(args, cfg)`:
```rust
#[derive(clap::Args)] pub struct ServeArgs { #[arg(long)] pub listen: Option<SocketAddr> }   // overrides cfg.listen
pub async fn serve(args: ServeArgs, cfg: ServerConfig) -> miette::Result<()>;
// cancels a CancellationToken on SIGINT/SIGTERM, then runs run(cfg, token)
pub async fn run(cfg: ServerConfig, shutdown: CancellationToken) -> Result<(), ServerError>;   // tests/embedding
```
The binary installs tracing (EnvFilter, default `info,metor_ci_server=debug`) and loads config.

## 2. Config (`[server]`)

```rust
#[derive(Deserialize)] #[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: SocketAddr,                         // "0.0.0.0:8420"
    pub database_url: String,                       // env override METOR_CI_DATABASE_URL
    pub root_public_key_path: PathBuf,              // D56: the server never mints
    #[serde(default = "d60")]   pub runner_stale_after_secs: u64,
    #[serde(default = "d15")]   pub reaper_interval_secs: u64,
    #[serde(default = "d72")]   pub event_retention_hours: u64,
    #[serde(default = "d3600")] pub prune_interval_secs: u64,
    #[serde(default = "d20")]   pub db_max_connections: u32,
    #[serde(default = "d4096")] pub watch_buffer: usize,
    #[serde(default = "d30")]   pub watch_stall_warn_secs: u64,   // §7.4
    #[serde(default = "d64k")]  pub max_log_chunk_bytes: usize,
    #[serde(default = "d4m")]   pub max_body_bytes: usize,
    #[serde(default = "dtrue")] pub run_migrations: bool,         // D44.6
}
```
Startup checks: `stale_after > reaper_interval` and the key loads. Failures raise
`config_invalid` (5205, shared) or `key_file_invalid` (2006). Migrations run before the listener starts when `run_migrations` is true.

## 3. DB access with SeaORM 2.0

`AppState { db: DatabaseConnection, pool: PgPool /* db.get_postgres_connection_pool().clone() */, .. }`.
Tests build the connection with `SqlxPostgresConnector::from_sqlx_postgres_pool(pool)`.

- **Entities** from 01 (`objects`, `events`, `log_chunks`, `event_watermark`), using
  `ActiveModel`/`find()` for plain CRUD and 01's `to_object` / `spec_to_payload` /
  `object_to_event_payload` for conversion.
- **Row locks**: `objects::Entity::find().filter(Column::Id.is_in(ids)).order_by_asc(Column::Id).lock(LockType::NoKeyUpdate | Share | Update)`.
- **JSONB predicates**: `Expr::cust_with_values("payload->'depends_on' @> $1::jsonb", [json!([id])])`,
  wrapped in helpers in `db/sql.rs` (`job_state_in(&[&str])`, `runner_id_eq`, `parent_eq`).
- **Escape hatches** run on the txn with `Statement::from_sql_and_values(DbBackend::Postgres, sql::X, vals)`:
  `pg_current_xact_id()`, `nextval`, `pg_notify`, the recursive CTE (§5) and the horizon probe (§7.1).
- **Direct sqlx** only for `PgListener`, the reaper/prune session advisory locks, and
  `#[sqlx::test]`. sqlx 0.9's `query()` needs `impl SqlSafeStr`, so only `&'static str`
  consts are passed. `AssertSqlSafe` is never used.
- Isolation is READ COMMITTED everywhere except list snapshots (REPEATABLE READ, read only).

SQLSTATE mapping: `23505` → `already_exists` (3006); `40P01`, `40001` and `55P03` → retryable
(after 4 attempts → `unavailable` 3091); anything else → `internal` (3090), logged with the request id.
Error codes are listed in §11.

## 4. The mutation pipeline

Every write goes through `db::Tx`: HTTP handlers, the reaper, and future controllers.
Nothing else issues INSERT/UPDATE/DELETE on `objects` or `events`. `Tx` knows how objects and
events are stored but nothing about any object type; each type's module in `model/` builds its
operations on top of it (D63).

```rust
pub struct Tx {
    txn: DatabaseTransaction,
    pub now: DateTime<Utc>,   // the server clock, read once per tx; D28 stamping uses it
    has_xid: bool,            // the xid is assigned before the first nextval (§7.1)
    max_seq: Option<i64>,     // NOTIFY'd once at commit
    locked_max: i64,          // debug-asserts ascending lock order (§4.3)
}

pub async fn with_retry<R, F, Fut>(db: &DatabaseConnection, f: F) -> Result<R>
where F: FnMut(Tx) -> Fut, Fut: Future<Output = Result<R>> + Send;
// Up to 4 attempts of begin -> f (which commits). Only retryable errors retry, after a 5-50 ms jittered backoff.

impl Tx {
    async fn lock<T: Spec>(&mut self, id: T::Id, mode: LockType, expected: Option<i64>) -> Result<Object<T>>;
        // 404; 409 version_conflict with details.current when expected differs
    async fn lock_many<T: Spec>(&mut self, ids: &[i64], mode: LockType) -> Result<Vec<Object<T>>>;  // ORDER BY id
    async fn lock_many_unordered<T: Spec>(..);                                    // the §5.2 re-scan
    async fn insert<T: Spec>(&mut self, name: String, spec: &T) -> Result<Object<T>>;               // row + create event
    async fn update<T: Spec>(&mut self, old: &Object<T>, name: String, spec: &T) -> Result<Object<T>>; // row + update event
    async fn delete<T: Spec>(&mut self, old: &Object<T>) -> Result<()>;                              // row + delete event
    async fn commit(self) -> Result<()>;   // NOTIFY max_seq, COMMIT
}

/// Reads on the pool or on `tx.conn()` (which sees the transaction's own writes).
pub trait ObjectQueries: ConnectionTrait {
    async fn find<T: Spec>(&self, id: T::Id) -> Result<Option<Object<T>>>;
    async fn get<T: Spec>(&self, id: T::Id) -> Result<Object<T>>;   // 404
    async fn ids(&self, sql: &'static str, values: Vec<Value>) -> Result<Vec<i64>>;
}
```

Writes run immediately, not at commit. Every version-bumping write takes its seq from
`next_seq`, which runs `SELECT pg_current_xact_id()` once before the transaction's first
`nextval` (the §7.1 invariant). Row locks also assign the xid, but an insert-only transaction
takes none.

### 4.1 Shape of one job update

```
with_retry(db, |tx| model::job::update(tx, …)):
 1 BEGIN (READ COMMITTED); tx.now = Utc::now()
 2 old = tx.lock::<Job>(id, NoKeyUpdate, Some(put.version?))  -- SELECT … FOR NO KEY UPDATE; D33: None → 428
 3 name = put.name.unwrap_or(old.name); new = put.spec
   stamp_job_update(&old.spec, &mut new, tx.now)            -- 01, D28: the server overwrites timestamps
   validate_job_update(&old, name, &new, &actor)? == NoOp → return Ok(old)   -- D58: no write, no event
 4 r = new.reconcile(tx.now)                                -- 01: cancel→tasks, task skip cascade, derive result
   new = tx.update(&old, name, &new)                        -- nextval; UPDATE … RETURNING; INSERT events(op=update, prev_state)
   if r.became_terminal { deps::propagate(tx, &new).await?; queue::on_job_terminal(tx, id) }
 5 tx.commit()                                              -- pg_notify('metor_events', max_seq); COMMIT
```

The other writes: `insert` is nextval, INSERT … RETURNING, then an `op=create` event with no
`prev_state`. `delete` is nextval, DELETE, then an `op=delete` event with no payload. A runner
heartbeat (D35) is a runner-only statement in `model::runner`: it sets `last_seen` and `updated_at`
and takes no seq and writes no event.

`events.xid` is filled by its column default `pg_current_xact_id()` (D25). Other operations differ as follows:
- **Create**: if the actor is `Job(n)`, set `req.parent = Some(n)` first (D59; a different
  explicit parent is rejected by validation). `name` defaults to `"job"`. Then lock the
  referenced rows (§5.3), run `validate_job_create` (1–500 tasks, D44.3/D59), and compute the
  initial state with `job_readiness` + `apply_readiness`.
- **Delete**: `FOR UPDATE`, version check when `?version=` is given, then preconditions (§5.4).
- **Runner update**: `validate_runner_update` returns `Touch | Change | NoOp` (01).
  - `Touch` runs only the heartbeat statement. After the CAS check (D35), only `last_seen`/`updated_at` change: no version bump, no event, no notify. So `object.version` equals the seq of its last event.
  - `Change` takes the normal path; `stamp_runner_update` sets `last_seen`.
  - `NoOp` returns the current object, with no write (D58).
- **Runner self-fail (D27)**: the owning runner may PUT a task `pending → failed{runner_error}`.
  `reconcile_job` skip-cascades and derives as usual. **Abandon**: the owning runner PUTs the
  job `claimed|running|cancelling → failed{runner_lost}`. The server then applies
  `finalize_lost_job(&mut new, now)` to finalize non-terminal tasks (running → failed{runner_lost},
  pending → skipped) and propagates to dependents.
- **Cancel forms (D51)**, with no server-side rewriting:
  - `blocked|pending → cancelled`: `reconcile_job` cancels the pending tasks and sets
    `became_terminal`, so dependents skip-cascade in the same transaction.
  - `claimed|running → cancelling{runner_id = owner}`: the job becomes terminal later, by
    derivation.
  - The wrong form gets 01's 1xxx/422. A claim racing a cancel gets 409 `version_conflict`,
    and `cancel()` retries.

### 4.2 No global commit lock

Writes run concurrently (D25), so seqs may commit out of order. The hub handles that (§7.1).
The pipeline's only obligation is the **xid-before-nextval invariant**: `commit()` is the only
caller of `nextval`, and it assigns an xid first. The sequence stays at `CACHE 1` (D52).

### 4.3 Lock modes and global lock order

| Operation | Rows | Mode |
|---|---|---|
| job/runner update | target | `FOR NO KEY UPDATE` |
| job/runner delete | target | `FOR UPDATE` |
| job create | `{parent} ∪ depends_on` | `FOR SHARE`, one statement, `ORDER BY id` |
| dependent propagation | dependent set | `FOR NO KEY UPDATE`, one statement, `ORDER BY id` |

`depends_on` and `parent` can only name jobs that already exist, so a dependent's id is always
larger than its dependencies' and its parent's. **Rule: acquire row locks in ascending id
order.** The target is locked first, and every row propagation touches is a dependent with a
larger id. `locked_max` debug-asserts this, with one sanctioned exception (§5.2 re-scan).
Any deadlock that slips through raises 40P01 and is retried.

## 5. Dependent-job propagation (`model/deps.rs`)

### 5.1 Lookup (D44.9, D54)

01's index `objects_job_depends_on` is a GIN index on `(payload->'depends_on') jsonb_path_ops`
covering all non-terminal jobs. Every query repeats its predicate **verbatim**, so the planner
can use it, and adds the `blocked` test on top:

```sql
-- sql::BLOCKED_DEPENDENT_CLOSURE ($1 finished id, $2 row cap 10000)
WITH RECURSIVE c(id) AS (
  SELECT o.id FROM objects o
   WHERE o.type = 'job' AND (o.payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')
     AND o.payload->'depends_on' @> jsonb_build_array($1::bigint)
     AND o.payload->'state'->>'state' = 'blocked'
  UNION
  SELECT o.id FROM objects o JOIN c ON o.payload->'depends_on' @> jsonb_build_array(c.id)
   WHERE o.type = 'job' AND (o.payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')
     AND o.payload->'state'->>'state' = 'blocked')
SELECT id FROM c ORDER BY id LIMIT $2;
-- sql::NONTERMINAL_DEPENDENTS (delete guard, D44.2): the first arm without the blocked test, LIMIT 20
```
When the finished job's `dep_outcome()` is `Satisfied`, only direct dependents can change, so
`sql::BLOCKED_DIRECT_DEPENDENTS` (no recursive arm) is used. When it is `Poisoned`, the full
closure is used.

### 5.2 Algorithm

```
propagate(tx, finished: &Object<Job>):
  ids  = closure(finished)                               -- unlocked read
  rows = tx.lock_many(ids, NoKeyUpdate)
  extra = closure(finished) \ ids                        -- dependents committed between read and lock
  if extra: rows += tx.lock_many(extra, NoKeyUpdate)     -- the only out-of-order lock; 40P01 is retried
  for row in rows by ascending id:                       -- ascending id is topological order
     if row.state != blocked: continue                   -- fresh after lock: already resolved
     deps = row.depends_on.map(|d| tx.conn().find(d))   -- no lock; sees this tx's own updates
     if row.spec.apply_readiness(Readiness::of(deps), tx.now):
         tx.update(row, …)
```
Reading dependencies without a lock is safe. A terminal dependency never changes state again.
A non-terminal dependency gives `Blocked`, and when it finishes, its own transaction locks
this row afterwards. Two transactions finishing two dependencies of the same job serialize on
that job's row lock. Under READ COMMITTED, the second one's post-lock statements see the
first one's commit.

### 5.3 Create/finish race

Creating X with `depends_on=[5]` locks 5 `FOR SHARE`, which conflicts with the finisher's
`FOR NO KEY UPDATE`.
- If the finisher locked first, the creator waits. Its locking read then returns the latest
  row, sees 5 terminal, and computes `pending`/`skipped` directly.
- If the creator locked first, the finisher waits, and its closure query later sees X.
X can never end up `blocked` forever. `parent` is locked in the same sweep.

### 5.4 Delete preconditions

- **Job**: must be terminal, else 409 `job_not_terminal` (3007). It must have no
  non-terminal dependents (D44.2, `NONTERMINAL_DEPENDENTS`), else 409 `job_has_dependents`
  (3008) with `{ids}`. Its logs are deleted in the same transaction (D41). Children's
  `parent` pointers are left dangling, because parent is informational (D8).
- **Runner**: admin only (D57, enforced in the policy). 409 `runner_busy` (3009) while any
  job in `claimed|running|cancelling` has `runner_id` = this runner (D44.1).

## 6. Model layer and reads

```rust
// model/job.rs
pub async fn create(tx: Tx, actor: &Actor, req: CreateJob) -> Result<Object<Job>>;
pub async fn update(tx: Tx, actor: &Actor, id: JobId, put: Put<Job>) -> Result<Object<Job>>;
pub async fn delete(tx: Tx, actor: &Actor, id: JobId, expected: Option<i64>) -> Result<()>;
pub async fn reap(tx: Tx, id: JobId, stale_after: TimeDelta) -> Result<bool>;
pub async fn get(db: &DatabaseConnection, id: JobId) -> Result<Object<Job>>;
pub async fn list(db: &DatabaseConnection, hub: &Hub, q: &JobListQuery) -> Result<ListResponse<Object<Job>>>;
// model/runner.rs: create (409 `already_exists` if the name exists, D34), update, delete, get(Ref<Runner>), list
```

- **Derived block (D36)**: `model/derived.rs` fills `Object<T>.derived` on every outgoing
  object, whether it comes from GET, list, mutation responses or watch frames.
  - Runner: `online = runner.is_online(now, stale_after)`.
  - Job: task counts by state.
  - Incoming `derived` is ignored and never persisted, including in `events.payload`.
  - Watch frames compute `derived` when the frame is built.
- **List**:
  - Newest first by default, `?order=asc` optional (D44.5). Pagination is `id < after`
    (desc) or `id > after` (asc), `LIMIT min(limit,1000)`, default 100.
  - Filters use JSONB expressions: state `payload->'state'->>'state' = ANY($)`, runner_id
    `(payload->'state'->>'runner_id')::bigint`, parent `(payload->>'parent')::bigint`, name.
  - Runner filters: `name`, and `online`, meaning
    `(payload->>'last_seen')::timestamptz > now() - make_interval(secs => stale)` (or `<=` for
    `online=false`).
  - `as_of` is `hub.head()`, read **before** the list query (§7.3). A watch with
    `since=as_of` then misses nothing; events the list already reflected may repeat, and
    clients ignore an event whose `seq <= object.version` they already hold.
- **`/{type}/{ref}`**: runner refs that parse as `i64` are ids; anything else is a name.
  This works because all-digit names are forbidden (D34).
- **`GET /api/v1/info`** (D36, any valid token per 02) returns 02's `ServerInfo`: API version,
  `env!("CARGO_PKG_VERSION")`, `runner_stale_after_secs`, `event_retention_hours`, `now` (D55),
  and `caller`, built from the resolved `Authed` (role, runner name and id, job scope).

## 7. Watch hub (D25 snapshot horizon)

### 7.1 Horizon: when is a seq safe to deliver?

**Problem:** T1 takes seq 104, T2 takes seq 105, and T2 commits first. A watcher that has
received 105 must not later be handed 104. Testing each visible event's own `xid < xmin` is
**not enough** (D52): T2 can have the *older* xid, so 105 passes the test while 104 is
still in flight and invisible.

**Horizon pairs.** The hub samples `(M, X)` with two consecutive autocommit statements:
```sql
-- sql::HORIZON_SEQ  (statement A)
SELECT coalesce(pg_sequence_last_value('metor_version_seq'), 0) AS m;
-- sql::HORIZON_PROBE (statement B, strictly after A, in its own transaction)
SELECT pg_current_xact_id()::text::bigint AS x,
       pg_snapshot_xmin(pg_current_snapshot())::text::bigint AS xmin;
```
Any transaction that took a seq ≤ M already had its xid before that nextval (§4.2), so before
statement B assigned its own xid. Its xid is therefore **< X**, B's freshly assigned xid. As
soon as some snapshot has `xmin ≥ X`, every such transaction has finished, and **every seq ≤ M
is final**: committed and visible, or never to appear. So `safe_seq = M`.

**Why not `pg_snapshot_xmax`** (found while implementing plan 01's `db_horizon_pair`):
Postgres computes a snapshot's xmax as *latest completed xid + 1*, not as the next xid to be
assigned. A writer holding the newest xid sits at exactly xmax and doesn't appear in `xip`, so
a snapshot `996:996:` with writer 996 still open would wrongly release its seq. Assigning a real
xid in the probe gives a true upper bound. It costs one xid per probe, which is negligible with
64-bit xids at probe rates of a few per second.

```rust
struct Horizon { pending: VecDeque<(i64 /*M*/, u64 /*X*/)>, safe_seq: i64 }
async fn advance(&mut self, conn) -> Result<i64> {
    let m = query(HORIZON_SEQ); let (x, xmin) = query(HORIZON_PROBE);
    if self.pending.back().map_or(true, |&(pm, _)| m > pm) { self.pending.push_back((m, x)); }
    while let Some(&(pm, px)) = self.pending.front() { if xmin >= px { self.safe_seq = pm; self.pending.pop_front(); } else { break } }
    Ok(self.safe_seq)
}
```
B's snapshot is taken at statement start, before B's own xid exists. So when nothing is in
flight, `xmin == X` and the new pair is released at once: delivery latency is one probe. Under
load, delivery waits until every transaction that was in flight at sample time has ended.
Server transactions last milliseconds.

The held-back buffer is `BTreeMap<i64, Arc<EventRecord>>`. It holds visible events with
`seq > safe_seq`, fetched early so they are not fetched twice. Events go from the buffer to
broadcast only once `seq ≤ safe_seq`. `events.xid` (D25) is used for diagnostics: when
`pending.front()` is older than `watch_stall_warn_secs`, the hub logs the blocking backends
(`pg_stat_activity WHERE backend_xid::text::bigint < X`) and flips `/healthz` to `degraded`.

### 7.2 Listener / delivery loop (`hub/listener.rs`)

One task, one `PgListener::connect_with(&pool)`, `listen_all(["metor_events", "metor_logs"])`.
```
init: cursor = horizon.advance() (loop until pending is empty or 1 s passes); head = cursor
loop select! {
  shutdown                                  => break
  n = listener.try_recv():
     Ok(Some(n)) metor_events  => wake()
     Ok(Some(n)) metor_logs    => log_hub.wake(parse "<job>:<task>:<seq>")
     Ok(None) (conn lost)      => listener_ok=false; wake(); log_hub.wake_all()
     Err(e)                    => backoff; listener_ok=false
  tick(250 ms) if !horizon.pending.is_empty() => wake()   -- a pair is waiting on an in-flight tx
  tick(5 s)                                   => wake()   -- safety net for lost NOTIFYs
}
wake():
  safe = horizon.advance()
  fetch: SELECT seq,object_type,object_id,op,payload,prev_state FROM events
          WHERE seq > max(cursor, buffer.last) ORDER BY seq LIMIT 500   -- repeated until short; rows go into buffer
  if safe > cursor:
     head.store(safe)                        -- (H) BEFORE broadcasting anything in (cursor, safe]
     for e in buffer.range(..=safe): tx.send(e); remove
     cursor = safe
```
Rapid NOTIFYs are coalesced into one `wake()`, using a `Notify` flag. Seq gaps (rolled-back
transactions) are skipped, since `cursor` jumps straight to `safe`.

```rust
pub struct EventRecord { seq: i64, object_type: ObjectType, object_id: i64, op: EventOp,
    payload: Option<Arc<Value>>, prev_state: Option<Value>, frame: OnceLock<Utf8Bytes> /* serialized at first send, derived stamped */ }
pub struct Hub { tx: broadcast::Sender<Arc<EventRecord>>, head: Arc<AtomicI64>, listener_ok: Arc<AtomicBool>, stalled: Arc<AtomicBool>, db, cfg }
```

### 7.3 Subscribe / resume (`Hub::subscribe(filter, since) -> impl Stream<Item = WatchFrame>`)

```
rx   = hub.tx.subscribe()                 -- (1) subscribe first
head = hub.head.load()                    -- (2) then read head
last = since.unwrap_or(head)
if since.is_some():
   if since > head: last = head           -- client may hold an as_of from another replica; the next live events cover it
   backfill(last, head)?                  -- may emit ResyncRequired and end
emit CaughtUp { seq: last }               -- 02 frame
loop select! {
  rx.recv():  Ok(e) if e.seq <= last => continue          -- duplicate of backfill
              Ok(e)  => last = e.seq; if filter.matches(&e) { emit Event }
              Err(Lagged) => backfill(last, hub.head.load())?   -- recover from the table
              Err(Closed) => end
  every 15 s idle => emit Heartbeat { seq: max(last, hub.head.load()) }; last = that
}
backfill(from, to):
  if from < SELECT pruned_through FROM event_watermark: emit ResyncRequired { oldest_seq: wm+1 }; close 4410; end
  page: SELECT … FROM events WHERE seq > from AND seq <= to AND object_type=$ty [AND object_id=$id]
        ORDER BY seq LIMIT 500;  emit matches; from = last row; repeat until short
  last = to
```
**Why there are no gaps or duplicates:**
- Every event with `seq ≤ head` is final and visible, so backfill over `(since, head]` is complete.
- By (H), any event with `seq > head` (the value read at step 2) is broadcast after the head
  store that covers it. That store comes after step 2, so after step 1, and the event is in `rx`.
- `last` only ever increases, and live events with `seq ≤ last` are dropped.
- A Heartbeat moves `last` to `head`. That is valid because every event `≤ head` was either
  sent or filtered out.

### 7.4 Filters and the stall risk

`WatchFilter` is built from 02's `WatchParams`: ty, id, state[], parent, runner_id, name.
`matches(e)` checks the new payload. For update and delete it **also** checks `prev_state`
(state and runner_id), and passes if either side matches (D26). Deletes also match on id.

Snapshot `xmin` covers the whole cluster, so any long transaction with an xid holds back
every watch. **D50 accepts this stall.** It is reported as `watch: "stalled"` in `/healthz`
and as a WARN naming the blocking backend. The README documents
`ALTER ROLE … SET idle_in_transaction_session_timeout = '60s'`. The horizon is never forced.

> **Implementation note (plan 07, D79): deletes under fixed criteria.** `parent`, `root`,
> `depends_on` and `name` concern fields that never change after creation, so the new payload
> alone decides them. A delete event carries only `prev_state`, so `matches` passes those
> criteria for deletes, and before plan 07 every filtered watch received every delete. Now a
> watcher whose filter has fixed criteria keeps `known`, a set of object ids known to pass them:
> - **Seed:** at subscribe time, the ids of the objects matching the whole filter now (the list
>   query, `model::list::job_query`).
> - **Growth:** every create or update the watcher delivers adds its id.
> - **Deletes:** a delete is delivered if its id is in `known` (and is removed from it). An
>   unknown id, such as an object deleted between `since` and subscribing, is judged by its
>   last stored payload in `events`. If that was pruned as well, the delete is delivered: a delete
>   of an unknown id is harmless to a client, while a missed one leaves a ghost.
>
> The set is bounded by the subscription's matches. Watches without fixed criteria (state and
> runner filters only, or a single id) keep no set and behave as before.
>
> The set has no cap in v1, even for broad filters such as `root=true` (decided with the user).

### 7.5 WebSocket handler (axum 0.8)

```rust
async fn watch_jobs(State(s): State<AppState>, authed: Authed, Query(q): Query<WatchParams>, ws: WebSocketUpgrade)
    -> Result<Response, ServerError> {
    authed.authorize(&s, Operation::Watch, ResourceKind::Job, &TargetFacts::none())?;   // before upgrade: real 401/403
    let frames = s.hub.subscribe(WatchFilter::jobs(&q), q.since);
    Ok(ws.max_message_size(64 << 10).on_upgrade(move |sock| pump(sock, frames, s.shutdown.clone())))
}
```
`pump` splits the socket and `select!`s over frames (`Message::Text(utf8bytes)`), a 30 s ping
(close 1001 after 90 s without a Pong), client Close, and shutdown. On shutdown it sends
`Message::Close(Some(CloseFrame{code:1001,..}))` explicitly, because axum 0.8 removed
`WebSocket::close`. matchit lets the static `watch` segment win over `{id}`.

## 8. Logs (D6, D41)

**Append** `POST /api/v1/jobs/{id}/tasks/{key}/logs` (02's `AppendLogs`):
```
authorize(LogsAppend, Job, target{object_id:id})
limits: ≤256 chunks, each ≤ max_log_chunk_bytes, else 413; seqs strictly increasing within the request, else 400 log_seq_not_increasing (3011)
BEGIN
  SELECT pg_advisory_xact_lock(hashtextextended($id || ':' || $key, 0))    -- serialize per (job,task)
  job = SELECT payload … WHERE id=$ AND type='job'                         -- 404
  actor must be Runner(r) with job.state.owner() == Some(r)               -- 403
  task = job.task(key) else 404; task.state terminal => 409 task_terminal (3012) -- D41
  max = SELECT coalesce(max(seq),-1) FROM log_chunks WHERE job_id=$ AND task_key=$
  for c: c.seq <= max => stored row must be identical (no-op), else 409 log_seq_conflict (3010)
         c.seq >  max => INSERT
  if inserted: SELECT pg_notify('metor_logs', id||':'||key||':'||last)
COMMIT -> AppendLogsResponse { accepted_through }
```
The runner flushes its logs before the final task PUT, so the `task_terminal` check is race-free.
Strictly increasing seqs make `after=<seq>` a complete cursor.

**Read** `GET …/logs?after&limit≤5000` returns 02's `LogPage { chunks, next_after, complete }`.
`complete` is true when the task is terminal and the page was not full.

**Tail** `GET …/logs/watch?after`: LogHub is `Mutex<HashMap<(i64,String), broadcast::Sender<()>>>`.
An entry is dropped when its `receiver_count()` reaches 0. Loop:
- subscribe to the wake channel first, plus `hub.subscribe(job id filter)` to notice the task finishing
- read `> after` and send one `LogFrame::Chunk` per chunk
- if the task is terminal and the read came back empty, send `Eof { last_seq }` and close 1000
- otherwise wait for a wake, a job event, a heartbeat (15 s) or a close

The DB cursor is authoritative and wakeups only trigger re-reads, so tails have no gaps.

## 9. Auth: `metor-ci-auth` crate (D29) and server integration

### 9.1 Public API (consumed by the server, CLI `auth keygen|mint|inspect`, and the runner)

```rust
// vocab.rs: the single source of fact/role names
pub enum Role { Admin, Runner, User }                  // D30; no mintable job role
pub enum Operation { Create, Read, Update, Delete, Watch, LogsAppend, LogsRead }   // as_str(): "create", "logs_append", ...
pub enum ResourceKind { Job, Runner }                   // "job" | "runner"
pub const JOB_CONTEXT_PREFIX: &str = "metor-ci:job:";
pub const JOB_TOKEN_TTL: Duration = Duration::from_secs(24 * 3600);   // D31

// keys.rs
pub fn generate_root() -> KeyPair;                                       // KeyPair::new()
pub fn write_root(kp: &KeyPair, dir: &Path, force: bool) -> Result<(PathBuf, PathBuf), AuthError>; // root.key (0600), root.pub; key_exists (2008) unless force
pub fn load_private_key(path: &Path) -> Result<PrivateKey>;
pub fn load_public_key(path: &Path) -> Result<PublicKey>;                // also accepts a private key file and derives
// File format: PEM when biscuit-auth 6.0 exposes it (checked at M2), otherwise one line of hex
// (`to_bytes_hex`). The loaders accept both. Only this crate touches the format.

// mint.rs
pub struct MintSpec { pub role: Role, pub runner_name: Option<String>, pub ttl: Option<Duration> }
pub fn mint(root: &KeyPair, spec: &MintSpec, now: SystemTime) -> Result<String, AuthError>;   // base64url
pub fn attenuate_for_job(token_b64: &str, job_id: i64, now: SystemTime) -> Result<String, AuthError>;
      // UnverifiedBiscuit::from_base64 + append(block); no root key needed (checked at M2; fallback: the runner keeps the parsed Biscuit)
pub struct TokenInfo { pub role: Role, pub runner_name: Option<String>, pub job_scope: Option<i64>,
                       pub expires_at: Option<SystemTime>, pub blocks: usize }
pub fn inspect(token_b64: &str) -> Result<TokenInfo, AuthError>;          // unverified, for display only
pub fn inspect_verified(token_b64: &str, root: &PublicKey) -> Result<TokenInfo, AuthError>;  // signature checked too

// verify.rs
pub struct VerifiedToken { biscuit: Biscuit, pub role: Role, pub runner_name: Option<String>, pub job_scope_hint: Option<i64> }
pub fn verify(token_b64: &str, root: &PublicKey) -> Result<VerifiedToken, AuthError>;
      // signature chain + authority facts (role/runner, read with authorizer queries) + context hint
pub struct RequestFacts { pub op: Operation, pub resource: ResourceKind, pub object_id: Option<i64>,
    pub object_name: Option<String>, pub object_parent: Option<i64>, pub request_parent: Option<i64>,
    pub job_scope: Option<i64> /* set only after server-side ownership check */, pub now: SystemTime }
pub fn authorize(tok: &VerifiedToken, facts: &RequestFacts) -> Result<(), AuthError>;
pub const POLICY: &str;                                                  // §9.4
pub enum AuthError { .. }   // thiserror; coded_diagnostic!(AuthError, |e| e.code()) with 2001–2008 (§11)
```

### 9.2 Token contents

```
// authority block (mint)
role("admin");                              // or role("user");  or  role("runner"); runner("gpu-box-1");
check if time($t), $t <= 2027-01-01T00:00:00Z;   // only with --ttl (D32); no revocation in v1
```
`mint` rejects `Runner` without a name, a name that `metor-ci-types` considers invalid, and a
name on a non-runner role.

`attenuate_for_job(token, 42, now)` appends a block with context `"metor-ci:job:42"`:
```
check if job_scope(42);
check if time($t), $t <= <now + 24h>;
check if operation("read") or operation("watch") or operation("logs_read")
      or operation("create"), resource("job"), request_parent(42)
      or operation("update"), resource("job"), object_id(42)
      or operation("update"), resource("job"), object_parent(42);
```
Per D31, the token can read anything, create children of 42, and update (validated as cancel
only) job 42 or its direct children. It cannot claim, append logs or touch.

### 9.3 Server verification steps (`auth.rs`, `Authed: FromRequestParts`, Send + Sync)

1. Parse `Authorization: Bearer`. Missing or malformed → 401 `unauthenticated`.
2. `verify(b64, root_pub)`. Expiry surfaces at `authorize` as 401 `token_expired`.
3. If `job_scope_hint = Some(n)` (from the last block whose context starts with the prefix;
   two different values → 401): load job n and require `role == Runner` and
   `state.owner() == Some(id_of(runner_name))`. If that fails → 401 `token_scope_invalid`. If
   it holds, set `job_scope = Some(n)` for every `RequestFacts` of this request. A lying
   context makes the token's own `check if job_scope(42)` fail. Once job n is terminal the
   token is dead (D31).
4. Resolve the runner id from its name (indexed `(type,name)`). A runner name that doesn't
   exist yet is allowed only for `POST /runners` with a matching body name.
5. Handlers call `authed.authorize(&s, op, resource, &TargetFacts { object_id, object_name, object_parent, request_parent })`
   after loading the target row without a lock. `parent`/`name` used as facts are immutable
   for jobs, and a runner rename is checked by validation. For a job-token create with no
   `parent` in the body, `request_parent = job_scope` is filled in, matching the D59 fill.

**Actor mapping (for 01's validators):**

| Token | Actor |
|---|---|
| `role("admin")` | `Actor::Admin` |
| `role("user")` | `Actor::User` |
| `role("runner")`, no job scope | `Actor::Runner(id)`, or 01's `RunnerCreator::Runner { bound_name }` for `POST /runners` |
| runner + verified `job_scope(n)` | `Actor::Job(n)` |
| reaper | `Actor::Server` (never from HTTP) |

### 9.4 Policy (`metor_ci_auth::POLICY`)

Loaded with `AuthorizerBuilder::new().code(POLICY)?.fact(..)?.time().limits(..).build(&biscuit)?.authorize()`:

```
allow if role("admin");                       // the only rule granting "delete" (runner delete is admin-only, D57)
// humans (D30): read everything, create jobs, update jobs (validator restricts to cancel)
allow if role("user"), operation($op), ["read","watch","logs_read"].contains($op);
allow if role("user"), resource("job"), operation($op), ["create","update"].contains($op);
// runners: read, claim/advance/abandon jobs, append logs (ownership enforced by validator / logs handler)
allow if role("runner"), operation($op), ["read","watch","logs_read"].contains($op);
allow if role("runner"), resource("job"), operation($op), ["update","logs_append"].contains($op);
allow if role("runner"), runner($n), resource("runner"), object_name($n), operation($op), ["create","update"].contains($op);
// job-scoped tokens
allow if role("runner"), job_scope($j), resource("job"), operation("create"), request_parent($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_id($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_parent($j);
deny if true;
```
Facts added per request: `operation`, `resource`, `object_id`, `object_name`,
`object_parent`, `request_parent`, `job_scope` (only after step 3), and `time`. A denial maps
to 403 `forbidden`. Admins get the failing check in `details`; everyone else gets a generic
message. Fine-grained rules (owner-only task updates, cancel-only for user and job actors)
live in 01's validators.

## 10. Background tasks

**Reaper** (`tasks/reaper.rs`, every `reaper_interval_secs`):
```
conn = pool.acquire(); if !pg_try_advisory_lock(REAPER_KEY) on conn: skip     -- single sweeper across replicas
victims = SELECT j.id FROM objects j LEFT JOIN objects r
          ON r.type='runner' AND r.id = (j.payload->'state'->>'runner_id')::bigint
          WHERE j.type='job' AND j.payload->'state'->>'state' IN ('claimed','running','cancelling')
            AND (r.id IS NULL OR (r.payload->>'last_seen')::timestamptz < now() - make_interval(secs => $1))
for id: with_retry(db, |tx| model::job::reap(tx, id, stale))
        -- lock the job, re-read the runner's last_seen after locking (a heartbeat in between spares it),
        -- finalize_lost_job(&mut job, now) (01), validate as Actor::Server (debug_assert), stage, deps::propagate, commit
pg_advisory_unlock(REAPER_KEY) on conn
```
Runner staleness is derived and never written (D7, D36). Reaping twice is a no-op, because
`finalize_lost_job` returns false on terminal jobs. The advisory lock only saves duplicate work.

**Pruner** (`tasks/prune.rs`, every `prune_interval_secs`, under `pg_try_advisory_lock(PRUNE_KEY)`):
```
loop { BEGIN;
  WITH d AS (DELETE FROM events WHERE seq IN (SELECT seq FROM events
      WHERE created_at < now() - make_interval(hours => $1) ORDER BY seq LIMIT 10000) RETURNING seq)
  UPDATE event_watermark SET pruned_through = GREATEST(pruned_through, coalesce((SELECT max(seq) FROM d), 0));
  COMMIT } until no rows
```
Batches are kept short because pruning transactions also hold back the horizon (§7.4). Logs
are never pruned by age (D41).

## 11. HTTP surface and errors

- **Routes** (02's constants): `/healthz` (unauthenticated); `/api/v1/info`;
  `/api/v1/{jobs,runners}` GET/POST, `/{ref}` GET/PUT/DELETE, `/watch`, `/{ref}/watch`; and the
  three log routes.
- **Layers**: request id (set + propagate), TraceLayer (span carries the actor), body limit,
  and a 30 s timeout on non-WebSocket routes.
- **Versions (D33)**: the body `version` is required; missing → 428 `precondition_required`.
  `If-Match` is optional but must match the body, else 400 `if_match_mismatch` (3002).
  DELETE takes `?version=`. GET sets `ETag`. Statuses: POST 201, PUT 200, DELETE 204.
- **`/healthz`**: `{db, listener, watch: "ok"|"stalled", notify_queue_usage}`. 503 if the DB or
  the listener is down. A stall (D50) or a NOTIFY queue above 0.5 gives 200 with `degraded`.
- **Shutdown**: one `CancellationToken` + `TaskTracker`; `with_graceful_shutdown`; WebSockets
  close 1001; tasks get 10 s to join; then the pool closes.

**Errors (D47, D53).**
- `ServerError` derives `thiserror::Error`, and its `Diagnostic` impl comes from plan 01's
  macro: `coded_diagnostic!(ServerError, |e| e.code())`. No variant carries
  `#[diagnostic(code(..))]`.
- Wrapped errors delegate their codes:
  - `Validation(ValidationError)`: 01's 1xxx codes; status from `ValidationError::http_status()`
    (422, or 403 for 1106–1108)
  - `Auth(metor_ci_auth::AuthError)`: 2xxx
  - `Convert(ConvertError)`: 3095–3097
- `impl IntoResponse`: `status = code.http_status()`; body
  `{"code":"MCI-3005","name":"version_conflict","message":..,"details":..}`.
- 500-class messages are sanitized to `"internal error (request <id>)"`. The full chain is
  logged with `tracing::error!`.
- Numbers follow the allocation table in 00.

Codes this plan raises (2xxx live in `metor-ci-auth`; all are registered in 01):

| Code | Name | HTTP | When / `details` |
|---|---|---|---|
| 2001 | `unauthenticated` | 401 | missing or malformed bearer, bad signature, unknown root |
| 2002 | `token_expired` | 401 | TTL check failed (D32, D31) |
| 2003 | `token_scope_invalid` | 401 | job context names an unowned or terminal job |
| 2004 | `forbidden` | 403 | policy denial (admins see the failing check) |
| 2005–2008 | `token_malformed`, `key_file_invalid`, `mint_invalid`, `key_exists` | — | local (CLI, runner, startup) |
| 3001 | `bad_request` | 400 | malformed JSON or query |
| 3002 | `if_match_mismatch` | 400 | If-Match ≠ body version |
| 3003 | `filter_not_watchable` | 400 | watch with a filter the hub can't evaluate |
| 3004 | `not_found` | 404 | unknown id, name or task key |
| 3005 | `version_conflict` | 409 | `{expected, current}` |
| 3006 | `already_exists` | 409 | `(type,name)` unique violation `{id}` |
| 3007 | `job_not_terminal` | 409 | job delete |
| 3008 | `job_has_dependents` | 409 | job delete `{ids}` |
| 3009 | `runner_busy` | 409 | runner delete `{ids}` |
| 3010 | `log_seq_conflict` | 409 | same seq, different content `{seq}` |
| 3011 | `log_seq_not_increasing` | 400 | within one append request |
| 3012 | `task_terminal` | 409 | log append after task end `{state}` |
| 3013 | `resync_required` | 410 | `since` < watermark `{oldest_seq}` (also a frame, close 4410) |
| 3014 | `payload_too_large` | 413 | `{limit_bytes}` |
| 3015 | `precondition_required` | 428 | PUT without `version` |
| 3020, 3021 | `migration_failed`, `bind_failed` | — | startup |
| 3090 | `internal` | 500 | bug or unexpected `DbErr` |
| 3091 | `unavailable` | 503 | DB down, retries exhausted, NOTIFY queue full, shutting down |
| 5205 | `config_invalid` | — | `[server]` validation (shared with 04/05) |

`token_malformed` arriving at the server is reported as `unauthenticated`.

## 12. Tests

**Harness.** `#[sqlx::test(migrations = false)]` provides a pool. `common::app(pool)` runs 01's
`Migrator::up`, wraps the pool with `SqlxPostgresConnector`, and generates a fresh root. HTTP
tests use `oneshot`; WebSocket tests use tokio-tungstenite. It is exported for plan 05's e2e
tests:
```rust
pub async fn spawn_test_server(pool: PgPool) -> TestServer;   // serves on 127.0.0.1:0 until dropped
pub struct TestServer { pub url: String, pub admin_token: String, /* root KeyPair, shutdown guard */ }
impl TestServer { pub fn mint(&self, role: Role, runner_name: Option<&str>) -> String; }
```
- **auth unit**: `mint_verify_roundtrip_each_role`, `mint_runner_requires_name`,
  `ttl_enforced_absent_by_default`, `attenuate_needs_no_root_key`,
  `attenuate_adds_24h_ttl_and_context`, `verify_rejects_other_root`, `key_files_roundtrip`,
  `error_codes_registered`.
- **pipeline**: `event_seq_equals_version_with_xid`, `stale_version_409_with_current`,
  `missing_version_428`, `if_match_mismatch_400`, `server_overwrites_timestamps`,
  `touch_cas_409`, `touch_no_version_no_event`, `noop_put_no_write_no_event`, `job_token_create_fills_parent`, `validation_failure_rolls_back`,
  `deadlock_retry`, `xid_assigned_before_nextval`, `error_body_code_name_message`.
- **deps**: `create_state_by_dep_state`, `dep_success_unblocks`, `allow_failure_dep_unblocks`,
  `failure_skips_transitive_closure`, `diamond_waits_for_both`,
  `concurrent_dep_finishes_unblock_once`, `create_racing_finish_never_stuck` (×200),
  `lock_order_stress_random_dag` (200 jobs, 100 concurrent finishes; no 40P01 escapes),
  `delete_with_dependents_409`, `runner_delete_busy_409`, `runner_self_fail_runner_error`,
  `runner_abandon_finalizes_and_propagates`.
- **cancel**: `cancel_pending_via_cancelled_skips_dependents`,
  `cancel_running_via_cancelling_then_derived`, `cancelling_on_pending_422`,
  `cancelled_on_running_422`, `cancel_racing_claim_one_409`.
- **concurrency**: `two_runners_racing_claim_one_200_one_409` (×100, Barrier),
  `concurrent_task_updates_serialize_with_cas`.
- **auth**: a table-driven `auth_matrix` crossing tokens with operations.
  - tokens: admin, user, runner A/B, job(A, j1), lying context, terminal job, expired, garbage, other root
  - operations: CRUD, claim, task update, cancel self/child/grandchild, runner create/touch,
    log append, watch
- **http_crud**: `runner_by_name_and_id`, `post_existing_runner_409`,
  `list_order_filters_pagination`, `list_as_of_then_watch_complete`,
  `derived_not_persisted`, `runner_list_online_filter`, `info_caller`, `queue_non_null_422`, `info_ok`, `healthz_ok_and_503`.
- **watch**:
  - `horizon_holds_back_until_lower_seq_commits`, `horizon_skips_rolled_back_seq`,
    `long_tx_stall_flags_health_then_releases`
  - `since_backfill_then_live_no_gap_no_dup`: 8 writers, 2000 updates, watcher joins midway.
    Received seqs are strictly increasing and equal the table's matching seqs.
  - `resync_below_watermark_4410`, `lagged_recovers`, `prev_state_filter_departures`,
    `heartbeat_advances_seq`, `listener_reconnect_catches_up`, `ws_close_1001_on_shutdown`,
    `unauthorized_rejected_before_upgrade`
- **logs**: `append_owner_ok`, `append_other_403`, `append_after_task_terminal_409`,
  `retry_idempotent`, `conflicting_retry_409`, `tail_streams_then_eof`,
  `tail_no_gap_concurrent_appends`, `job_delete_removes_logs`, `oversized_413`,
  `job_token_cannot_append`.
- **reaper**: `stale_runner_jobs_failed_runner_lost`, `heartbeat_after_scan_spares_job`,
  `reap_skips_dependents`, `two_reapers_single_sweep`, `prune_advances_watermark`.

## 13. Cross-plan notes

- **01**: `Actor::User`; `Actor::Job(n)` may cancel n or its direct children (both D51 forms)
  and create with `parent == n`. Abandon (D27) is flagged so the server applies
  `finalize_lost_job`. The xid/prev_state/watermark/GIN columns follow D52/D54, with
  `metor_version_seq` at `CACHE 1`.
- **02**: `ListResponse.as_of` / `X-Metor-Seq`; frames `CaughtUp` and `Chunk`; `ServerInfo.caller`.
- **04**: `auth keygen|mint|inspect` call `metor_ci_auth`; `serve` dispatches to `metor_ci_server::serve`.
- **05**: `attenuate_for_job`; flush logs before the final task PUT; heartbeat with the current
  version; e2e via `spawn_test_server`.

## 14. Milestones

Each milestone ends with `just test` green and clippy clean.

1. **M0** Skeleton: `serve`, config, tracing, auto-migrate, `/healthz`, shutdown, error
   registry wiring.
2. **M1** Pipeline + model layer with a direct Actor. *Accept:* `pipeline` and the claim race
   pass at the model level.
3. **M2** Auth crate + HTTP CRUD + `/info`. First confirm the biscuit-auth 6.0 APIs
   (`context()`, `UnverifiedBiscuit::append`, PEM) or use the fallbacks. *Accept:* `auth*`,
   `http_crud` and `concurrency` pass.
4. **M3** Propagation + cancel forms. *Accept:* the `deps` stress test passes 10 runs in a row.
5. **M4** Watch hub. *Accept:* the horizon and gap tests pass 20 runs in a row.
6. **M5** Logs.
7. **M6** Reaper + pruner. *Accept:* with two replicas, only one sweeps.
8. **M7** e2e with 02's client: register → claim → tasks → logs → success → dependent
   unblocked. *Accept:* the 04/05 suites run against `spawn_test_server`.

**Acceptance:**
- Every transition (00 + D27 + D51) is enforced and tested.
- No write bypasses `db::Tx`.
- Watchers resume exactly once, in order, with no global lock.
- Claim races have exactly one winner.
- No job stays blocked after its dependencies are terminal.
- Every error carries a registered code.

## Resolved decisions

All earlier open questions are settled: Q1 → D25, Q2 → D44.9, Q3 → D26, Q4 → block
context + `job_scope` check, Q5 → D30, Q6 → D44.10, Q7 → D32, Q8 and Q10 → D41, Q9 → D44.6,
NQ1 → D50. Cancel forms follow D51. No open questions remain.

## Issues still open in 00-overview.md

1. **Runner offline (D36) is derived and never evented.** Watchers learn it only from reads or
   from reaper failures.

D52 resolved the D25 wording, D56 the key path, and the superseded-rows note covers the stale
sketches.

## Implementation notes from plan 02 (added during implementation)

- **Exchange scenarios.** `metor_ci_types::api::fixtures` (feature `fixtures`) holds 12 scenarios
  and the matcher. Run each against a fresh `#[sqlx::test]` database through the `Router`: call
  `Request::resolve(&caps, |spec| …)`, where the callback returns `Bearer <biscuit>` for `admin`,
  `user` and `runner:<name>`. Then call `Response::check(status, &lowercase_headers, &body, &mut caps)`;
  an empty 204 body is `null`. See `tests/fixtures/api/exchanges/README.md`.
- **Delete errors.** `validate_job_delete` returns violations. Map them to the §4 wire details:
  `job_not_terminal{state}` and `job_has_dependents{ids}`. Scenario 09 checks this.
- **TLS.** The workspace uses only rustls with aws-lc-rs. sqlx uses `tls-rustls-aws-lc-rs`, and
  sea-orm uses plain `runtime-tokio`, because sea-orm's `runtime-tokio-rustls` pulls in `ring`.
  Don't re-enable `ring`: with two providers compiled in, rustls panics unless one is installed
  explicitly.

## Implementation notes from plan 03 itself (corrections found while building)

- **§7.2 delivery has no held-back buffer.** Fetching from `max(cursor, buffer.last)` can skip a
  lower seq that commits after a higher one was buffered. The loop instead reads exactly
  `(cursor, safe]` once the horizon has advanced.
- **§7.3 heartbeats use a `sent` watermark.** `head` is stored *before* broadcast, so a heartbeat
  at `max(last, head)` could jump past events still queued in `rx`. The hub keeps a second
  watermark, `sent`, stored after broadcast. A heartbeat drains `rx`, then advances to `sent`.
- **Startup:** `subscribe` waits up to 10 s for the hub's first horizon, then returns 503, so an
  early subscriber never sees `head = 0`. When `since > head`, backfill is skipped rather than
  clamped.
- **Reaper/pruner advisory locks** run on a dedicated connection. If unlocking fails, that
  connection is closed instead of returned to the pool, so a lock can't leak.
- **Auth liveness:** the `Authed` extractor rejects expired or scope-invalid tokens (2002/2003)
  before any handler code. Otherwise `/info` would answer them 200, and a PUT to a missing object
  would answer 404 instead of 401.
- **Known gap (contract):** `events.prev_state` holds only `state`, so filtered watches deliver
  deletes regardless of `parent`/`name` filters (a superset; never a miss).
