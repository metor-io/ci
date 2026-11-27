# Plan 07: GUI support in the API, server and client

**Decisions:** D66, D67, D68, D78, D79. Independent of plan 06, so it can run in parallel.

This plan covers everything the web GUI (plan 08) needs from the existing crates. Every change
also benefits the CLI.

## 1. Terminal job states keep the runner and start time (D78)

**Types** (`metor-ci-types/src/job.rs`): `Succeeded`, `Failed`, `Cancelled` and `Skipped` gain
two fields.

```rust
#[serde(default)] runner_id: Option<RunnerId>,
#[serde(default)] started_at: Option<DateTime<Utc>>,
```

Both are `None` when the job never ran, e.g. cancelled while pending, or skipped. `JobState`
gains `ran_by() -> Option<RunnerId>` (the owner in any state) and `started_at()`.

**Stamping** (`stamp.rs`): the server copies `runner_id` and `started_at` from the old state
whenever a job becomes terminal, overwriting whatever the client sent, as D62 does for tasks:
- from `Claimed`: runner only; `started_at` is `None`
- from `Running`/`Cancelling`: both fields. Cancelling carries the owner, and `started_at` comes
  from the last `Running` (see the open point below).

`Job::finalize_lost` and `reconcile` paths set the same fields.

> Open point for implementation: `Cancelling` does not carry `started_at` today. Either
> `Cancelling` gains `started_at: Option<…>` (copied from `Running`), or the job's start is
> recovered from the earliest task `started_at`. The plan prefers adding it to `Cancelling` (one
> more field, exact value). Record the outcome as an implementation note.

**Validation:** clients can't set these fields directly; the stamped values win. Validation
ignores them as it ignores other server-stamped times.

**Wire:**
- The golden fixtures and exchange scenarios gain the fields. That intentional fixture change
  is reviewed in one commit.
- Old rows deserialize with `None` because of `serde(default)`, so no data migration is needed.

**Query:** `JobFilter.ran_by: Option<RunnerId>` matches `payload->'state'->>'runner_id'` in any
state.
- A new expression index `objects_job_runner` on `((payload->'state'->>'runner_id')::bigint)
  WHERE type = 'job'` (migration).
- The existing `runner_id` filter, meaning the owner of an active job, stays as it is.

## 2. New job filters (D79)

`JobFilter` gains:
- `root: Option<bool>`: `true` is `payload->'parent' IS NULL` (JSON null), `false` is the
  opposite.
- `depends_on: Option<JobId>`: `payload->'depends_on' @> $1::jsonb`. It must repeat the D54 GIN
  index predicate verbatim, as the dependents queries do.

**Watch:** `hub::filter` gains the same fields and checks them on both sides (D26
old-or-new). `depends_on` and `parent` never change after create, so one side is enough.

**Fix the known delete gap at the same time:** today filtered watches deliver deletes no matter
what the `parent`/`name` filters are.
- Delete events carry `prev_state` only, so the hub keeps a small per-subscription set of ids it
  has delivered and passes a delete only for ids in that set.
- The set is bounded by the subscription's matches, and the subscription's snapshot seeds it.
- Document this as an implementation note in plan 03 §7.

**Client and CLI:**
- `metor-ci job list` gains `--root`, `--depends-on <id>` and `--ran-by <runner>`. The runner
  name resolves to an id as `--runner` already does.
- Insta snapshots for `--help` change, intentionally.

## 3. WebSocket auth by subprotocol (D67)

- **Requests:** the `Authed` extractor accepts the token from either
  1. `Authorization: Bearer <t>` (unchanged), or
  2. on WebSocket upgrades only, a `Sec-WebSocket-Protocol` entry `bearer.<t>`, next to
     `metor-ci.v1`.
- **Token encoding:** biscuit base64 is URL-safe (`-_`, no padding), so it is a valid
  subprotocol token. Check this in a test.
- **Responses:** the server must echo exactly one offered protocol, so watch and log upgrades
  respond with `metor-ci.v1` when it was offered. The `bearer.*` entry is never echoed or logged.
- **Precedence:** if both are present, the header wins.
- **Errors:** same as the header path, 401 before the upgrade. Browsers only see a failed
  connection, so the GUI first checks the token with `GET /info`.
- **Token expiry in `/info`:** `ServerInfo` gains `token_expires_at: Option<DateTime<Utc>>`, which is the TTL check the extractor already reads, or `None` when there is no TTL. Settings shows it. This is an additive wire change, so the fixture is updated.
- **Tests:** auth matrix rows for the subprotocol path. A wrong protocol list is rejected, and
  the token is redacted in traces.

## 4. A wasm-capable `metor-ci-client` (D68)

- **Targets:** it builds for `wasm32-unknown-unknown` (`cargo check --target wasm32…` in `just
  check`).
- **HTTP:** reqwest on both targets. On wasm it uses fetch; there are no request timeouts, so
  the client wraps calls in its own timer where it needs one.
