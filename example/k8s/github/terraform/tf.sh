#!/usr/bin/env bash
# Runs terraform on this directory with the `mci` provider built from this checkout:
#
#   example/k8s/github/terraform/tf.sh plan
#   example/k8s/github/terraform/tf.sh apply
#
# The provider isn't published, so it's built into a local filesystem mirror that `terraform
# init` installs it from; `dev_overrides` would still send init to the registry. init runs with
# -upgrade every time, because each build changes the provider's checksum in the lock file.
# Go and terraform come from the flake's nixpkgs (terraform is unfree there).
#
# The state backend needs the cluster: KUBE_CONFIG_PATH from a workstation, or
# KUBE_IN_CLUSTER_CONFIG=true in a pod. The server and token come from METOR_CI_API_URL and
# METOR_CI_TOKEN, or TF_VAR_endpoint and TF_VAR_token. Build files go under $METOR_CI_WORKDIR in
# a metor-ci task and .dev/terraform otherwise.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
work="${METOR_CI_WORKDIR:-$root/.dev}/terraform"
mirror="$work/mirror"
# Any version but 0.0.0, which terraform never selects.
version=0.1.0

case "$(uname -m)" in
    x86_64) arch=amd64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) echo "unsupported machine: $(uname -m)" >&2; exit 1 ;;
esac
os=$(uname -s | tr '[:upper:]' '[:lower:]')

plugin="$mirror/registry.terraform.io/metor-io/mci/$version/${os}_$arch"
mkdir -p "$plugin"
# -modcacherw, so the runner can delete the job's work dir with the module cache in it.
nix shell --inputs-from "$root" nixpkgs#go -c env CGO_ENABLED=0 GOFLAGS=-modcacherw \
    GOPATH="$work/go" GOCACHE="$work/go-cache" go -C "$root/terraform-provider-mci" build \
    -o "$plugin/terraform-provider-mci_v$version" .

export TF_CLI_CONFIG_FILE="$work/terraformrc"
cat > "$TF_CLI_CONFIG_FILE" <<EOF
provider_installation {
  filesystem_mirror {
    path    = "$mirror"
    include = ["registry.terraform.io/metor-io/mci"]
  }
  direct {
    exclude = ["registry.terraform.io/metor-io/mci"]
  }
}
EOF

terraform() {
    NIXPKGS_ALLOW_UNFREE=1 nix shell --impure --inputs-from "$root" nixpkgs#terraform -c \
        terraform -chdir="$here" "$@"
}
terraform init -upgrade -input=false
terraform "$@"
