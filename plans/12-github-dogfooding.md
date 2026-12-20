# Plan 12: Dog-fooding metor-ci on GitHub

**Status: in progress.** Decided: the server is public at `ci.metor.io` (GUI, API and
`/hooks/`), guarded by metor-ci tokens alone; statuses come
from a script reporter with a fine-grained PAT; the pipeline is `.ci/main.toml` running a
Python script that spawns the jobs, in the style of elodin's `.buildkite/`; only pushes run.
The §8 questions were settled with their recommendations.

metor-ci builds its own repository. A push to `metor-io/ci` reaches the metor-ci instance in
the local k3s cluster (`example/k8s`) through a Cloudflare Tunnel. A webhook turns it into a
small job that creates `.ci/main.toml` from the pushed commit; that job runs
`.ci/pipeline.py`, which creates the real jobs. A reporter posts each job's state back to the
commit as a GitHub status.

```
GitHub push ─▶ Cloudflare ─tunnel─▶ cloudflared pod ─▶ metor-ci-server  POST /hooks/github
                                                              │ webhook "github" (D91–D96)
                                                              ▼
                                    job "github": fetch $GITHUB_SHA, job create -f .ci/main.toml
                                                              │ child (D8)
                                                              ▼
                                    job "pipeline": fetch $GITHUB_SHA, python3 .ci/pipeline.py
                                                              │ children
                                                              ▼
                                    jobs "build", "web", ... on the runners
                                                              │ watched by
                                                              ▼
                        GitHub commit statuses ◀── github-reporter pod (job watch)
```

The three layers match Buildkite's: the webhook template is the pipeline's initial step
defined in Buildkite's UI, `.ci/main.toml` is `.buildkite/pipeline.yml`, and
`.ci/pipeline.py` is the dynamic generator it runs. Here the generator creates jobs through
the API instead of piping YAML to `buildkite-agent pipeline upload`.

Nothing needs a server or wire change. The pieces are Kubernetes manifests, a webhook
definition, the `.ci/` files, one CLI flag (§4.4) and a reporter (§5).

---

## 1. Layout

| Path | What it is |
| --- | --- |
| `.ci/main.toml` | The entry job, read from the pushed commit: check out, run `pipeline.py`. |
| `.ci/pipeline.py` | Composes the jobs for this commit and submits them. |
| `.ci/metor_ci.py` | Builders for jobs and tasks plus `submit()`, the counterpart of elodin's `buildkite.py`. Standard library only. |
| `.ci/steps.py` | Project helpers on top: `checkout`, `nix_task`, the counterpart of `steps.py`. |
| `example/k8s/github/` | A kustomize overlay on `example/k8s/base`: cloudflared, the reporter, their config and secrets. `kubectl apply -k example/k8s/github` deploys the base plus these. |
| `example/k8s/github/webhook.toml` | The webhook definition, applied with `metor-ci webhook create/update -f`. It's server-side config, so it lives with the deployment rather than in `.ci/`. |
| `example/k8s/github/README.md` | The one-time setup walkthrough (§7). |

The base `example/k8s` stays usable without Cloudflare or GitHub.

## 2. Exposure: Cloudflare Tunnel

A `cloudflared` Deployment (one replica) in the `metor-ci` namespace dials out to Cloudflare,
so nothing on the host or router is opened. It runs a **locally managed** tunnel (Q2): the
routing rules are a ConfigMap in the overlay, versioned with everything else.

```yaml
tunnel: metor-ci
credentials-file: /etc/cloudflared/credentials.json
ingress:
  - hostname: ci.metor.io
    service: http://metor-ci-server.metor-ci.svc:8420
  - service: http_status:404
```

- **The whole server is public**, so the GUI works from anywhere and statuses can link to it.
  The GUI calls `/api` on its own origin, so exposing it means exposing the API. Every API
  route needs a token; only `/healthz`, `/hooks/` and the GUI's static files are open.
  `/hooks/{name}` has no bearer auth by design (D96), and deliveries are verified by HMAC
  (D93). The first version exposed `/hooks/` alone; the user chose tokens only over
  Cloudflare Access when opening up the GUI.
- The tunnel credentials JSON (from `cloudflared tunnel create`) goes in `secrets/` and a
  generated Secret, like the other secrets. The account certificate from
  `cloudflared tunnel login` stays on the host.
