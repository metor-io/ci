# metor-ci example

A single-machine setup: one API server, one local runner, and the CLI, all configured by
[`config.toml`](config.toml). Run every command from the **repository root**, because the
config's paths (`example/keys/…`, `example/work`) are relative.

## 1. Build and start Postgres

```sh
nix develop                      # toolchain, Postgres 17, just
cargo build -p metor-ci
export PATH="$PWD/target/debug:$PATH"
export METOR_CI_CONFIG="$PWD/example/config.toml"
just db-up                       # Postgres on 127.0.0.1:54329, database metor_ci
```

## 2. Keys and tokens

The root key signs every token. The server only needs the public half.

```sh
metor-ci auth keygen --out-dir example/keys
metor-ci auth mint --role admin --private-key example/keys/root.key > example/keys/admin.token
metor-ci auth mint --role runner --runner-name local-1 --private-key example/keys/root.key > example/keys/runner.token
chmod 600 example/keys/*.token
```

`--role user` mints a token for humans: they can create, read and cancel jobs but can't delete
anything. Add `--ttl 30d` to make a token expire.

## 3. Start the server and a runner

In two terminals (both with `METOR_CI_CONFIG` and `PATH` set as above):

```sh
metor-ci serve            # migrates the database on startup
metor-ci runner start     # registers as "local-1" and starts claiming jobs
```

Check that they're up:

```sh
curl -s localhost:8420/healthz
metor-ci runner list
```

## 4. Run jobs

```sh
metor-ci job run --follow -- echo hello                 # one task, streams logs, exits with the job's result
metor-ci job run --wait -c 'echo a shell line; exit 3'  # -c takes a shell line; exits 20 (failed)
metor-ci job run --wait -- 'echo a shell line; exit 3'  # a lone argument after -- is a shell line too

metor-ci job create -f example/jobs/hello.toml --follow
metor-ci job create -f example/jobs/diamond.json --follow   # a DAG; lint may fail without failing the job
metor-ci job create -f example/jobs/fan-out.toml --follow   # a task that spawns child jobs
```

Inspect and control them:

```sh
metor-ci job list
metor-ci job get <id>
metor-ci job logs <id> <task> --follow
metor-ci job watch <id>
metor-ci job cancel <id>
```

Exit codes for `--wait` and `--follow`: `0` succeeded, `20` failed, `21` cancelled, `22` skipped.

## GUI

The server can serve the web GUI from `/` (D66). Build the bundle, then the binary with the
`web` feature, which embeds `dist/`:

```sh
just web                          # wasm bundle into dist/ (wasm-bindgen, wasm-opt, gzip/brotli)
cargo build -p metor-ci --features web
metor-ci serve                    # same config as above
```

Open <http://127.0.0.1:8420/> and paste a token: `cat example/keys/admin.token`, or mint a user
token with `metor-ci auth mint --role user --private-key example/keys/root.key`. The token is kept
in the browser's `localStorage`; Settings replaces or clears it. Every page has its own URL, such
as `/jobs/42/tasks/build#L120`, so links can be shared.

Keys: `g j` / `g r` / `g s` open jobs, runners and settings; `/` focuses the job filters or the
open log's find; `j` / `k` move through jobs or tasks; `enter` opens; `esc` closes find, a side
panel or a dialog.

## Notes

- **Child jobs need capacity.** A task that waits for its own child (`metor-ci job run --wait`
  inside a job) holds a runner slot while the child needs another. With
  `max_concurrent_jobs = 1`, that deadlocks. Prefer `depends_on` for ordering between jobs.
- **Tasks inherit the runner's environment**, minus every `METOR_CI_*` variable and anything in
  `env_strip`. The runner then injects `CI=true`, `METOR_CI_JOB_ID`, `METOR_CI_TASK_KEY`,
  `METOR_CI_WORKDIR`, `METOR_CI_API_URL` and a job-scoped `METOR_CI_TOKEN`. That token can create
  child jobs and cancel its own job or its children, and stops working once the job finishes.
- Work dirs of failed jobs are kept under `example/work/jobs/<id>` for debugging (up to
  `max_kept_work_dirs`).
- `example/keys/` and `example/work/` are git-ignored.
