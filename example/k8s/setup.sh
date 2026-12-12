#!/usr/bin/env bash
# Writes the files the kustomization turns into secrets, under example/k8s/base/secrets/:
#
#   root.key, root.pub    the root key; only root.pub goes into the cluster
#   admin.token           for the CLI and GUI on this machine
#   runner-tokens.env     one token per runner pod, metor-ci-runner-0 .. RUNNERS-1
#   postgres.env          a random Postgres password
#   s3.secret, minio.env  a random password for MinIO's root user, which the server signs with
#   runner.env            extra environment for runners and their tasks; empty at first
#
# Existing keys and passwords are kept, so re-running it only mints missing runner tokens:
#   RUNNERS=4 example/k8s/setup.sh
#
# Uses `metor-ci` from PATH, or builds it with Nix.
set -euo pipefail

runners=${RUNNERS:-2}
dir="$(cd "$(dirname "$0")" && pwd)/base/secrets"
mkdir -p "$dir"
chmod 700 "$dir"

if command -v metor-ci >/dev/null; then
    mci=(metor-ci)
else
    mci=(nix run "$(dirname "$0")/../..#metor-ci" --)
fi

if [ ! -f "$dir/root.key" ]; then
    "${mci[@]}" auth keygen --out-dir "$dir"
fi
if [ ! -f "$dir/admin.token" ]; then
    "${mci[@]}" auth mint --role admin --private-key "$dir/root.key" > "$dir/admin.token"
fi
if [ ! -f "$dir/postgres.env" ]; then
    echo "POSTGRES_PASSWORD=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')" > "$dir/postgres.env"
fi
if [ ! -f "$dir/s3.secret" ]; then
    head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$dir/s3.secret"
fi
printf 'MINIO_ROOT_USER=metor\nMINIO_ROOT_PASSWORD=%s\n' "$(cat "$dir/s3.secret")" > "$dir/minio.env"

touch "$dir/runner-tokens.env" "$dir/runner.env"
for ((i = 0; i < runners; i++)); do
    name="metor-ci-runner-$i"
    grep -q "^$name=" "$dir/runner-tokens.env" && continue
    token=$("${mci[@]}" auth mint --role runner --runner-name "$name" --private-key "$dir/root.key")
    echo "$name=$token" >> "$dir/runner-tokens.env"
done

chmod 600 "$dir"/*
echo "wrote $dir ($runners runner tokens)"
