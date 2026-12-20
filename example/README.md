# metor-ci example

For Postgres, the server and runners in Kubernetes pods instead, see [`k8s/`](k8s/README.md).

A single-machine setup: one API server, one local runner, and the CLI, all configured by
[`config.toml`](config.toml). Run every command from the **repository root**, because the
config's paths (`example/keys/…`, `example/work`) are relative.

## 1. Build and start Postgres and MinIO

```sh
nix develop                      # toolchain, Postgres 17, MinIO, just
cargo build -p metor-ci
export PATH="$PWD/target/debug:$PATH"
export METOR_CI_CONFIG="$PWD/example/config.toml"
just db-up                       # Postgres on 127.0.0.1:54329, database metor_ci
just s3-up                       # MinIO on 127.0.0.1:54330, bucket metor-ci, for job artifacts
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
metor-ci job create -f example/jobs/wide-family.toml       # a wide family, for the graph's edge routing
metor-ci job create -f example/jobs/outputs.toml --follow   # a file and a JUnit report, for the Artifacts and Tests tabs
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

## 5. The web GUI

The server can embed the web GUI and serve it from `/`. It's a gpui app compiled to wasm, so it
needs a browser with WebGPU or WebGL2 and a real GPU (headless browsers usually render nothing).

**Before you start:** `metor-gpui` is a path dependency on a checkout of the metor repo at
`../metor/metor-gpui-wt/libs/metor-gpui` (branch `metor-gpui`) until that branch lands upstream.
Make sure that checkout exists, or the build fails to resolve the crate.

Build it, inside `nix develop` (it provides the wasm32 target, `wasm-bindgen`, `wasm-opt` and
`brotli`):

```sh
just build-web    # `just web` (wasm bundle into dist/), then `cargo build -p metor-ci --features web`
```

`just web` takes a few minutes on a cold build. The bundle is about 22 MB of wasm, served as
4.8 MB with brotli.

Then start the server as in step 3. It serves the GUI next to the API:

```sh
metor-ci serve
```

Open <http://127.0.0.1:8420/> and paste a token: `cat example/keys/admin.token`, or mint a user
token with `metor-ci auth mint --role user --private-key example/keys/root.key`. The token is kept
in the browser's `localStorage`; Settings replaces or clears it. Every page has its own URL, such
as `/jobs/42/tasks/build#L120`, so links can be shared. Run some jobs from step 4 to have
something to look at.

Keys: `g j` / `g r` / `g s` open jobs, runners and settings; `/` focuses the job filters or the
open log's find; `j` / `k` move through jobs or tasks; `enter` opens; `esc` closes find, a side
panel or a dialog.

**Troubleshooting**

- *A "web GUI is not built into this server" page:* the binary was built without the `web` feature. A plain
  `cargo build` or `cargo test` rebuilds `target/debug/metor-ci` without it, so run
  `just build-web` again before serving.
- *Blank page:* open the browser console. A wgpu error means the browser has no usable WebGPU or
  WebGL2 backend; try another browser or enable hardware acceleration.
- *Changes to the GUI don't show up:* `index.html` is served `no-cache` and the wasm has a
  content-hashed name, so a reload is enough once `just build-web` has run.

## 6. Signing in with GitHub, Entra ID, or OIDC

Users can sign in through an identity provider instead of pasting a static token. The server
signs session tokens with a delegated session key backed by a root-signed certificate, so the
server never needs access to `root.key`.

```sh
# The server's session key, and a root-signed certificate for it, capped at the user role.
metor-ci auth keygen --session --out-dir example/keys
metor-ci auth delegate --private-key example/keys/root.key \
    --session-pub example/keys/session.pub --max-role user > example/keys/session.cert
```

Uncomment `session_key_path`, `session_cert_path`, and `public_url` in `example/config.toml`
and restart the server. Then configure an identity provider and role bindings via the CLI or
the **Access** page in the web GUI:

```sh
cat > /tmp/github.json <<'JSON'
{"name": "github", "kind": "github", "display_name": "GitHub", "client_id": "<OAuth app client id>"}
JSON
metor-ci identity-provider create -f /tmp/github.json   # prints the callback URL to register
metor-ci identity-provider secret set github            # the OAuth app's client secret

cat > /tmp/core.json <<'JSON'
{"name": "core", "provider": "github", "subject": {"kind": "group", "id": "metor-io/core"},
 "grant": {"role": "user", "rights": [{"op": "update", "resource": "queue", "name": "bench-*"}]}}
JSON
metor-ci role-binding create -f /tmp/core.json
```

A GitHub user is bound with `{"kind": "user", "login": "sphw"}`: the server looks the login up
and stores the numeric id, which is what matches, so a renamed login can't be taken over.
`{"kind": "email", "email": "…"}` matches a verified primary email instead.

For GitHub, create an OAuth app whose callback URL is
`http://127.0.0.1:8420/auth/github/callback`. Entra ID takes `"kind": "entra"` with the tenant id,
and other providers `"kind": "oidc"` with their issuer URL.

The sign-in page now displays a **GitHub** button (token sign-in moves behind **Use a token or
custom server**), and `metor-ci auth login` signs the CLI in through the browser. Use
`metor-ci role-binding test github --attempt <id>` to inspect which bindings matched a sign-in
attempt, and `metor-ci session list` / `session revoke` to manage active sessions. **Sign out**
in Settings revokes the session on the server as well.

