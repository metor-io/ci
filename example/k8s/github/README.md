# CI for metor-io/ci on the k8s example

An overlay on [`example/k8s/base`](../README.md) that runs this repository's CI on the local cluster
(plan 12):

- A **Cloudflare Tunnel** (`cloudflared`) serves the server at `https://ci.metor.io`: the GUI,
  the API it calls, and `/hooks/`. Every API call needs a metor-ci token: people sign in
  through an identity provider (plan 10) or paste a token.
- The **`github` webhook** and **`github` spec** ([`github.star`](terraform/github.star),
  [`webhook_when.star`](terraform/webhook_when.star), [`webhook_args.star`](terraform/webhook_args.star)), along with
  optional GitHub OAuth sign-in, are managed declaratively with Terraform in
  [`terraform/`](terraform/main.tf) using the `mci` provider
  ([`terraform-provider-mci/`](../../../terraform-provider-mci/README.md)). Each push to a branch
  of `metor-io/ci` runs the spec's job, which creates [`.ci/main.toml`](../../../.ci/main.toml)
  from the pushed commit, running `.ci/pipeline.py` to create the build jobs.
- The **reporter** ([`reporter/`](reporter/reporter.sh)) posts every job's state to the commit as a
  status, `metor-ci/<job name>`, whose Details link opens the job in the GUI. It also posts the
  root `github` job as **`metor-ci`**: a parent finishes only after its children, and fails if
  any of them failed, so that context is the push's whole result. Require it in branch
  protection rather than the per-job contexts, which a failure upstream can leave unposted. The
  reporter is its own Deployment and holds the GitHub token; the runners never see it.
- The pipeline's **`images` job** runs once `build` passes. It builds the server and runner
  images with Nix and pushes them to Docker Hub as `sphw/metor-ci:server-<short sha>` and
  `sphw/metor-ci:runner-<short sha>`, using a Docker Hub token in the runner's environment.
  Then it publishes a **Deploy** action for the commit ([`.ci/deploy.star`](../../../.ci/deploy.star)).
- The **deployer** ([`deployer/`](deployer/deployer.yaml)) is a runner of its own, tagged `deploy`,
  that runs those actions. Pressing Deploy on an `images` job's page points the server
  Deployment and the runner StatefulSet at that commit's Docker Hub images and waits for both
  rollouts. Its ServiceAccount may patch and watch those two workloads and nothing else; the
  other runners hold no cluster rights.
- **Artifacts** (plan 20) live in the base's MinIO. The server signs download URLs for
  `https://ci.metor.io/metor-ci-artifacts/...`, and the tunnel sends that path to MinIO
  ([`cloudflared/config.yaml`](cloudflared/config.yaml)), so the GUI's downloads and Tests tab stay
  same-origin. Runners upload in the cluster.

| Directory | What it is |
| --- | --- |
| [`server/`](server/) | The server's own config, with sign-in and artifact URLs for ci.metor.io, patched onto the base Deployment. |
| [`runner/`](runner/) | Docker Hub credentials, patched onto the base runners, for the `images` job. |
| [`deployer/`](deployer/) | A runner tagged `deploy`, with cluster rights to roll the server and runners. |
| [`cloudflared/`](cloudflared/) | The tunnel and its routing. |
| [`reporter/`](reporter/) | The commit status reporter, a shell script in a Deployment. |
| [`terraform/`](terraform/) | The server's spec, webhook and sign-in, and the namespace that holds their state. CI applies it; the kustomization doesn't. |
| `secrets/` | Git-ignored files `setup.sh` writes, which the kustomization turns into Secrets. |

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
server gets its own config, [`server/config.toml`](server/config.toml): the base `[server]` block plus
`public_url = "https://ci.metor.io"` and the session key paths.
Run it again with a new `GITHUB_TOKEN` to replace the token, then re-apply.

To publish images, create a Docker Hub personal access token (Account settings → Personal
access tokens) with **Read & Write** access, store it, and restart the runner:

```sh
DOCKERHUB_TOKEN=dckr_pat_... example/k8s/github/setup.sh   # DOCKERHUB_USERNAME defaults to sphw
kubectl apply -k example/k8s/github
kubectl -n metor-ci rollout restart sts/metor-ci-runner
```