- The image is `nix build .#cloudflared-image` (nixpkgs' `cloudflared` in a
  `buildLayeredImage`), imported like the other two (Q3).

## 3. The webhook

```toml
# example/k8s/github/webhook.toml
name = "github"
verify = { kind = "github" }          # HMAC-SHA256 over the body, x-hub-signature-256 (D93)
body_format = "json"
# Pushes to branches of this repository only; see §6 for why not pull_request events.
when = """
headers['x-github-event'] == 'push'
  and body.repository.full_name == 'metor-io/ci'
  and not body.deleted
  and body.ref is startingwith('refs/heads/')
"""

[job]
name = "github {{ body.ref | replace('refs/heads/', '') }} {{ body.after[:7] }}"
runner_selector = { kind = "contains", key = "tags", value = "k8s" }

[[job.tasks]]
id = "main"
# Payload values go in env_vars, which no shell parses. `cmds` stay literal.
env_vars = { GITHUB_REPOSITORY = "{{ body.repository.full_name }}", GITHUB_SHA = "{{ body.after }}", GITHUB_REF = "{{ body.ref }}" }
cmds = [
  "git init -q src",
  "git -C src fetch -q --depth 1 \"https://github.com/$GITHUB_REPOSITORY.git\" \"$GITHUB_SHA\"",
  "git -C src checkout -q FETCH_HEAD",
  "[ -f src/.ci/main.toml ] || { echo 'no .ci/main.toml at this commit'; exit 0; }",
  "metor-ci job create -f src/.ci/main.toml --env GITHUB_REPOSITORY --env GITHUB_SHA --env GITHUB_REF",
]
```

- Generic: any repository with a `.ci/main.toml` works with the same template.
- `ping` events (sent when the hook is created) fail `when` and are recorded as skipped,
  which confirms delivery works.
- The secret comes from `metor-ci webhook secret set github --generate` and is pasted into
  GitHub's hook settings.
- To verify while writing: that minijinja's `startingwith` test and short-circuit `and`
  behave as assumed under strict undefined. `metor-ci webhook test github -f push.json
  --header x-github-event=push` checks it.

## 4. The pipeline in `.ci/`

### 4.1 `main.toml`

```toml
name = "pipeline"
runner_selector = { kind = "contains", key = "tags", value = "k8s" }

[[tasks]]
id = "pipeline"
cmds = [
  "git init -q src",
  "git -C src fetch -q --depth 1 \"https://github.com/$GITHUB_REPOSITORY.git\" \"$GITHUB_SHA\"",
  "git -C src checkout -q FETCH_HEAD",
  "cd src && python3 .ci/pipeline.py",
]
```

It gets `GITHUB_*` from the `--env` flags in the webhook job. `python3` is the runner
image's (Q4), so the pipeline is generated without realizing the Nix dev shell.

### 4.2 `metor_ci.py`

Plain functions that build `CreateJob`/`CreateTask` dicts, as `buildkite.py` builds step
dicts:

```python
def task(id, cmds, depends_on=(), env=None, name=None, timeout_secs=None): ...
def job(name, tasks, selector=None, depends_on=(), allow_failure=False, env=None): ...
def submit(jobs): ...
```

- `job()` copies `GITHUB_REPOSITORY`, `GITHUB_SHA` and `GITHUB_REF` from the environment
  into every task's `env_vars`, so every job is reportable (§5) and can check out the commit.
- `depends_on` on a job takes other job dicts from the same `submit` call. `submit` creates
  jobs in order, pipes each as JSON to `metor-ci job create -f - -o raw` (the parent is set
  from the job token, D59) and substitutes the ids it gets back. Ordering between jobs is
  therefore plain Python, which a static file can't express.
- Outside a job (no `METOR_CI_JOB_ID`), or with `--dry-run`, `submit` prints the jobs as
  JSON instead. `python3 .ci/pipeline.py` on a laptop previews the pipeline.

### 4.3 `steps.py` and `pipeline.py`