- **WebSocket:** a private `ws` module with two backends selected by `cfg(target_family =
  "wasm")`:
  - native: tokio-tungstenite, unchanged
  - wasm: `web_sys::WebSocket` wrapped as a `Stream<Item = Message>` and `Sink` (or
    `gloo-net`'s websocket if it fits; prefer it if it is maintained). It offers the
    `["metor-ci.v1", "bearer.<token>"]` subprotocols.
- **Time and spawning:** `Backoff::sleep` and retry timers use `web_time::Instant` plus a timer
  shim (`tokio::time::sleep` natively, `gloo-timers` on wasm). The client never spawns; callers
  drive its futures (the GUI through gpui's executor).
- **Features:** the native-only dependencies (tokio-tungstenite, tokio rt, rustls) sit behind
  `cfg(not(target_family = "wasm"))` target dependency tables, not cargo features.
- **Tests:** the existing suite runs natively. A wasm build check runs in `just check`. Optional
  later: `wasm-bindgen-test` in headless Chrome for the WebSocket backend.

## 5. Serving the GUI (D66)

- **Route:** the server router gains a fallback service for any path outside `/api`, `/healthz`
  and `/metrics`.
- **`web` cargo feature of `metor-ci-server`** (enabled by `metor-ci`'s `web` feature):
  - `rust-embed` embeds `$METOR_CI_WEB_DIST`, default `<workspace>/dist`.
  - Files are served with correct content types: `application/wasm`, `text/javascript`,
    `font/ttf`, and so on.
  - Content-hashed files get `Cache-Control: public, max-age=31536000, immutable`; `index.html`
    gets `no-cache`.
  - Precompressed `.br` and `.gz` siblings are served when the request accepts them.
  - Paths with no file and no extension serve `index.html` (path routing). Missing paths with
    an extension get 404.
- **Without the feature:** `/` returns a small HTML page saying the GUI isn't built and pointing
  at `just web`. Other non-API paths get 404.
- **No CORS:** same origin only. `server.cors_origins` can come later if separate hosting is ever
  needed.
- **Tests:** a fallback test with a fixture dist dir (feature on); content types; SPA fallback
  for `/jobs/42`; that `/api/v1/nope` still returns the JSON 404 and not `index.html`.

## 6. Build plumbing

- **`just web`:**
  - `cargo build -p metor-ci-web --target wasm32-unknown-unknown --release`
  - `wasm-bindgen --target web --out-dir dist`
  - `wasm-opt -Oz` when available
  - copy `index.html`, fonts and the icon
  - write content-hashed names
- **`just build-web`:** `just web`, then `cargo build -p metor-ci --features web`.
- **Flake:**
  - add the wasm32 target to the rust-overlay toolchain
  - add `wasm-bindgen-cli`, pinned to the `wasm-bindgen` crate version, and `binaryen`
  - add a `packages.metor-ci-web` derivation (crane) that the `metor-ci` package uses when built
    with web
- **CI:** `just check` gains the wasm check for `metor-ci-types` and `metor-ci-client`.

## 7. Milestones

1. **D78:** types, stamping, fixtures, `ran_by`, index and CLI flag.
2. **D79:** filters, hub filter, the delete-gap fix, and CLI flags.
3. **WebSocket subprotocol auth.**
4. **wasm client.**
5. **Static serving and build plumbing.** It uses a placeholder `dist/` until plan 08's crate
   exists.

The full suite passes after each milestone. Wire changes (1, 2) are reviewed as fixture diffs.

## 8. Implementation notes

**Milestone 1 (D78).**
- **`Cancelling.started_at`:** added, as the plan preferred: `started_at: Option<DateTime>`,
  copied from `Running` (`None` when cancelled while claimed). Finished states then copy both
  fields from whatever state they replace through one helper, `JobState::inherit_run`, used by
  stamping, `derive_result` and `finalize_lost`.
- **Accessors:** `JobState` gained `ran_by()`, `started_at()` and also `finished_at()`, which
  mirrors `TaskState` and serves the CLI.
- **No migration:** the init migration already has `objects_job_runner` on exactly
  `((payload->'state'->>'runner_id')::bigint) WHERE type = 'job'`, so `ran_by` uses it as is.
- **`runner_id` keeps its meaning:** finished jobs now carry `runner_id`, so the existing
  `runner_id` filter, both the list SQL and the watch filter, also requires a claimed, running or
  cancelling state.
- **CLI:** `job get` and `job list` show the runner of finished jobs (`ran_by`), and `job get`
  shows `started` for them.

**Milestone 2 (D79).**
- **`root`:** `(payload->>'parent')::bigint IS [NOT] NULL`, which the parent index covers.
- **`depends_on`:** the D54 GIN index covers non-terminal jobs only, so repeating its predicate
  verbatim would hide finished dependents. That conflicts with the watch semantics ("never
  changes") and plan 08's downstream view. Resolved with the user: migration
  `m20261127_000002_depends_on_all` adds `objects_job_depends_on_all`, a GIN index
  (`jsonb_path_ops`) on `payload->'depends_on'` for every job (`WHERE type = 'job'`, no state
  predicate). The filter is plain `payload->'depends_on' @> jsonb_build_array($1)`, and
  `db_depends_on_filter_uses_full_index` checks with EXPLAIN that it can use the new index. The
  D54 partial index stays for the readiness and delete-guard queries.
- **Watch filter:** it now holds the typed `JobFilter`/`RunnerFilter` and separates state
  criteria (D26 old-or-new) from fixed criteria (`parent`, `root`, `depends_on`, `name`).
- **Delete gap:** see the note in plan 03 §7.4. The "snapshot" that seeds the set is the list
  query run at subscribe time, since the hub never sees the client's list. Deletes of ids not in
  the set fall back to the object's last stored payload in `events`; if that was pruned, the
  delete is delivered.
- **CLI:** the flag is `--root[=false]`, and `--depends-on <ID>` is added. The repo has no
  `--help` insta snapshots, so the CLI e2e test covers the flags instead.

**Milestone 3 (D67).**
- **Padding:** biscuit's base64 is URL-safe but **padded** (`=`), and `=` is not valid in a
  subprotocol. `bearer_protocol` drops the padding and `token_from_protocol` restores it (both in
  `metor_ci_types::api::headers`), and the auth test checks the alphabet.
- **Rejected lists (401):** a bearer entry without `metor-ci.v1`, or two bearer entries. Plain,
  non-upgrade requests never read the subprotocol.
- **Redaction:** `Authorization` and `Sec-WebSocket-Protocol` are marked sensitive through
  tower-http's `SetSensitiveRequestHeadersLayer`. A test captures `trace`-level output and checks
  that the token is absent.
- **Fixture:** `info/server_info.json` is new; there was no `ServerInfo` fixture before.

**Milestone 4 (D68).**
- **web-sys, not gloo-net:** the browser backend uses `web_sys::WebSocket` directly. It needs no
  new dependency (web-sys, js-sys and wasm-bindgen were already in the lockfile through reqwest),
  and gloo's maintenance after the rustwasm org wound down is unclear.
- **Read-only socket:** the backend is a `Stream` of frames, with no `Sink`. The client never
  sends on watch or tail sockets, and browsers answer pings themselves.
- **Timers:** `time::sleep` is tokio natively and `setTimeout` on wasm, and `time::timeout` is
  built on it. No `Instant` is needed, so `web_time` isn't used. Backoff jitter uses
  `Math.random` on wasm, which avoids configuring a getrandom backend.
- **HTTP timeouts on wasm:** reqwest's wasm `RequestBuilder::timeout` (AbortController) is set
  per request instead of wrapping calls in a timer.
- **`Send`:** returned streams no longer name `Send`. Native builds keep it through auto-trait
  leakage, and a test pins it.
- **Public API:** `Error::WebSocket` now wraps `Box<dyn Error + Send + Sync>` instead of
  `tungstenite::Error`.
- **Rejected upgrades in the browser:** they show up only as a closed socket. Resolved with the
  user: when a wasm watch or tail loses its connection before the first frame, the client calls
  `GET /info`. A 401 there ends the stream with that error (no more retries); any other result
  keeps the backoff. The decision is `ws::rejection`, unit-tested natively; native builds skip
  the probe, since the upgrade's own HTTP status is visible there.

**Milestone 5 (D66).**
- **Unknown API routes:** these now return a coded JSON `not_found` (`api_not_found`). Before,
  they got axum's empty 404.
- **Test seam:** `ServerConfig.web: WebAssets` is `#[serde(skip)]`, so it is not a config key.
  `Embedded` is the default; `Dir(path)` serves a bundle from disk and is what the tests use with
  `tests/fixtures/dist`.
- **build.rs** picks the embedded folder: `$METOR_CI_WEB_DIST`, else `<workspace>/dist`, else an
  empty bundle with a cargo warning. An empty bundle behaves like the feature being off.
- **Cache rules:** a file counts as content-hashed when it is named `<stem>-<at least 8 hex
  digits>.<ext>`, which is how `just web` names its output. Other files, `index.html` included,
  get `no-cache`.
- **Methods:** non-GET/HEAD requests to GUI paths get 405.
- **`just web`:** it fails with a clear message until `crates/metor-ci-web` exists. Its
  convention is that `index.html` names the bundle as `__METOR_CI_WEB_JS__` and
  `__METOR_CI_WEB_WASM__`, and `assets/` is copied unhashed.
- **Deferred:** `packages.metor-ci-web` (and a `metor-ci` package to use it) is left for plan
  08, because there is no crate to build yet and the flake has no `metor-ci` package today.
  `wasm-bindgen-cli` 0.2.130 is built with `buildWasmBindgenCli`, since nixpkgs stops at 0.2.118.
  `binaryen` and `brotli` are in the devshell.

**Questions answered by the user.**
1. **`depends_on` over finished jobs:** index them with a second, full GIN index; the D54
   partial index stays (see milestone 2).
2. **Seeding the delete-gap set:** no cap for v1 (plan 03 §7.4).
3. **Rejected browser sockets:** probe `GET /info` and stop on a 401 (see milestone 4).
