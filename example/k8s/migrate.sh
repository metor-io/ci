#!/usr/bin/env bash
# Moves this repository's CI (the `github` overlay on the base example) from the k3s cluster
# kubectl talks to here to the k3s on another machine, reached over SSH:
#
#   example/k8s/migrate.sh user@new-machine
#
# 1. Builds the server, runner, MinIO and cloudflared images with Nix, copies them to the new
#    machine and imports them into its containerd. That and reading its k3s.yaml use sudo (unless you
#    connect as root) there, in one SSH session, so the password is asked once.
# 2. Reaches the new cluster's API through an SSH tunnel to its 127.0.0.1:6443, which k3s's
#    certificate always covers, with its own admin kubeconfig.
# 3. Stops the old cluster's tunnel, reporter, server, deployer and runners. Runners drain
#    first (D40), so this waits for running jobs. Two tunnels with one set of credentials
#    would split ci.metor.io between the clusters, so the old one stops before the new one runs.
# 4. Applies the overlay to the new cluster with the same secrets from this checkout (keys,
#    tokens, passwords, the tunnel), stops its apps again at once, and copies the data:
#    Postgres with pg_dump into a recreated database, and MinIO's artifact bucket with
#    `mc mirror`, and Terraform's state (github/terraform/state.yaml). Runner work volumes
#    (build caches) aren't copied.
# 5. Applies the overlay again, which starts everything, and checks https://ci.metor.io.
#
# The old cluster keeps Postgres and MinIO running with their data, so the way back is to scale
# the new cluster's apps to 0 and `kubectl apply -k example/k8s/github` here. The dump stays in
# .dev/migrate-<time>/. Settings: OLD_CONTEXT (default: the current context), SKIP_IMAGES=1 to
# reuse images already imported, TUNNEL_PORT (16443).
set -euo pipefail

host=${1:?usage: example/k8s/migrate.sh user@new-machine}
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
overlay=example/k8s/github
ns=metor-ci
port=${TUNNEL_PORT:-16443}
apps=(deploy/cloudflared deploy/github-reporter deploy/metor-ci-server sts/metor-ci-deployer
    sts/metor-ci-runner)

backup="$root/.dev/migrate-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$backup"
chmod 700 "$backup"
work=$(mktemp -d)
pids=()
cleanup() {
    for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
    [ -S "$work/ssh" ] && ssh -S "$work/ssh" -O exit "$host" 2>/dev/null
    rm -rf "$work"
}
trap cleanup EXIT

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

# Waits until the apps' pods are gone from the cluster `$@` names (`kubectl wait` fails when
# none match). Runners drain first, so allow an hour.
apps_gone() {
    local deadline=$((SECONDS + 3700)) app
    for app in cloudflared github-reporter metor-ci-server metor-ci-deployer metor-ci-runner; do
        while "$@" get pods -l "app.kubernetes.io/name=$app" -o name | grep -q .; do
            ((SECONDS < deadline)) || { echo "timed out waiting for $app to stop" >&2; exit 1; }
            sleep 3
        done
    done
}

old_context=${OLD_CONTEXT:-$(kubectl config current-context)}
old=(kubectl --context "$old_context" -n "$ns")
new=(kubectl --kubeconfig "$work/k3s.yaml" -n "$ns")
"${old[@]}" get sts/metor-ci-postgres >/dev/null

# Images and the kubeconfig: everything that needs sudo on the new machine.
rdir=$(ssh "$host" mktemp -d)
if [ -z "${SKIP_IMAGES:-}" ]; then
    step "building the images"
    mapfile -t images < <(nix build --no-link --print-out-paths \
        .#server-image .#runner-image .#minio-image .#cloudflared-image)
    step "copying the images to $host"
    scp "${images[@]}" "$host:$rdir/"
fi
step "importing the images and reading k3s.yaml on $host (sudo)"
# The login shell there may not be POSIX (fish), so the script goes over as a file for sh.
# shellcheck disable=SC2029 # $rdir is this side's value
ssh "$host" "cat > $rdir/import.sh" <<'SH'
set -e
dir=$1
as_root=
[ "$(id -u)" = 0 ] || { as_root=sudo; sudo -v; }
for f in "$dir"/*.tar.gz; do
    [ -e "$f" ] || continue
    echo "importing ${f##*/}"
    gunzip -c "$f" | $as_root k3s ctr images import - >/dev/null
done
$as_root install -m 600 -o "$(id -un)" /etc/rancher/k3s/k3s.yaml "$dir/k3s.yaml"
SH
ssh -t "$host" sh "$rdir/import.sh" "$rdir"
scp -q "$host:$rdir/k3s.yaml" "$work/k3s.yaml"
ssh "$host" rm -rf "$rdir"
sed -i "s#server: https://.*#server: https://127.0.0.1:$port#" "$work/k3s.yaml"