```python
# steps.py
def checkout(): ...                      # the three git lines above, as task "checkout"
def nix_task(id, script, **kw):          # like elodin's nix_step: a heredoc in the dev shell
    return task(id, [f"cd src && nix develop -c bash <<'EOF'\nset -euo pipefail\n{script}\nEOF"],
                depends_on=kw.pop("depends_on", ["checkout"]), **kw)
def nix_job(name, tasks, **kw):           # checkout + tasks, on a Nix runner
    return job(name, [checkout(), *tasks], selector=contains("tags", "nix"), **kw)

# pipeline.py
CARGO = {"CARGO_TERM_COLOR": "always", "CARGO_TARGET_DIR": "/work/cache/target"}
submit([
    nix_job("build", [
        nix_task("build", "cargo build --workspace --all-targets --locked", env=CARGO),
        nix_task("clippy", "cargo clippy --workspace --all-targets --locked", depends_on=["build"], env=CARGO),
        nix_task("test", "just db-up\ntrap 'just db-down' EXIT\ncargo nextest run --workspace --locked",
                 depends_on=["clippy"], env=CARGO),
    ]),
    nix_job("web", [nix_task("web", "just web", env=CARGO)]),
])
```

- A metor-ci job runs on one runner with one work dir (D11), so a job is the unit that runs
  in parallel and gets its own GitHub status. Buildkite steps that share a checkout become
  tasks of one job.
- Modes go through environment variables, as elodin's `CI_PREWARM` and `CI_NIGHTLY_PREWARM`
  do. None are needed yet.
- The test task unsets the `METOR_CI_*` variables before running the suite, as build-ci does.

### 4.4 `job create --env KEY[=VALUE]`

A new CLI flag, the same as `job run --env`. It adds the variable to every task's
`env_vars`, taking the value from the caller's environment when `=VALUE` is omitted. A flag
value replaces one from the file. No wire change. The webhook job needs it to hand the commit
to `main.toml`.

## 5. Reporting to GitHub

The parent doesn't see its children fail (D8, and the open thread in CLAUDE.md), and tasks
shouldn't block on children. So results are reported from **outside** the jobs, by a
watcher:

- A `github-reporter` Deployment watches all jobs (`metor-ci job watch -o json`) with a
  `user` token.
- A job is reportable if its tasks carry `GITHUB_REPOSITORY` and `GITHUB_SHA`. That covers the
  webhook job, `pipeline`, and everything `pipeline.py` creates, without looking up parents or
  deliveries.
- On each state change it posts a commit status (`POST /repos/{repo}/statuses/{sha}`) with
  context `metor-ci/<job name>`:

  | metor-ci state | GitHub state |
  | --- | --- |
  | blocked, pending, claimed, running, cancelling | `pending` |
  | succeeded | `success` |
  | failed (`task_failed`, `child_failed`) | `failure` |
  | failed (`runner_lost`, `runner_error`), cancelled, skipped | `error` |

  `description` names the failed task. `target_url` is the job's GUI page,
  `$GUI_URL/jobs/<id>`.
- On (re)start it reposts the state of active jobs from the watch snapshot. GitHub keeps the
  latest status per context, so repeats are harmless.
- It uses a fine-grained PAT with **Commit statuses: write** on `metor-io/ci` only, mounted
  into the reporter alone and never into the runners, so pipeline code can't post statuses or
  push.
- First version: a short bash + jq script, `example/k8s/github/reporter.sh`, run in the
  runner image (which gains `jq`).

## 6. Security (the repository is public)

- **Only pushes run; fork PRs never trigger anything.** Anyone can open a pull request from a
  fork, and its code would run on this machine with Nix and network access. Three layers keep
  it out:
  - The GitHub hook subscribes to *push events only*, so GitHub never sends `pull_request`
    events. A fork is a separate repository, so pushes to it fire its own hooks, not ours.
    Pushes to `metor-io/ci` need write access, and a same-repo PR branch is a push, so its
    statuses still show on the PR. Fork code reaches a push here only when a maintainer
    merges it.
  - `when` checks the event and `body.repository.full_name`, so a `pull_request` event
    (should someone tick it in GitHub) or a delivery from another repository sharing the
    URL and secret is recorded as skipped and creates nothing.
  - GitHub's "require approval for fork PR workflows" applies only to Actions, not webhooks,
    so the filtering has to be ours.
- **Fork PRs later, if wanted:** subscribe to `pull_request` but act only on
  `action == 'labeled'` with a `ci-ok` label. Adding labels needs triage access, so the label
  is the approval. Pin the run to the head SHA at labeling time and ignore `synchronize`, so
  new commits after approval don't run. Out of scope for this plan.
- `.ci/pipeline.py` is code from the commit, so it runs with the same trust as the build
  itself: nothing extra.
