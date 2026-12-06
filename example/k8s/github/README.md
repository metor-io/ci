# CI for metor-io/ci on the k8s example

An overlay on [`example/k8s/base`](../README.md) that runs this repository's CI on the local cluster
(plan 12):

- A **Cloudflare Tunnel** (`cloudflared`) serves the server at `https://ci.metor.io`: the GUI,
  the API it calls, and `/hooks/`. Every API call needs a metor-ci token: people sign in
  through an identity provider (plan 10) or paste a token.
- The **`github` webhook** ([`webhook.toml`](webhook.toml)) runs the **`github` spec**
  ([`github.star`](github.star)) for each push to a branch of `metor-io/ci` (plan 14). The
  spec's job creates [`.ci/main.toml`](../../../.ci/main.toml) from the pushed commit, which
  runs `.ci/pipeline.py`, which creates the build jobs.
- The **reporter** ([`reporter.sh`](reporter.sh)) posts every job's state to the commit as a
  status, `metor-ci/<job name>`, whose Details link opens the job in the GUI. It also posts the
  root `github` job as **`metor-ci`**: a parent finishes only after its children, and fails if
  any of them failed, so that context is the push's whole result. Require it in branch
  protection rather than the per-job contexts, which a failure upstream can leave unposted. The
  reporter is its own Deployment and holds the GitHub token; the runners never see it.
- The pipeline's **`images` job** runs once `build` passes. It builds the server and runner
  images with Nix and pushes them to Docker Hub as `sphw/metor-ci:server-<short sha>` and
  `sphw/metor-ci:runner-<short sha>`, using a Docker Hub token in the runner's environment.
  Then it publishes a **Deploy** action for the commit ([`.ci/deploy.star`](../../../.ci/deploy.star)).
- The **deployer** ([`deployer.yaml`](deployer.yaml)) is a runner of its own, tagged `deploy`,
  that runs those actions. Pressing Deploy on an `images` job's page points the server
  Deployment and the runner StatefulSet at that commit's Docker Hub images and waits for both
  rollouts. Its ServiceAccount may patch and watch those two workloads and nothing else; the
  other runners hold no cluster rights.
- **Artifacts** (plan 20) live in the base's MinIO. The server signs download URLs for
  `https://ci.metor.io/metor-ci-artifacts/...`, and the tunnel sends that path to MinIO
  ([`cloudflared.yml`](cloudflared.yml)), so the GUI's downloads and Tests tab stay
  same-origin. Runners upload in the cluster.

Only pushes run. The GitHub hook sends push events alone, and the webhook's `when` skips
anything else, so code from forks never runs here (plan 12 §6).

Run every command from the **repository root**, after the base example's steps 1–3.

## 1. Cloudflare tunnel

Once, on this machine, with `cloudflared` (`nix shell nixpkgs#cloudflared`) and a Cloudflare
account that has the `metor.io` zone:

```sh
cloudflared tunnel login                         # opens a browser; writes ~/.cloudflared/cert.pem
cloudflared tunnel create metor-ci               # writes ~/.cloudflared/<tunnel id>.json
cloudflared tunnel route dns metor-ci ci.metor.io
```

The certificate stays on this machine; the cluster gets only the tunnel's credentials.

## 2. GitHub token for the reporter

Create a fine-grained personal access token (GitHub → Settings → Developer settings) with
access to **`metor-io/ci` only** and the single permission **Commit statuses: Read and
write**. Without one, the reporter only logs what it would post.

## 3. Secrets, images, deploy

```sh
CLOUDFLARED_CREDENTIALS=~/.cloudflared/<tunnel id>.json GITHUB_TOKEN=github_pat_... \
  example/k8s/github/setup.sh

nix build .#server-image .#runner-image .#cloudflared-image
sudo k3s ctr images import result      # metor-ci-server:dev
sudo k3s ctr images import result-1    # metor-ci-runner:dev (now with python3 and jq)
sudo k3s ctr images import result-2    # cloudflared:dev

kubectl apply -k example/k8s/github
kubectl -n metor-ci rollout restart deploy/metor-ci-server sts/metor-ci-runner
```

`setup.sh` writes `example/k8s/github/secrets/` (git-ignored): the tunnel credentials, the
tunnel id, the reporter's tokens (a metor-ci `user` token it mints, and `GITHUB_TOKEN`), and the
server's session key with a certificate from the root key, capped at `admin`, for sign-in. The
server gets its own config, [`server.toml`](server.toml): the base `[server]` block plus
`public_url = "https://ci.metor.io"` and the session key paths.
Run it again with a new `GITHUB_TOKEN` to replace the token, then re-apply.

To publish images, create a Docker Hub personal access token (Account settings → Personal
access tokens) with **Read & Write** access, store it, and restart the runner:

```sh
DOCKERHUB_TOKEN=dckr_pat_... example/k8s/github/setup.sh   # DOCKERHUB_USERNAME defaults to sphw
kubectl apply -k example/k8s/github
kubectl -n metor-ci rollout restart sts/metor-ci-runner
```

It lands in `secrets/dockerhub.env`, which [`runner-dockerhub.yaml`](runner-dockerhub.yaml)
adds to the runner's environment. Without it, `images` prints that it isn't publishing and
passes.