It lands in `secrets/dockerhub.env`, which [`runner/patch.yaml`](runner/patch.yaml)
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

## 4. Configure the spec, webhook, and sign-in with Terraform

The server-side `mci` objects (`mci_job_spec.github`, `mci_webhook.github`, and optionally
`mci_identity_provider.github` and admin `mci_role_binding`s) live in
[`terraform/`](terraform/main.tf). **CI applies it**: the pipeline's `terraform` job runs on the
deployer once `build` passes, and applies for pushes to `main` and plans for other branches.

Its state is a Secret in the `metor-ci-terraform` namespace (the `kubernetes` backend in
[`terraform/versions.tf`](terraform/versions.tf)), locked with a Lease. The namespace is its
own so that the deployer, which may read and write Secrets there, sees none of `metor-ci`'s.
Create it once; the overlay can't, because its kustomization moves everything into `metor-ci`:

```sh
kubectl apply -f example/k8s/github/terraform/state.yaml
```

`setup.sh` mints the admin token the job applies with into `secrets/terraform.env`, which the
deployer gets as environment. The live server's variables go in the same file as `TF_VAR_*`
lines, which `setup.sh` keeps, rather than in the repository:

```sh
# example/k8s/github/secrets/terraform.env
# The admin token. Not METOR_CI_*: the runner strips those from tasks (D38).
TF_VAR_token=...
TF_VAR_github_oauth_client_id=Ov23li...
TF_VAR_github_admin_emails={ sphw = "you@example.com" }
```

Then `kubectl apply -k example/k8s/github` and restart the deployer
(`kubectl -n metor-ci rollout restart sts/metor-ci-deployer`). Without the token, the job
prints that it isn't applying and passes.

Webhook and OAuth secrets use Terraform write-only attributes (`secret_wo`), so they are sent to
`PUT .../secret` without being written to the state. Leave them unset and the server keeps the
secrets it holds. To set or rotate one, apply by hand (below) with the value and an incremented
`github_webhook_secret_version` or `github_oauth_client_secret_version`. The version is kept in
the state, so later CI applies leave the secret alone; removing the version clears it.

**Adopting a server set up with the CLI.** A server whose spec, webhook, identity provider and
role bindings came from `metor-ci spec apply`, `webhook create` and so on already has them, so a
plain apply fails to create duplicates. Add `TF_VAR_import_existing=true` for the first apply,
and [`imports.tf`](terraform/imports.tf) imports them by name; it's harmless afterwards. Match
the live settings (`github_oauth_client_id`, `github_oauth_display_name`, an email binding in
`github_admin_emails`), and check a plan shows imports and in-place updates only.

**By hand.** [`terraform/tf.sh`](terraform/tf.sh) builds the provider from the checkout into a
local mirror, runs `terraform init`, then the command you give it, with Go and Terraform from the
flake's nixpkgs (the job uses it too). Terraform 1.11 or newer is needed for the write-only
attributes; nixpkgs' OpenTofu is older.

```sh
export KUBE_CONFIG_PATH=/etc/rancher/k3s/k3s.yaml    # or ~/.kube/config
export METOR_CI_API_URL="http://127.0.0.1"
export METOR_CI_TOKEN="$(cat example/k8s/base/secrets/admin.token)"
example/k8s/github/terraform/tf.sh plan    # or apply
```

Put the variables in `terraform/terraform.tfvars` (git-ignored; see
[`terraform.tfvars.example`](terraform/terraform.tfvars.example)). For a fresh server, set a random
`github_webhook_secret` with `github_webhook_secret_version = 1` there and apply.

On GitHub, in the repository's Settings → Webhooks → Add webhook:

| Field | Value |
| --- | --- |
| Payload URL | `example/k8s/github/terraform/tf.sh output -raw webhook_url` (`https://ci.metor.io/hooks/default/github`) |
| Content type | `application/json` |
| Secret | `github_webhook_secret` from `terraform.tfvars` |
| Events | **Just the push event** |

If you enabled GitHub sign-in, register `tf.sh output -raw github_oauth_callback_url`
(`https://ci.metor.io/auth/github/callback`) as the callback URL on your GitHub OAuth app. The
login page shows the GitHub button once the server has sign-in configured and the provider is
enabled.

