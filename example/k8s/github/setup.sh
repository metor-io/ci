#!/usr/bin/env bash
# Writes the files this overlay turns into secrets, under example/k8s/github/secrets/:
#
#   cloudflared.json   the tunnel's credentials, copied from $CLOUDFLARED_CREDENTIALS
#   tunnel.env         TUNNEL_ID, read from the credentials
#   reporter.env       METOR_CI_TOKEN (minted here, role user) and GITHUB_TOKEN
#   session.key        the server's session key, for sign-in through identity providers
#   session.cert       its certificate from the root key, capped at the admin role
#   dockerhub.env      DOCKERHUB_USERNAME and DOCKERHUB_TOKEN, for the runner to push images
#   deployer.env       METOR_CI_TOKEN for the deployer, a runner token for metor-ci-deployer-0
#   terraform.env      TF_VAR_token, an admin token the deployer applies terraform/ with,
#                      and any TF_VAR_* lines you add there, which are kept
#   provider-deploy-key  a deploy key with write access to metor-io/terraform-provider-mci, copied
#                      from $PROVIDER_DEPLOY_KEY or generated there; empty skips publishing
#
# Run ../setup.sh first: minting needs its root key. Existing files are kept, so re-running it
# only fills in what's missing. Set GITHUB_TOKEN to store or replace the reporter's token, and
# DOCKERHUB_TOKEN (with DOCKERHUB_USERNAME, default sphw) to store or replace the image pusher's:
#   CLOUDFLARED_CREDENTIALS=~/.cloudflared/<id>.json GITHUB_TOKEN=github_pat_... example/k8s/github/setup.sh
#   DOCKERHUB_TOKEN=dckr_pat_... example/k8s/github/setup.sh
#
# Uses `metor-ci` from PATH, or builds it with Nix.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
dir="$here/secrets"
root_key="$here/../base/secrets/root.key"
mkdir -p "$dir"
chmod 700 "$dir"

[ -f "$root_key" ] || { echo "no $root_key: run example/k8s/setup.sh first" >&2; exit 1; }
if command -v metor-ci >/dev/null; then
    mci=(metor-ci)
else
    mci=(nix run "$here/../../..#metor-ci" --)
fi

if [ ! -f "$dir/cloudflared.json" ]; then
    src=${CLOUDFLARED_CREDENTIALS:-}
    if [ -z "$src" ] || [ ! -f "$src" ]; then
        echo "set CLOUDFLARED_CREDENTIALS to the JSON from \`cloudflared tunnel create metor-ci\`" >&2
        exit 1
    fi
    cp "$src" "$dir/cloudflared.json"
fi
echo "TUNNEL_ID=$(jq -er .TunnelID "$dir/cloudflared.json")" > "$dir/tunnel.env"

touch "$dir/reporter.env"
metor_token=$(sed -n 's/^METOR_CI_TOKEN=//p' "$dir/reporter.env")
[ -n "$metor_token" ] || metor_token=$("${mci[@]}" auth mint --role user --private-key "$root_key")
github_token=${GITHUB_TOKEN:-$(sed -n 's/^GITHUB_TOKEN=//p' "$dir/reporter.env")}
printf 'METOR_CI_TOKEN=%s\nGITHUB_TOKEN=%s\n' "$metor_token" "$github_token" > "$dir/reporter.env"
[ -n "$github_token" ] || echo "no GITHUB_TOKEN yet: the reporter will only log statuses" >&2

if [ ! -f "$dir/session.key" ]; then
    "${mci[@]}" auth keygen --session --out-dir "$dir"
    "${mci[@]}" auth delegate --session-pub "$dir/session.pub" --max-role admin \
        --private-key "$root_key" > "$dir/session.cert"
fi

if [ ! -f "$dir/deployer.env" ]; then
    token=$("${mci[@]}" auth mint --role runner --runner-name metor-ci-deployer-0 \
        --private-key "$root_key")
    echo "METOR_CI_TOKEN=$token" > "$dir/deployer.env"
fi

# Terraform's variables for the live server (TF_VAR_github_oauth_client_id and so on) stay here
# rather than in the repository; the token is minted once and kept. Its name mustn't start with
# METOR_CI_: the runner strips those from what tasks inherit (D38).
touch "$dir/terraform.env"
if ! grep -q '^TF_VAR_token=.' "$dir/terraform.env"; then
    token=$("${mci[@]}" auth mint --role admin --private-key "$root_key")
    printf 'TF_VAR_token=%s\n' "$token" >> "$dir/terraform.env"
fi

# The deployer pushes the provider's snapshot and release tags with it (plan 25). Its public half
# goes under the repository's Settings > Deploy keys, with write access. Kustomize needs the file,
# so an empty one stands in until there is a key.
if [ -n "${PROVIDER_DEPLOY_KEY:-}" ]; then
    cp "$PROVIDER_DEPLOY_KEY" "$dir/provider-deploy-key"
fi
touch "$dir/provider-deploy-key"
[ -s "$dir/provider-deploy-key" ] || echo "no provider-deploy-key yet: provider-publish will skip;" \
    "create one with ssh-keygen -t ed25519 -N \"\" -f $dir/provider-deploy-key" >&2

touch "$dir/dockerhub.env"
if [ -n "${DOCKERHUB_TOKEN:-}" ]; then
    printf 'DOCKERHUB_USERNAME=%s\nDOCKERHUB_TOKEN=%s\n' "${DOCKERHUB_USERNAME:-sphw}" \
        "$DOCKERHUB_TOKEN" > "$dir/dockerhub.env"
fi
grep -q '^DOCKERHUB_TOKEN=.' "$dir/dockerhub.env" ||
    echo "no DOCKERHUB_TOKEN yet: the images job will skip publishing" >&2

chmod 600 "$dir"/*
echo "wrote $dir"
