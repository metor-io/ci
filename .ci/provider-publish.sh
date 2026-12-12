#!/usr/bin/env bash
# Publishes the Terraform provider to metor-io/terraform-provider-mci (plan 25 §2), from the
# checkout it runs in:
#
#   .ci/provider-publish.sh sync              sync the repository's main to this commit's snapshot,
#                                             then offer the release button when CHANGELOG.md's
#                                             newest version isn't released there yet
#   .ci/provider-publish.sh release VERSION   tag vVERSION there, which starts its signed release
#
# It runs on the deployer, from the pipeline's provider-publish job (sync on main, release for a
# terraform-provider-mci/v* tag) and from the release button's job (.ci/provider-release.star).
# PROVIDER_DEPLOY_KEY names a deploy key with write access to that repository alone; without it
# the script says so and succeeds, so the pipeline still runs elsewhere.
#
# A release commits the snapshot on top of the repository's main when it differs, and pushes
# only the tag, never main, so releasing an older commit never rewinds it. The commit must be on
# this repository's main, and CHANGELOG.md must have the version's section, which becomes the
# release notes. GitHub's host key is pinned.
set -euo pipefail

repository=metor-io/terraform-provider-mci
# Overridable so the script can be tried against a local copy.
remote=${PROVIDER_REMOTE:-git@github.com:$repository.git}
source_repository=${GITHUB_REPOSITORY:-metor-io/ci}
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
work=${METOR_CI_WORKDIR:-$(mktemp -d)}
mode=${1:-}
version=${2:-}

case "$mode" in
    sync) [ -z "$version" ] || { echo "usage: $0 sync | release VERSION" >&2; exit 2; } ;;
    release) [ -n "$version" ] || { echo "usage: $0 sync | release VERSION" >&2; exit 2; } ;;
    *) echo "usage: $0 sync | release VERSION" >&2; exit 2 ;;
esac
version=${version#v}

if [ ! -s "${PROVIDER_DEPLOY_KEY:-}" ]; then
    echo "no PROVIDER_DEPLOY_KEY on this runner: not publishing the provider"
    exit 0
fi

cd "$root"
sha=$(git rev-parse HEAD)
if [ "$mode" = release ]; then
    unshallow=()
    [ "$(git rev-parse --is-shallow-repository)" = false ] || unshallow=(--unshallow)
    git fetch -q --filter=tree:0 "${unshallow[@]}" "https://github.com/$source_repository.git" \
        refs/heads/main:refs/remotes/origin/main
    git merge-base --is-ancestor HEAD origin/main ||
        { echo "${sha:0:7} is not on $source_repository's main: not releasing it"; exit 1; }
    grep -qx "## $version" terraform-provider-mci/CHANGELOG.md ||
        { echo "terraform-provider-mci/CHANGELOG.md has no '## $version' section"; exit 1; }
fi

key="$work/deploy-key"
known_hosts="$work/known_hosts"
install -m 600 "$PROVIDER_DEPLOY_KEY" "$key"
echo "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl" \
    > "$known_hosts"
export GIT_SSH_COMMAND="ssh -i $key -o IdentitiesOnly=yes -o UserKnownHostsFile=$known_hosts"

dest="$work/provider"
rm -rf "$dest"
git clone -q "$remote" "$dest"
terraform-provider-mci/export.sh "$dest"
cd "$dest"
git add -A
if git diff --cached --quiet; then
    echo "the snapshot of ${sha:0:7} is already $repository's main"
else
    git -c user.name=metor-ci -c user.email=metor-ci@users.noreply.github.com -c commit.gpgSign=false \
        commit -qm "Sync from $source_repository@${sha:0:7}"
    if [ "$mode" = sync ]; then
        git push -q origin HEAD:main
        echo "synced $repository main"
    fi
fi

released() { git ls-remote --exit-code -q origin "refs/tags/v$1" >/dev/null; }

if [ "$mode" = release ]; then
    if released "$version"; then
        echo "$repository already has v$version: nothing to release"
        exit 0
    fi
    git -c tag.gpgSign=false tag "v$version"
    git push -q origin "refs/tags/v$version"
    echo "tagged v$version in $repository: its release workflow signs and publishes it"
    exit 0
fi

# The newest version section; `## Unreleased` and other non-version headings don't count.
newest=$(sed -n 's/^## \([0-9][0-9.]*[0-9]\)$/\1/p' "$root/terraform-provider-mci/CHANGELOG.md" |
    head -n 1)
if [ -z "$newest" ] || released "$newest"; then
    echo "no unreleased version in CHANGELOG.md: no release button"
    exit 0
fi
sed -e "s/@SHA@/$sha/" -e "s/@VERSION@/$newest/" "$root/.ci/provider-release.star" |
    metor-ci action add --label "Release provider v$newest" -f - \
        --description "Tag v$newest in $repository from ${sha:0:7}; its release workflow signs and publishes it"
echo "offered the release of v$newest"