- Deliveries are verified (`verify = github`). Unverified ones are recorded without a body and
  create nothing (D95).
- Payload values reach tasks only through `env_vars`; `cmds` contain no `{{ }}`.
- Tasks inherit the runner's environment (D38), so nothing secret goes in `runner.env` for
  this setup. The GitHub token lives only in the reporter.
- The GUI and API are reachable from the internet, guarded by metor-ci tokens. Use `user`
  tokens in browsers; the admin token stays on trusted machines. Cloudflare Access (with a
  bypass for `/hooks/`) is the upgrade if a second gate is wanted.

## 7. One-time setup (becomes `example/k8s/github/README.md`)

1. Cloudflare, on the host: `cloudflared tunnel login`, `cloudflared tunnel create metor-ci`,
   `cloudflared tunnel route dns metor-ci ci.metor.io`.
2. A fine-grained PAT (Commit statuses: write, `metor-io/ci` only). `github/setup.sh` stores
   it with the tunnel credentials and a metor-ci `user` token it mints.
3. Build and import the cloudflared image and the rebuilt runner image (now with `python3` and
   `jq`); `kubectl apply -k example/k8s/github`.
4. `metor-ci webhook create -f example/k8s/github/webhook.toml`, then
   `metor-ci webhook secret set github --generate`.
5. On GitHub (repo settings → Webhooks): payload URL `https://ci.metor.io/hooks/github`,
   content type `application/json`, the secret from step 4, events: *just the push event*.
6. Push a commit. Watch `metor-ci webhook deliveries github`, the jobs, and the statuses on
   the commit.

## 8. Questions (settled with the recommendation)

| | Question | Recommendation |
| --- | --- | --- |
| Q1 | Report statuses for the plumbing jobs (`github`, `pipeline`) too, or only the jobs `pipeline.py` creates? | Report all. A broken `.ci/pipeline.py` should show as a failed check rather than silence. |
| Q2 | Tunnel managed locally (config in the overlay, credentials JSON) or remotely (dashboard rules, one token)? | Locally: the routing rules are versioned and reviewable. |
| Q3 | cloudflared image: Nix-built, or `cloudflare/cloudflared` from Docker Hub? | Nix-built, matching the other images. |
| Q4 | Where does `python3` come from: the runner image, or the dev shell (`nix develop -c python3`)? | The runner image. Generating the pipeline then doesn't realize the Rust toolchain, so a broken pipeline fails in seconds. The Python is standard library only. |
| Q5 | Superseded pushes: cancel the previous run on the same branch? | Not now. Queues don't cancel, so it'd be reporter or pipeline logic. Revisit once it hurts. |

## 9. Milestones

1. **G1** `job create --env` (CLI, with a test).
2. **G2** `.ci/` (`main.toml`, `metor_ci.py`, `steps.py`, `pipeline.py`). Run by hand with
   `metor-ci job create -f .ci/main.toml --env GITHUB_REPOSITORY=metor-io/ci --env GITHUB_SHA=…`.
3. **G3** The overlay: cloudflared (image, manifests, secrets in `setup.sh`), `python3` and
   `jq` in the runner image, the webhook file, the README. Pushes create jobs.
4. **G4** The reporter. Statuses appear on commits.
5. **G5** Branch protection on `main` requiring `metor-ci/build`, once it has been reliable
   for a while.

---

## Implementation notes

### G1 (`job create --env`), as built

- `input::parse_env` accepts `KEY=VALUE` or a bare `KEY` read from the environment (an unset
  one is a usage error). `job run --env` uses it too, so a bare key works there as well.
- `input::apply_env` adds the values to every task after the file is read, replacing the
  file's values, before local validation.

### G2 (`.ci/`), as built

- `submit` pipes each job to `metor-ci -o raw job create -f - --format json` and reads the id
  back; job dicts carry their dependencies under a private `_after` key until then. Outside a
  job, or with `--dry-run`, it prints the jobs, with dependencies shown as `<name>`.
- The cargo target dir is `$METOR_CI_WORKDIR/../../cache/target`, as in build-ci, so the
  pipeline doesn't hard-code the k8s work dir.
- Checked against a local server and runner: children get `parent`, the `nix` selector and
  the GitHub variables; job-to-job `depends_on` resolves to the created ids.

### G3 and G4 (overlay, reporter), as built

