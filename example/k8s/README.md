# metor-ci on Kubernetes

Postgres, MinIO, the API server (with the web GUI) and a runner, each in its own pod, configured with
[kustomize](base/kustomization.yaml). The images are built with Nix and crane (`nix/images.nix`) and
imported straight into the node's containerd, so no registry is involved. This walkthrough uses
the single-node k3s cluster on this machine; any cluster works if you get the images onto its
nodes some other way.

| Pod | What it runs |
| --- | --- |
| `metor-ci-postgres-0` | `postgres:17-alpine`, data on a 5 Gi PersistentVolume |
| `metor-ci-minio-0` | MinIO, the store for job artifacts, data on a 20 Gi PersistentVolume |
| `metor-ci-server-…` | `metor-ci serve`, a Deployment with one replica behind a Service and an Ingress |
| `metor-ci-runner-0`, `-1` | `metor-ci runner start`, a StatefulSet, each with a 20 Gi work volume |

Run every command from the **repository root**.

## 1. Build and import the images

```sh
nix build .#server-image .#runner-image .#minio-image
sudo k3s ctr images import result      # metor-ci-server:dev
sudo k3s ctr images import result-1    # metor-ci-runner:dev
sudo k3s ctr images import result-2    # metor-ci-minio:dev
```

The first build compiles the web GUI to wasm and the server with the GUI embedded, and takes a
while. The pods use `imagePullPolicy: Never`, so after importing a new build, restart them:
`kubectl -n metor-ci rollout restart deploy/metor-ci-server sts/metor-ci-runner`.

The server image holds only the binary. The runner image is meant for running tasks: bash, git,
curl, the usual GNU tools and a single-user Nix that owns `/nix`, so jobs can use
`nix develop`. Tasks run as uid 1000 (`metor`). The MinIO image is nixpkgs' MinIO, the same
build `just s3-up` runs.

## 2. Keys, tokens and passwords

```sh
example/k8s/setup.sh
```

It writes `example/k8s/base/secrets/` (git-ignored): the root key pair, an admin token, a
Postgres password, and one runner token per pod. Runner tokens are bound to a runner name, and
each StatefulSet pod's hostname matches its pod name, which serves as the runner's default
name. Only the public key and tokens are deployed to the cluster—never `root.key`.

`base/secrets/runner.env` is empty. Anything you put in it (`NAME=value` lines) becomes environment
for the runners, which their tasks inherit. `jobs/build-ci.toml` uses `GH_TOKEN` from there to
clone a private fork:

```sh
echo "GH_TOKEN=$(gh auth token)" >> example/k8s/base/secrets/runner.env
```

Every task on every runner sees these variables, so use a narrowly scoped token.

## 3. Deploy

```sh
kubectl apply -k example/k8s/base
kubectl -n metor-ci get pods -w
```

The server migrates the database when it starts; it may restart once or twice while Postgres
comes up. MinIO creates the `metor-ci-artifacts` bucket when it starts. Runners register as `metor-ci-runner-0` and
`-1` with the tags `k8s` and `nix`.

## 4. Use it

k3s's Traefik serves the API and the GUI on port 80 of the node. Point the CLI at it:

```sh
export METOR_CI_CONFIG="$PWD/example/k8s/cli.toml"
metor-ci runner list
metor-ci job run --follow -- 'echo "hello from $(hostname)"'
metor-ci job create -f example/jobs/fan-out.toml --follow
metor-ci job create -f example/k8s/jobs/build-ci.toml --follow
```

Open <http://127.0.0.1/> for the GUI and paste the token from
`example/k8s/base/secrets/admin.token`. Without an ingress controller, use
`kubectl -n metor-ci port-forward svc/metor-ci-server 8420` and `http://127.0.0.1:8420` instead.

Artifact downloads are presigned URLs for `http://127.0.0.1/metor-ci-artifacts/...`, which the
Ingress in `base/minio.yaml` sends to MinIO, so they work from this node. To reach the cluster
from elsewhere, set `public_endpoint` in `base/config.toml` to the address you use.

## CI for this repository

[`github/`](github/README.md) is an overlay that adds a Cloudflare Tunnel for the webhook
endpoint and a reporter for GitHub commit statuses, with its spec, webhook, and optional GitHub
sign-in configured declaratively in [`github/terraform/`](github/terraform/main.tf) via the `mci`
Terraform provider.

## Scaling and changes

- **More runners:** mint the tokens, re-apply, then scale.
  ```sh
  RUNNERS=4 example/k8s/setup.sh
  kubectl apply -k example/k8s/base
  kubectl -n metor-ci scale sts/metor-ci-runner --replicas 4
  ```
  Keep `replicas` in `base/runner.yaml` in step, or the next `apply` scales back down.
- **Config:** `base/config.toml` is a generated ConfigMap. Kustomize renames it when its content
  changes, so `kubectl apply -k` rolls the pods that use it.
- **Draining:** on SIGTERM, a runner finishes its active jobs and stops claiming new ones. The
  grace period is one hour; jobs still running after that are abandoned and marked failed.
- **Caches:** each runner's `/work` volume keeps failed jobs' work dirs and the build-ci job's
  cargo target dir across restarts. The Nix store is in the container, so a new pod downloads
  its dev shells again.
- **Tear down:** `kubectl delete -k example/k8s/base` deletes the namespace, and with it the
  database and work volumes. To keep the data, delete only the workloads:
  `kubectl -n metor-ci delete sts,deploy --all`.

## Moving to another machine

[`migrate.sh`](migrate.sh) moves the `github` overlay's deployment to the k3s on another
machine, over SSH: `example/k8s/migrate.sh user@new-machine`. It imports the images there,
stops CI here, copies Postgres and the artifact bucket, and starts it there with the same
secrets. Its header lists the steps and how to back out.
