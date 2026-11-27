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