- The overlay's secrets live in `example/k8s/github/secrets/`, written by its own `setup.sh`,
  because kustomize won't load files from outside an overlay's directory.
- cloudflared runs the tunnel by id (`run $(TUNNEL_ID)`, from a Secret that `setup.sh`
  derives from the credentials JSON), so the cluster never needs the account certificate.
- The runner image gains `jq` and `python3Minimal`. The reporter runs in the runner image,
  configured only by `METOR_CI_API_URL` and `METOR_CI_TOKEN` (no config file).
- The webhook job is named `github`, not after the branch, because the status context is
  `metor-ci/<job name>` and must stay fixed.
- The reporter dedupes on (state, description) per job, so a job posts `pending` for pending,
  claimed and running, then its result. Checked locally in log-only mode.
- `webhook test` against a local server confirmed the template: a branch push renders, and a
  tag push, a branch deletion, a `pull_request` event and another repository are skipped.

### The first run (PR #3), and what it changed

The push ran end to end through the webhook, the pipeline and the statuses, but both `build`
and `web` were reaped as **runner lost** about 8 minutes in. Two cold builds (Nix fetches and
fresh `target/` dirs) saturated the node's disk, which Postgres shares: I/O pressure stayed near
50%, queries took seconds, in-cluster DNS failed, and heartbeats went unanswered past the 60 s
`runner_stale_after_secs`. Fixes:

- **Token checks no longer fail under load.** The first failed heartbeats were 401s, `Reached
  Datalog execution limits`: the authorizer's 50 ms budget is wall-clock, so a stalled machine
  exceeds it. It is now 1 s (`metor-ci-auth/src/verify.rs`); the fact and iteration limits still
  bound the work.
- **The runner drops logs on `forbidden`.** After a reap, appends answer `forbidden` (the job
  isn't the runner's any more), which the runner retried forever. It now treats `forbidden` and
  `not_owner` like `task_terminal`: drop the rest and finish. The server's answer is unchanged;
  returning `not_owner` there would be more precise but changes the wire.
- **tini is PID 1 in the runner image**, so processes orphaned by killed tasks are reaped
  instead of piling up as zombies under `metor-ci`.
- **The example tolerates stalls:** `runner_stale_after_secs = 300`, and Postgres runs with
  `synchronous_commit = off` so commits don't wait on a busy disk. A dead runner now shows as
  online, and keeps its jobs, for up to 5 minutes.

### The second run, and one build at a time

The second push (and two others in the same minutes) ran up to four Rust builds at once: two
runners with two job slots each. Linking the test binaries alone started 16 linkers; the node
reached a load of 237 with I/O stalls 85% of the time, Postgres and the server failed their
probes, and the kubelet was too slow to kill the runner pods. The stall fixes kept jobs from
being reaped, but nothing bounded the work. Now:

- The example runs **one runner** with **`max_concurrent_jobs = 1`**, so builds queue instead
  of piling up. `build` and `web` run one after the other.
- The pipeline sets **`CARGO_BUILD_JOBS=8`**, capping rustc and linker processes per build.
- **The reporter sweeps recent jobs on start.** It was crash-looping while that run's jobs
  failed, and its watch snapshot holds only active jobs, so GitHub kept showing them as
  pending. After the snapshot it now reposts every job updated in the last day, oldest first.
  The sweep runs once the watch is subscribed, so a job finishing in between arrives as an
  event.

### Sign-in on ci.metor.io

With plan 10 merged in, adding a GitHub identity provider showed no button: the server had no
session key, so `/auth/providers` answered `sign_in: false` and the login page hid the
providers. The overlay now configures sign-in:

