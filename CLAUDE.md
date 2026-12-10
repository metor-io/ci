# metor-ci

A minimal CI system in Rust, built around one primitive, the **job**: a DAG of tasks that
runners claim and execute. Jobs spawn jobs instead of matrices or templating. Read `DESIGN.md`
for the idea and `plans/` for how it is built.

## Working with the user

- **The user makes the consequential design decisions.** `plans/00-overview.md` holds the
  binding decision log (D1–D229). Check it before proposing anything. When a choice it doesn't
  settle has real consequences (wire formats, schema, config keys, UX direction, durability),
  ask, offering a recommended option, rather than deciding inline. They often pick the option
  you didn't recommend, so the question is worth asking. Record small choices you make yourself
  in the relevant plan's implementation notes.
- **Large chunks, few test runs.** Iterate with `cargo check`; run tests, clippy and builds once
  per chunk of work, not after every edit.
- **Commits** end with a `Co-Authored-By:` trailer. Never push without being asked.

## Layout

| Crate | What it is |
| --- | --- |
| `metor-ci-types` | Shared model and API types, the error-code registry, wire fixtures. Builds for wasm. |
| `metor-ci-auth` | Ed25519 root key and token minting/verification. |
| `metor-ci-server` | The API server (axum + sqlx/Postgres), watch streams, reaper. Optional `web` feature embeds the GUI. |
| `metor-ci-client` | Typed HTTP and watch client. Builds for wasm (the GUI uses it). |
| `metor-ci-cli` | CLI commands and config. |
| `metor-ci-runner` | Claims jobs, runs tasks with the local executor, streams logs. |
| `metor-ci` | The single binary: `serve`, `runner start`, and the CLI. |
| `metor-ci-web` | The web GUI: a gpui app built for the browser with gpui_platform_web. |

`plans/01`–`23` describe each piece. Each ends with implementation notes on what was built and
where it deviated from the plan.

## Commands

Everything runs inside `nix develop`. It provides the toolchain (stable 1.100, with the wasm32
target), Postgres 17, MinIO, just, cargo-nextest, wasm-bindgen-cli, binaryen and brotli.

```sh
just db-up          # dev Postgres on 127.0.0.1:54329, data in .dev/pg (DATABASE_URL is set by the shell)
just s3-up          # dev MinIO on 127.0.0.1:54330, data in .dev/minio (TEST_S3_* are set by the shell)
just test           # cargo nextest run --workspace (needs db-up and s3-up)
just check          # clippy -D warnings, plus a wasm32 check of types, client and web
just gen-errors     # after adding error codes: updates codes.lock and docs/errors.md
just web            # GUI bundle into dist/ (wasm-release profile, wasm-bindgen, wasm-opt, brotli/gzip)
just build-web      # just web, then cargo build -p metor-ci --features web
```

`nix build .#metor-ci` builds the binary with the GUI embedded (`.#metor-ci-web` is the bundle
alone), and `.#server-image` / `.#runner-image` / `.#minio-image` are OCI images (`nix/images.nix`).
`example/k8s/` deploys Postgres, MinIO, the server and runners to Kubernetes with kustomize, and its
`github/` overlay runs this repository's CI there (plan 12). The pipeline lives in `.ci/`:
`main.toml` runs `pipeline.py`, which creates the jobs through `metor_ci.py` (standard-library
Python). `python3 .ci/pipeline.py` outside a job prints them.

`example/` has a full single-machine setup (config, keys, sample jobs) and a README that walks
through it, including the GUI. `example/jobs/build-ci.toml` clones this repo and builds and tests
it as a metor-ci job.

**Testing notes:**
- Postgres tests use `#[sqlx::test]`, which creates a database per test. `.config/nextest.toml`
  runs them at most 4 at a time, because many wait on real-time deadlines and time out when
  database creation saturates a slow disk. It's not yet confirmed that 4 is low enough everywhere.
- Plain `cargo test` or `cargo build` rebuilds `target/debug/metor-ci` without the `web`
  feature. Run `just build-web` again before serving the GUI.
- Artifact tests need MinIO (`just s3-up`). `metor_ci_server::testing::test_store()` gives each
  test its own key prefix in the `metor-ci-test` bucket.
- Tests must not depend on `METOR_CI_*` variables: they're set inside every metor-ci task, so
  the suite has to pass when it runs as a CI job.
