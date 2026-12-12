# The "Release provider" action (plan 25) that the `provider-publish` job publishes on main when
# terraform-provider-mci/CHANGELOG.md's newest version isn't released yet. Running it tags that
# version in metor-io/terraform-provider-mci from this commit's snapshot, and the repository's
# release workflow signs and publishes it (.ci/provider-publish.sh release).
#
# The job runs on the deployer, which holds the deploy key. `provider-publish` fills in SHA and
# VERSION before publishing, so each action releases its own commit. The env names aren't
# GITHUB_*: the reporter would post the release as the commit's status.

SHA = "@SHA@"
VERSION = "@VERSION@"

RELEASE = """
set -euo pipefail
git init -q src
git -C src fetch -q --depth 1 https://github.com/metor-io/ci.git "$RELEASE_SHA"
git -C src checkout -q FETCH_HEAD
src/.ci/provider-publish.sh release "$RELEASE_VERSION"
"""

def main(ctx = None):
    return job(
        "provider-release",
        [task("release", [RELEASE], env = {"RELEASE_SHA": SHA, "RELEASE_VERSION": VERSION})],
        runner = runner.contains("tags", "deploy"),
    )