ssh -f -N -M -S "$work/ssh" -o ExitOnForwardFailure=yes -L "$port:127.0.0.1:6443" "$host"
kubectl --kubeconfig "$work/k3s.yaml" get nodes

if kubectl --kubeconfig "$work/k3s.yaml" get namespace "$ns" >/dev/null 2>&1; then
    echo "the new cluster already has a $ns namespace: its database and bucket will be replaced"
fi
active=$("${old[@]}" get pods -l app.kubernetes.io/name=metor-ci-runner -o name | wc -l)
read -r -p "Stop CI on the old cluster ($active runner pod(s) drain first) and move it to $host? [y/N] " ok
[ "$ok" = y ] || exit 1

step "stopping the old cluster's apps"
"${old[@]}" scale "${apps[@]}" --replicas=0
apps_gone "${old[@]}"

step "dumping Postgres to $backup/metor_ci.sql"
"${old[@]}" exec metor-ci-postgres-0 -- pg_dump -U metor -d metor_ci >"$backup/metor_ci.sql"
ls -lh "$backup/metor_ci.sql"

step "applying the overlay to the new cluster, apps stopped"
kubectl --kubeconfig "$work/k3s.yaml" apply -k "$overlay" >/dev/null
"${new[@]}" scale "${apps[@]}" --replicas=0
"${new[@]}" rollout status sts/metor-ci-postgres --timeout=300s
"${new[@]}" rollout status sts/metor-ci-minio --timeout=300s
apps_gone "${new[@]}"

step "restoring Postgres"
# The new server may have migrated an empty database before it stopped.
"${new[@]}" exec metor-ci-postgres-0 -- dropdb -U metor --force --if-exists metor_ci
"${new[@]}" exec metor-ci-postgres-0 -- createdb -U metor metor_ci
"${new[@]}" exec -i metor-ci-postgres-0 -- psql -U metor -d metor_ci -q -v ON_ERROR_STOP=1 \
    >/dev/null <"$backup/metor_ci.sql"

step "copying Terraform's state"
# It describes the database just restored, so it moves with it (github/terraform/state.yaml).
tf_ns=metor-ci-terraform
old_tf=(kubectl --context "$old_context" -n "$tf_ns")
kubectl --kubeconfig "$work/k3s.yaml" apply -f "$overlay/terraform/state.yaml" >/dev/null
if "${old_tf[@]}" get namespace "$tf_ns" >/dev/null 2>&1; then
    "${old_tf[@]}" get secrets -l tfstate=true -o json |
        jq '.items |= map(.metadata |= {name, namespace, labels, annotations})' |
        kubectl --kubeconfig "$work/k3s.yaml" apply -f - >/dev/null
fi

step "copying the artifact bucket"
"${old[@]}" port-forward pod/metor-ci-minio-0 19000:9000 >/dev/null &
pids+=($!)
"${new[@]}" port-forward pod/metor-ci-minio-0 19001:9000 >/dev/null &
pids+=($!)
for p in 19000 19001; do
    for _ in $(seq 50); do
        curl -fs "http://127.0.0.1:$p/minio/health/ready" >/dev/null && break
        sleep 0.2
    done
done
# Both clusters' MinIO take the root password from the same base/secrets/s3.secret.
secret=$(cat example/k8s/base/secrets/s3.secret)
MC_HOST_old="http://metor:$secret@127.0.0.1:19000" MC_HOST_new="http://metor:$secret@127.0.0.1:19001" \
    nix shell --inputs-from . nixpkgs#minio-client -c \
    mc --config-dir "$work/mc" mirror --overwrite --quiet old/metor-ci-artifacts new/metor-ci-artifacts

step "starting the new cluster"
kubectl --kubeconfig "$work/k3s.yaml" apply -k "$overlay" >/dev/null
for app in deploy/metor-ci-server sts/metor-ci-runner sts/metor-ci-deployer deploy/github-reporter \
    deploy/cloudflared; do
    "${new[@]}" rollout status "$app" --timeout=600s
done
for _ in $(seq 30); do
    curl -fs -o /dev/null https://ci.metor.io/healthz && break
    sleep 2
done
curl -fsS -o /dev/null -w 'https://ci.metor.io/healthz: %{http_code}\n' https://ci.metor.io/healthz

cat <<EOF

Moved. The old cluster's Postgres and MinIO still hold the data; the dump is in $backup.
Back out: scale the new cluster's apps to 0, then \`kubectl apply -k $overlay\` here.
For kubectl on the new machine itself: sudo k3s kubectl -n $ns get pods
EOF