- Headless browsers can't render gpui_platform_web without a GPU. GUI changes are checked by the user in
  a real browser, and by `TestAppContext` tests against `spawn_test_server`.

## Code style

- **Rust Style Guide and API Guidelines.** No free-standing constructor functions: use `new`,
  `with_*`, `From`/`TryFrom`, or `Default`. Free functions that are really methods belong on the
  type. Take `&str`/`&[T]`/`impl AsRef<Path>`. Implement standard traits where they fit.
- **Simple and data-oriented.** No single-impl traits (except deliberate test seams such as the
  runner's `Executor`), forwarding wrappers, or unvaried generics. Prefer enums for closed sets,
  plain data over hidden state, and early returns over nesting.
- **Comments read like std docs.** Start with a one-line summary. Explain why, not what. No
  filler words, changelog comments or arrow shorthand. Every public item in a library crate gets
  a doc comment that says something useful. A decision reference (`D38`) is fine when it points
  to the rationale.
- **Errors** use thiserror plus miette, and every variant has its own globally registered code,
  `MCI-NNNN` (`metor_ci_types::codes`, modeled on metor-fsw's `framework_errors!`). Use
  `coded_diagnostic!`, not `#[diagnostic(code(..))]`. Allocate codes in the right range: 1xxx
  validation, 2xxx auth, 3xxx server/API, 4xxx runner, 50xx client, 51xx–52xx CLI/config. Never
  renumber, remove or reuse a code. Messages are lowercase with no trailing period.
- **Wire stability:** the golden fixtures in `crates/metor-ci-types/tests/fixtures/` and the
  insta snapshots pin the API. If one changes unexpectedly, something broke.

## The GUI and metor-gpui

- The GUI's shared building blocks (theme, `TextField`, tables, the graph and Gantt views,
  motion, selectable text, menus, Markdown) live in **`metor-gpui`**, a crate in the metor repo
  (`libs/metor-gpui` of github.com/metor-io/metor, on main since #82). This workspace pins it by
  git `rev` in the root `Cargo.toml`, now on branch `sphw/official-gpui`: main plus the
  Markdown element, plan 22's primitives, plan 24's edge routing and the official gpui. To change both at once, branch off metor's main, switch this to a `path`
  dependency on that checkout, then push the metor branch and bump the rev before committing
  here.
- **gpui** comes from our fork of zed-industries/gpui (github.com/metor-io/gpui, branch `metor/main`)
  at the rev metor pins. The
  `[patch.crates-io]` chain in the root `Cargo.toml` is copied from metor's. Bump them together.
- **The look follows metor-panel** (`libs/metor-panel` in metor, and its `STYLE.md`): theme
  colors only, `CONTROL_RADIUS` 4, cards and dialogs 6, pills 3 with an accent border and dimmed
  fill. Nested corners stay within the outer radius minus the padding. Motion respects
  `MotionPreference`. Match the panel rather than inventing new styles.
- **The UI reference is Buildkite.** For example, filters live in a popover behind a Filter
  button and in right-click menus, not in an always-visible bar.

## Open threads

- **metor-gpui branch:** plan 22's primitives (`Pill`, `PageHeader`, `Toasts`, the allowed
  tone, the fitted switch whose knob now nests, D229) are on metor branch
  `sphw/gpui-ui-polish`, which isn't on metor's main yet.
- **Bundle size:** the GUI is 24 MB of wasm (5.3 MB with brotli), about 14 MB of it metor-gpui's
  Nerd Font files. Loading fonts over HTTP or subsetting them is an open question.
- **Open GUI questions:**
  - a child count on `JobDerived`, so rows without children don't show an expand arrow
  - whether log tails should report reconnects in the banner
  - a row-click hook on metor-gpui's `Table`
  - making job metadata and table cells selectable
- **ANSI colors in logs:** the viewer renders them, but tools turn color off when their output
  isn't a terminal. Jobs set `CARGO_TERM_COLOR=always` themselves today. Whether the runner
  should force color by default, or run tasks in a PTY, is undecided.
- **Nix:** the flake builds `metor-ci`, `metor-ci-web` and the two images with crane. The
  `checks` (clippy, non-DB tests) haven't been run since the source filter changed.
- **Known test issues:**
  - `just check` currently fails on existing `clippy::result_large_err` warnings in
    `metor-ci-types` and `metor-ci-server`.
  - Some runner e2e and server watch tests are timing-sensitive under heavy disk or CPU load.