- `setup.sh` generates the session key and delegates it with **`--max-role admin`** (the
  user's choice), so role bindings decide who is admin.
- The server gets its own ConfigMap from `github/server.toml`: the base `[server]` block plus
  `public_url = "https://ci.metor.io"` and the session paths. The server reads only `[server]`,
  and runners keep the base config, so sign-in changes don't restart runners. The shared
  `[server]` settings are duplicated and must stay in step with the base.

### The rolled-up `metor-ci` status

A failure upstream left downstream contexts unposted or `skipped`: when `pipeline` failed, the
jobs it would have created never existed, and a job depending on a failed `build` only showed
`skipped`. The reporter now also posts each root job (no parent; here, the `github` spec's
job) under the fixed context **`metor-ci`**. A parent settles only after its children and
fails `child_failed` if any of them failed (D117), so this one context is the push's whole
result and is the one to require in branch protection. `child_failed` maps to `failure`, like
`task_failed`. The per-job contexts stay as detail. Moving reporting into the server, so it
needs no separate Deployment, is left for later.

### Publishing images to Docker Hub

The user wanted each push to publish the container images, tagged with the commit's short
hash, and chose Docker Hub over GHCR (a Docker Hub token reaches nothing on GitHub) and a token
on the existing runner over a separate publishing runner or a publisher pod. Only the owner
pushes to this repository, so a credential every task can read was judged acceptable.

- `.ci/pipeline.py` adds an `images` job that depends on `build`. It runs `nix build` for
  `.#server-image` and `.#runner-image`, then `skopeo copy` from the docker archives to
  `docker.io/sphw/metor-ci:{server,runner}-<short sha>` (one repository, at the user's
  request, so the image goes in the tag).
- skopeo comes from `nix shell --inputs-from . nixpkgs#skopeo`, so it follows the flake's
  pin and the runner image doesn't change. It logs in with `--password-stdin` to a job-local
  auth file, so the token never appears on a command line, and takes an explicit
  accept-anything policy, since the runner image has no `/etc/containers/policy.json`.
  `--tmpdir` points into the job's work dir: skopeo unpacks the archive there, and its default,
  `/var/tmp`, doesn't exist in the runner image. The first two runs failed on it; skopeo 1.20
  ignores `TMPDIR`.
- Without `DOCKERHUB_TOKEN`, the task prints that it isn't publishing and succeeds.
- The overlay's `setup.sh` writes `secrets/dockerhub.env`, a `dockerhub` Secret, and
  `runner-dockerhub.yaml` adds it to the runner's `envFrom` as optional. That patch repeats
  the base's `metor-ci-runner-env` entry, because a strategic merge replaces `envFrom`.
- Every push publishes, not only `main`. Limiting it is a condition in `pipeline.py` on
  `GITHUB_REF`.

### Deploying a build from its Deploy action

*Replaced by an optional gate in plan 26 (D291).*

The user wanted to deploy an image build to the cluster through an action (plan 20 §8), and
chose a dedicated deployer runner over giving the existing runners cluster rights, and rolling
both the server and the runners over the server alone.

- After pushing, `images` publishes `.ci/deploy.star` as its job's **Deploy** action, with
  `@SHA@` replaced by the commit. The program takes no inputs: each action deploys the commit
  that published it. Its task env is `DEPLOY_SHA`, not `GITHUB_SHA`, because the reporter
  posts any root job carrying `GITHUB_SHA` as the commit's `metor-ci` status, and a deploy
  would overwrite the push's result.
- The job selects `tags contains deploy`. `deployer.yaml` runs one more runner,
  `metor-ci-deployer-0`, from the runner image with its own config (`deployer.toml`, tags
  `["deploy"]`), an emptyDir work dir, and a ServiceAccount whose Role allows `get`, `list`,
  `watch` and `patch` on the `metor-ci-server` Deployment and the `metor-ci-runner`
  StatefulSet by name. `rollout status` lists and watches with a `metadata.name` field
  selector, which `resourceNames` allows. Its token is minted by the overlay's `setup.sh`.
- The task fetches kubectl with `nix shell --inputs-from github:metor-io/ci/<sha>`, so it
  follows the commit's pin and the runner image doesn't change. kubectl uses the in-cluster
  ServiceAccount config.
- It patches each workload's container to `docker.io/sphw/metor-ci:<container>-<short sha>`
  with `imagePullPolicy: IfNotPresent` (the imported images use `Never`), then waits for the
  server's rollout (10 minutes) and the runners' (65 minutes, since a runner drains its running
  job first, D40). The task's timeout is 80 minutes.
- The deployer isn't among the workloads it rolls, so a deploy doesn't restart its own runner.
- Checked on the cluster with a variant of the program that patches with `--dry-run=server`:
  a task published it with `action add`, `action run` created a job with `trigger: action`,
  the deployer claimed it, and both patches and rollout waits succeeded. A real deploy waits
  for a commit with this change to pass `build` and push its images.
- Left as is: patching drifts from the overlay, so `kubectl apply -k` restores the `:dev`
  images; and a job without a selector can land on the deployer (D10), where tasks can read
  its ServiceAccount token. The README says both.