`setup.sh` also mints the deployer's runner token, for `metor-ci-deployer-0`, into
`secrets/deployer.env`. To deploy a commit, open its `images` job and press **Deploy**, or:

```sh
metor-ci action list --job <images job id>
metor-ci action run <action id>
```

Check the tunnel: `curl -i https://ci.metor.io/healthz` answers 200, and
<https://ci.metor.io/> shows the GUI's login. Sign in with a `user` token rather than the
admin token in browsers, and give it an expiry:
`metor-ci auth mint --role user --ttl 30days --private-key example/k8s/base/secrets/root.key`.

## Sign-in

Add identity providers and role bindings as admin, in the GUI's Access section or with
`metor-ci identity-provider` and `metor-ci role-binding`. For a GitHub OAuth app, the callback
URL is `https://ci.metor.io/auth/github/callback` (`{public_url}/auth/{provider}/callback`).
The login page shows a provider's button once the server has sign-in configured and the
provider is enabled.

## 4. The spec and the webhook

```sh
export METOR_CI_CONFIG="$PWD/example/k8s/cli.toml"
metor-ci spec apply -f example/k8s/github/github.star --name github
metor-ci webhook create -f example/k8s/github/webhook.toml
metor-ci webhook secret set github --generate    # prints the secret once
```

On GitHub, in the repository's Settings → Webhooks → Add webhook:

| Field | Value |
| --- | --- |
| Payload URL | `https://ci.metor.io/hooks/default/github` |
| Content type | `application/json` |
| Secret | the secret from `secret set` |
| Events | **Just the push event** |

GitHub sends a `ping` first; `metor-ci webhook deliveries github` shows it as skipped. After
editing `webhook.toml`, apply it with `metor-ci webhook update -f`; after editing `github.star`,
run `spec apply` again. To see what a payload would run without sending it:

```sh
metor-ci webhook test github -f push.json --header X-GitHub-Event=push
```

Servers from before plan 14 had a jinja-templated `github` webhook. The migration to plan 14
deletes it, logging its JSON, so recreate it with the two commands above.

## 5. Push

Push a commit to any branch. Then:

```sh
metor-ci webhook deliveries github
metor-ci spec runs github
metor-ci job list --webhook github
kubectl -n metor-ci logs deploy/github-reporter
```

The commit shows `metor-ci/github`, `metor-ci/pipeline`, `metor-ci/build`, `metor-ci/web` and,
once `build` passes, `metor-ci/images`.
To try the pipeline without a push:

```sh
metor-ci job create -f .ci/main.toml --env GITHUB_REPOSITORY=metor-io/ci \
  --env GITHUB_SHA=$(git rev-parse origin/main) --env GITHUB_REF=refs/heads/main
python3 .ci/pipeline.py      # outside a job: prints the jobs it would create
```

## Notes

- **Pipeline changes ride with the commit.** `.ci/` is read from the pushed commit, so a
  branch can change its own pipeline. `github.star` and `webhook.toml` are server config:
  changes need `spec apply` and `webhook update`.
- **Caches are per runner.** Each runner's `/work/cache/target` is shared by the jobs it runs,
  so a job is fast on a runner that has built recently and slow on one that hasn't.
- **Cold builds load the disk.** The first build on a fresh runner fetches the Nix closure and
  compiles everything, on the disk Postgres uses. The base example's longer runner timeout and
  `synchronous_commit = off` keep that from failing jobs as runner lost (plan 12).
- **Concurrent test runs on one runner collide.** The test task starts Postgres on port 54329
  in its checkout; two `build` jobs testing at once on the same runner pod contend for it.
- **Every task sees the Docker Hub token.** Tasks inherit the runner's environment (D38), so
  the test suite, crate build scripts and any branch's `.ci/` can read `DOCKERHUB_TOKEN`. Only
  the repository's owner can push here, so the risk left is third-party code in the build.
  Keep the token's scope at Read & Write and nothing more.
- **Images build after tests, every push.** `images` waits for `build`, so it never competes
  with the test suite for the disk, but each push adds a release build of both images. The
  Nix store lives in the runner container, so the first one after a runner restart is cold.
- **The API is public too.** The GUI calls the API from the same origin, so the tunnel
  forwards all of it. Tokens guard every route except `/healthz`, `/hooks/` and the GUI's
  files. Tokens can't be revoked one at a time: a leaked token works from anywhere until it
  expires or the root key is replaced. Cloudflare Access in front of everything but
  `/hooks/` would add a second gate.
- **A deploy lasts until the next `kubectl apply`.** Deploy patches the live workloads, so
  applying this overlay again puts back the imported `:dev` images (and `imagePullPolicy:
  Never`). Deploy again afterwards, or import the images as in step 1.
- **Deploying waits for the runner to drain.** A runner finishes its running job before it
  stops (D40), so the deploy job waits for any build in progress, up to an hour.
- **Jobs without a selector can land on the deployer.** A selector matches every runner by
  default (D10), and the deployer holds its ServiceAccount's token. This repository's jobs all
  select `nix`, `k8s` or `deploy`; jobs created by hand should too.
- **Status links** come from `GUI_URL` in `reporter.yaml`.