## 7. Specs

A **spec** is a named Starlark program that builds jobs. Its `main` function declares typed
inputs, and each run receives a sequential number per spec (e.g. `release #3`).

```sh
metor-ci spec apply -f example/specs/release.star
metor-ci spec get release                        # its inputs
metor-ci spec run release -a ref=main --wait      # asks for missing inputs in a terminal
metor-ci spec runs release
metor-ci spec rerun release 1                     # the same jobs again, as a new run
metor-ci spec cancel release 1                    # cancel its unfinished jobs
metor-ci spec check -f example/specs/release.star -a dry_run=true   # evaluate locally
```

Specs, jobs, webhooks, and queues belong to a **project**. Everything above was created in the
`default` project. CLI commands resolve the active project in order: `--project`,
`$METOR_CI_PROJECT` (set automatically inside tasks), the active context's `project`, and
finally `default`:

```sh
metor-ci project create fsw --description "Flight software"
metor-ci -p fsw spec apply -f example/specs/release.star   # the same name, in another project
metor-ci spec run fsw/release -a ref=main                  # or name the project in the reference
metor-ci project list                                      # * marks the current project
metor-ci job list --all-projects                           # with a PROJECT column
```

A webhook in project `fsw` takes deliveries at `/hooks/fsw/{name}`.

In the GUI, the **Specs** page lists them, and a spec's **Run** button opens a dialog built
from its inputs. Webhooks run specs too: a webhook names a spec, and a Starlark `args` turns
the delivery into its arguments. [`docs/starlark.md`](../docs/starlark.md) lists the
builtins.

## 8. Contexts and private CAs

The CLI stores server configurations as **contexts** in its config file. Each context holds a
server URL, token, default project, and optional trusted CA. This example's `[cli]` section
defines one context named `local`. `auth login` and `auth save-token` create or update a
context and make it active:

```sh
metor-ci auth login --api-url https://ci.internal:8443          # a context named ci.internal:8443
metor-ci auth save-token --context prod --api-url https://ci.example.com < prod.token
metor-ci context list                    # * marks the current one
metor-ci context use local
metor-ci --context prod job list         # one command against another server
```

When the server's certificate comes from a CA this machine doesn't trust, `auth login` and
`auth save-token` show the CA and its SHA-256 fingerprint and ask whether to trust it. A
trusted CA is saved into the context and trusted next to the system's. Scripts pass the
fingerprint instead: `--trust-ca sha256:…`. `--ca-cert ca.pem` or `METOR_CI_CA_CERT` trusts a
PEM file for one command, and a runner's `ca_cert` trusts one for the runner and its tasks.

The config file holds tokens, so the CLI writes it with mode 0600. Settings from before
contexts (`api_url`, `token_path` and `project` in `[cli]`, and a token saved by `auth login`)
move into a context named `default` the first time the CLI runs.

## 9. ID tokens for clouds and secret stores

A running job can ask the server for a short-lived OIDC **ID token** and trade it with AWS,
GCP, Azure or Vault for credentials, so no cloud secret lives in metor-ci (plan 23). The server
signs the tokens with its own RSA key and publishes the public half at
`{public_url}/.well-known/jwks`.

```sh
metor-ci auth keygen --oidc --out-dir example/keys
```

Uncomment `public_url` and `[server.oidc]` in `example/config.toml` and restart the server. Then,
inside any task:

```sh
metor-ci oidc token --audience sts.amazonaws.com            # prints the JWT
metor-ci oidc token -o json | jq .claims                     # what it says about the job
```

Its `sub` is `project:<project>:spec:<spec or none>:trigger:<manual|webhook|gate>[:<name>]`,
and its claims name the project, the spec run and its args, the root job's trigger and creator,
and the runner, each with an id. A project can build `sub` from other claims:

```sh
metor-ci project update ci --id-token-sub project_id,spec_id,run_trigger,run_args.branch
```

`metor-ci oidc list --job 42` (or `job get 42`) shows which tokens a job was issued, and
`metor-ci oidc jwks` prints the key set for providers that take an upload.
[`docs/id-tokens.md`](../docs/id-tokens.md) has trust policies for AWS, GCP, Azure and Vault, and
what to match on.

## Notes

- **A parent waits for its children.** When a job's tasks finish while child jobs it created are
  still running, it shows `waiting` and holds no runner slot. It ends once they do: `failed`
  (a child job failed) if any child failed or was cancelled, unless the child has
  `allow_failure`. Cancelling a job cancels its children too. There's no need to block a task on
  its children; a task that does (`metor-ci job run --wait` inside a job) holds its slot while
  the child needs another, which deadlocks with `max_concurrent_jobs = 1`. A child can't
  `depends_on` its own parent, which waits for it.
- **Tasks inherit the runner's environment**, minus every `METOR_CI_*` variable and anything in
  `env_strip`. The runner then injects `CI=true`, `METOR_CI_JOB_ID`, `METOR_CI_TASK_KEY`,
  `METOR_CI_WORKDIR`, `METOR_CI_API_URL` and a job-scoped `METOR_CI_TOKEN`. That token can create
  child jobs and cancel its own job or its children, and stops working once the job finishes.
- Work dirs of failed jobs are kept under `example/work/jobs/<id>` for debugging (up to
  `max_kept_work_dirs`).
- `example/keys/` and `example/work/` are git-ignored.
