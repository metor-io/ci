#!/usr/bin/env bash
# Writes the snapshot of this provider that metor-io/terraform-provider-mci holds (plan 25,
# D275): this directory's files that git tracks or would track, plus the server's golden wire
# fixtures in internal/client/testdata/api, where the client tests look outside the monorepo.
#
#   terraform-provider-mci/export.sh DIR       replace DIR's contents with the snapshot (.git kept)
#   terraform-provider-mci/export.sh --check   export to a temporary directory, then run go vet,
#                                              go test, `goreleaser check` and a one-platform
#                                              `goreleaser build` there
#
# Go and GoReleaser come from the flake's nixpkgs.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"

export_to() {
    local dest=$1
    mkdir -p "$dest"
    find "$dest" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
    git -C "$here" ls-files -z --cached --others --exclude-standard |
        (cd "$here" && xargs -0 cp --parents -t "$dest")
    mkdir -p "$dest/internal/client/testdata"
    cp -r "$root/crates/metor-ci-types/tests/fixtures/api" "$dest/internal/client/testdata/api"
    # The published repository commits the fixtures that the monorepo ignores.
    sed -i -e "/^# The wire fixtures/d" -e "\\@^/internal/client/testdata/\$@d" "$dest/.gitignore"
}

case "${1:-}" in
    "")
        echo "usage: $0 DIR | --check" >&2
        exit 2
        ;;
    --check)
        tmp=$(mktemp -d)
        trap 'chmod -R u+w "$tmp"; rm -rf "$tmp"' EXIT
        export_to "$tmp/terraform-provider-mci"
        cd "$tmp/terraform-provider-mci"
        work="${METOR_CI_WORKDIR:-$tmp}"
        CGO_ENABLED=0 GOFLAGS=-modcacherw GOPATH="$work/go" GOCACHE="$work/go-cache" \
            nix shell --inputs-from "$root" nixpkgs#go nixpkgs#goreleaser -c bash -euo pipefail -c '
                git init -q
                git add -A
                git -c user.name=export -c user.email=export@localhost commit -qm snapshot
                # Test what was committed, as a fresh clone of the published repository would.
                git clean -qxdf
                go vet ./...
                go test ./...
                goreleaser check
                goreleaser build --snapshot --clean --single-target
            '
        echo "the snapshot builds, tests and has a valid .goreleaser.yml"
        ;;
    *)
        export_to "$1"
        echo "exported to $1"
        ;;
esac