GitHub sends a `ping` first; `metor-ci webhook deliveries github` shows it as skipped. Changes
to `terraform/` (the `.star` files included) reach the server when
they land on `main`; a branch's `terraform` job shows the plan. To see what a payload would run
without sending it:

```sh
export METOR_CI_CONFIG="$PWD/example/k8s/cli.toml"
metor-ci webhook test github -f push.json --header X-GitHub-Event=push
```

### Publishing the Terraform provider

The `provider-publish` job (plan 25) runs on the deployer after `build` and `provider` pass, and
pushes the provider's snapshot (`terraform-provider-mci/export.sh`) to
metor-io/terraform-provider-mci:

- **A push to `main`** syncs that repository's `main` to the commit's snapshot, or does nothing
  if it's already there.
- **To release,** add a `## X.Y.Z` section to `terraform-provider-mci/CHANGELOG.md` and merge it.
  When the newest version there isn't released yet, the `main` push's `provider-publish` job
  gets a **Release provider vX.Y.Z** button ([`.ci/provider-release.star`](../../../.ci/provider-release.star)).
  Pressing it tags `vX.Y.Z` there from that commit, and its release workflow builds and
  GPG-signs the release.
- **A tag `terraform-provider-mci/vX.Y.Z`** on a commit on `main` does the same without the
  button. The webhook runs for these tags as well as for branches.

Both go through [`.ci/provider-publish.sh`](../../../.ci/provider-publish.sh) (`sync` or
`release VERSION`).

It pushes with a deploy key that has write access to that repository alone, mounted from
`secrets/provider-deploy-key` as a file at `PROVIDER_DEPLOY_KEY`. Create it, add its public half
under the repository's Settings > Deploy keys with **Allow write access**, and apply:

```sh
ssh-keygen -t ed25519 -N "" -C "metor-ci provider-publish" \
  -f example/k8s/github/secrets/provider-deploy-key
cat example/k8s/github/secrets/provider-deploy-key.pub
```

Without the key (`setup.sh` leaves an empty file) the job says so and succeeds. The release's
signing key never enters the cluster: it's an Actions secret of the provider's repository.

## 5. Push

Push a commit to any branch. Then:

```sh
metor-ci webhook deliveries github
metor-ci spec runs github
metor-ci job list --webhook github
kubectl -n metor-ci logs deploy/github-reporter
```

The commit shows `metor-ci/github`, `metor-ci/pipeline`, `metor-ci/build`, `metor-ci/web` and,
once `build` passes, `metor-ci/images` and `metor-ci/terraform`, plus `metor-ci/provider` and, on
`main` and provider tags, `metor-ci/provider-publish`.
To try the pipeline without a push:

```sh
metor-ci job create -f .ci/main.toml --env GITHUB_REPOSITORY=metor-io/ci \
  --env GITHUB_SHA=$(git rev-parse origin/main) --env GITHUB_REF=refs/heads/main
python3 .ci/pipeline.py      # outside a job: prints the jobs it would create
```

## Notes

- **Pipeline changes ride with the commit.** `.ci/` is read from the pushed commit, so a
  branch can change its own pipeline. `terraform/`, the `.star` files included, is server
  config: the `terraform` job applies them from `main` and only plans them for
  other branches.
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
- **The deployer holds an admin token.** `terraform` needs one to manage identity providers
  and role bindings, and tasks inherit the runner's environment (D38), so every job on the
  deployer can read `TF_VAR_token`. Any branch's `.ci/` could select `deploy` and use
  it, as it could the ServiceAccount: the same trust in whoever can push as the Docker Hub
  token, with more at stake.
- **The deployer can push the provider.** Every job on it can read the deploy key file, so a
  branch's `.ci/` could push to metor-io/terraform-provider-mci, including a `v*` tag that
  publishes a signed release. The key reaches that repository alone, and it can't read the
  signing key.
- **Jobs without a selector can land on the deployer.** A selector matches every runner by
  default (D10), and the deployer holds its ServiceAccount's token. This repository's jobs all
  select `nix`, `k8s` or `deploy`; jobs created by hand should too.
- **Status links** come from `GUI_URL` in `reporter/reporter.yaml`.
