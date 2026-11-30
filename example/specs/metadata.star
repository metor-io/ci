# Metadata on a spec, its runs, jobs and tasks (plan 16). Apply and run it:
#   metor-ci spec apply -f example/specs/metadata.star
#   metor-ci spec run metadata -a sha=$(git rev-parse HEAD)

METADATA = {"git.repo": "https://github.com/metor-io/ci", "team": "ci"}

def main(
        ref = string("metadata", description = "Branch"),
        sha = string("a61b5672aa3640fd754e76fced8aa2f2e8417dab", description = "Commit to build"),
        pr = integer(10, description = "Pull request")):
    build = job("build", [
        # Records the commit on the run while it runs, as a checkout step would.
        task("checkout", 'metor-ci meta set --run git.commit=' + shell_quote(sha)),
        task("test", [
            'env | grep METOR_CI_META_ | sort',
            "metor-ci meta set --task coverage='{\"value\": 87.2, \"unit\": \"%\", \"tone\": \"success\"}'",
        ], depends_on = ["checkout"]),
        task("package", [
            "metor-ci meta set --task binary='{\"value\": 4812731, \"unit\": \"bytes\"}'",
        ], depends_on = ["test"],
           metadata = {"artifact": {"url": "https://github.com/metor-io/ci/releases", "label": "release"}}),
    ], metadata = {"dashboard": {"url": "https://github.com/metor-io/ci/actions", "label": "Actions"}})
    lint = job("lint", [
        task("clippy", [
            'echo "linting $METOR_CI_META_GIT_BRANCH at $METOR_CI_META_GIT_COMMIT"',
            "metor-ci meta set lint='{\"value\": 3, \"label\": \"warnings\", \"tone\": \"warning\"}'",
        ]),
    ], depends_on = [build])
    return run([build, lint], metadata = {
        "git.branch": ref,
        "github.pr": {"number": pr, "title": "Metadata on specs, runs, jobs and tasks"},
        "github.actor": "sphw",
    })
