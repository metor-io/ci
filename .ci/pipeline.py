"""The CI pipeline for this repository.

.ci/main.toml runs this from the pushed commit; it creates one job per unit that runs in
parallel and reports its own status. Run it anywhere else to print the jobs instead.
"""

import os

from metor_ci import contains, job, submit, task
from steps import checkout, nix_job, nix_task

# The runner's work dir is <work_dir>/jobs/<id>; the target dir sits beside the jobs, so it
# survives them and later builds on the same runner are incremental. Tools turn color off
# when their output isn't a terminal, so ask for it.
# CARGO_BUILD_JOBS caps rustc and linker processes: uncapped, linking the test binaries ran 16
# linkers at once and starved the node (plan 12).
CARGO = (
    "export CARGO_TERM_COLOR=always CARGO_BUILD_JOBS=8"
    ' CARGO_TARGET_DIR="$METOR_CI_WORKDIR/../../cache/target"'
)


def cargo(id, script, **kw):
    return nix_task(id, f"{CARGO}\n{script}", **kw)


# Pushes the server and runner images to one Docker Hub repository, tagged
# server-<short sha> and runner-<short sha>. DOCKERHUB_USERNAME and DOCKERHUB_TOKEN come from
# the runner's environment (example/k8s/github/setup.sh); without them the task says so and
# succeeds, so the pipeline still runs elsewhere. skopeo comes from the flake's own nixpkgs
# and logs in through a job-local auth file, so the token stays off argv. Then it publishes
# .ci/deploy.star for this commit as the job's Deploy action.
DOCKERHUB_REPOSITORY = "sphw/metor-ci"
PUBLISH = """\
if [ -z "${DOCKERHUB_TOKEN:-}" ]; then
    echo "no DOCKERHUB_TOKEN on this runner: not publishing"
    exit 0
fi
cd src
nix build --out-link server .#server-image
nix build --out-link runner .#runner-image
tag=${GITHUB_SHA:0:7}
auth="$METOR_CI_WORKDIR/dockerhub-auth.json"
policy="$METOR_CI_WORKDIR/policy.json"
trap 'rm -f "$auth"' EXIT
# skopeo unpacks the archive in /var/tmp unless told otherwise (it ignores TMPDIR), and the
# runner image has no /var/tmp.
tmp="$METOR_CI_WORKDIR/tmp"
mkdir -p "$tmp"
echo '{"default": [{"type": "insecureAcceptAnything"}]}' > "$policy"
skopeo() { nix shell --inputs-from . nixpkgs#skopeo -c skopeo --tmpdir "$tmp" "$@"; }
skopeo login --authfile "$auth" --username "$DOCKERHUB_USERNAME" --password-stdin docker.io \\
    <<< "$DOCKERHUB_TOKEN"
for image in server runner; do
    dest="docker://docker.io/$DOCKERHUB_REPOSITORY:$image-$tag"
    skopeo copy --authfile "$auth" --policy "$policy" "docker-archive:$image" "$dest"
    echo "pushed ${dest#docker://}"
done
sed "s/@SHA@/$GITHUB_SHA/" .ci/deploy.star |
    metor-ci action add --label Deploy -f - \\
        --description "Roll the cluster's server and runners to $DOCKERHUB_REPOSITORY:*-$tag"
"""

# Applies example/k8s/github/terraform/ (the `github` spec and webhook, sign-in, role bindings)
# to the server for pushes to main, and plans it for other branches. It runs on the deployer,
# whose environment holds the admin token and the live values as TF_VAR_* variables
# (example/k8s/github/setup.sh) and whose ServiceAccount may keep the state in metor-ci-terraform
# (example/k8s/github/terraform/state.yaml). Without the token the task says so and succeeds,
# so the pipeline still runs elsewhere. tf.sh builds the provider from the commit and runs
# terraform: nixpkgs' OpenTofu predates the write-only secret attributes the config uses.
TERRAFORM = """\
set -euo pipefail
if [ -z "${TF_VAR_token:-}" ]; then
    echo "no TF_VAR_token on this runner: not applying terraform"
    exit 0
fi
cd src
export KUBE_IN_CLUSTER_CONFIG=true TF_IN_AUTOMATION=1 TF_INPUT=0
export TF_VAR_endpoint=http://metor-ci-server.metor-ci.svc:8420
if [ "$GITHUB_REF" = refs/heads/main ]; then
    example/k8s/github/terraform/tf.sh apply -auto-approve -lock-timeout=10m
else
    example/k8s/github/terraform/tf.sh plan -lock-timeout=10m
fi
"""

# Vets and tests the Terraform provider, fails if its generated docs are stale, and builds the
# snapshot published to metor-io/terraform-provider-mci (export.sh --check), so a release is
# never the first time the export runs (plan 25). The tools come from nixpkgs per task rather
# than the dev shell; tfplugindocs reads the schema through terraform, which is unfree there.
PROVIDER = """\
set -euo pipefail
cd src/terraform-provider-mci
export CGO_ENABLED=0 GOFLAGS=-modcacherw NIXPKGS_ALLOW_UNFREE=1
export GOPATH="$METOR_CI_WORKDIR/go" GOCACHE="$METOR_CI_WORKDIR/go-cache"
nix shell --impure --inputs-from .. nixpkgs#go nixpkgs#terraform nixpkgs#terraform-plugin-docs \\
    -c bash -euo pipefail -c 'go vet ./...; go test ./...; tfplugindocs generate --provider-name mci'
if [ -n "$(git status --porcelain -- docs)" ]; then
    git status --short -- docs
    echo "docs/ is stale: run tfplugindocs generate --provider-name mci in terraform-provider-mci"
    exit 1
fi
./export.sh --check
"""

# Publishes the provider to metor-io/terraform-provider-mci (plan 25 §2), from the deployer, whose
# PROVIDER_DEPLOY_KEY is a deploy key with write access to that repository alone. A push to main
# syncs its `main` to this commit's snapshot. A tag terraform-provider-mci/vX.Y.Z commits the
# snapshot on top of its `main` if it differs and pushes vX.Y.Z there, but not `main`, so tagging
# an older commit never rewinds it; the tag starts the repository's signed release workflow. The
# tag must be on main here and CHANGELOG.md must have its section. Without the key the task says
# so and succeeds, so the pipeline still runs elsewhere. GitHub's host key is pinned.
PROVIDER_REPOSITORY = "metor-io/terraform-provider-mci"
PUBLISH_PROVIDER = """\
set -euo pipefail
if [ ! -s "${PROVIDER_DEPLOY_KEY:-}" ]; then
    echo "no PROVIDER_DEPLOY_KEY on this runner: not publishing the provider"
    exit 0
fi
case "$GITHUB_REF" in
    refs/tags/terraform-provider-mci/v*) version=${GITHUB_REF#refs/tags/terraform-provider-mci/} ;;
    *) version= ;;
esac
cd src
if [ -n "$version" ]; then
    git fetch -q --filter=tree:0 --unshallow "https://github.com/$GITHUB_REPOSITORY.git" \\
        refs/heads/main:refs/remotes/origin/main
    git merge-base --is-ancestor HEAD origin/main ||
        { echo "$GITHUB_REF is not on main: not releasing it"; exit 1; }
    grep -qx "## ${version#v}" terraform-provider-mci/CHANGELOG.md ||
        { echo "terraform-provider-mci/CHANGELOG.md has no '## ${version#v}' section"; exit 1; }
fi
key="$METOR_CI_WORKDIR/deploy-key"
known_hosts="$METOR_CI_WORKDIR/known_hosts"
install -m 600 "$PROVIDER_DEPLOY_KEY" "$key"
echo "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl" \\
    > "$known_hosts"
export GIT_SSH_COMMAND="ssh -i $key -o IdentitiesOnly=yes -o UserKnownHostsFile=$known_hosts"
dest="$METOR_CI_WORKDIR/provider"
git clone -q "git@github.com:$PROVIDER_REPOSITORY.git" "$dest"
terraform-provider-mci/export.sh "$dest"
cd "$dest"
git add -A
if git diff --cached --quiet; then
    echo "the snapshot of ${GITHUB_SHA:0:7} is already $PROVIDER_REPOSITORY's main"
else
    git -c user.name=metor-ci -c user.email=metor-ci@users.noreply.github.com \\
        commit -qm "Sync from $GITHUB_REPOSITORY@${GITHUB_SHA:0:7}"
    [ -n "$version" ] || { git push -q origin HEAD:main; echo "synced $PROVIDER_REPOSITORY main"; }
fi
[ -n "$version" ] || exit 0
if git ls-remote --exit-code -q origin "refs/tags/$version" >/dev/null; then
    echo "$PROVIDER_REPOSITORY already has $version: nothing to release"
    exit 0
fi
git tag "$version"
git push -q origin "refs/tags/$version"
echo "tagged $version in $PROVIDER_REPOSITORY: its release workflow signs and publishes it"
"""

# The test task. The shell `nix develop` runs has no `compgen`, so the METOR_CI_* names come
# from `env`. Postgres and MinIO run as children of this shell instead of through `just db-up`
# and `just s3-up`: pg_ctl starts Postgres in a session of its own, where it outlived a
# cancelled task and held the port against every later one on the runner. As children they
# stay in the task's process group, which the runner kills when the task ends, however it ends.
# MinIO takes the dev shell's TEST_S3_* credentials, which the artifact tests read (D204).
# nextest writes its JUnit report under the workspace's own `target/nextest`, not
# CARGO_TARGET_DIR, so it's in the checkout, where the test task's `junit` glob finds it and the
# runner uploads it, pass or fail.
TEST = """\
unset $(env | sed -n 's/^\\(METOR_CI_[A-Za-z0-9_]*\\)=.*/\\1/p')
pg="$PWD/.dev/pg"
rm -rf "$pg"
initdb -D "$pg" -U metor --auth=trust >/dev/null
postgres -D "$pg" -p 54329 -k "$pg" -c listen_addresses=127.0.0.1 >"$pg.log" 2>&1 &
pgpid=$!
s3="$PWD/.dev/minio"
rm -rf "$s3"
mkdir -p "$s3"
MINIO_ROOT_USER="$TEST_S3_ACCESS_KEY" MINIO_ROOT_PASSWORD="$TEST_S3_SECRET_KEY" \\
    minio server "$s3/data" --address 127.0.0.1:54330 --console-address 127.0.0.1:54331 \\
    >"$s3.log" 2>&1 &
s3pid=$!
trap 'kill "$pgpid" "$s3pid" 2>/dev/null || true' EXIT
for _ in $(seq 150); do
    pg_isready -q -h 127.0.0.1 -p 54329 && break
    sleep 0.2
done
pg_isready -q -h 127.0.0.1 -p 54329 || { tail -n 20 "$pg.log"; exit 1; }
createdb -h 127.0.0.1 -p 54329 -U metor metor_ci
MC_HOST_ci="http://$TEST_S3_ACCESS_KEY:$TEST_S3_SECRET_KEY@127.0.0.1:54330" \\
    timeout 30 mc --config-dir "$s3/mc" ready ci >/dev/null || { tail -n 20 "$s3.log"; exit 1; }
cargo nextest run --workspace --locked --no-fail-fast --profile ci"""


build = nix_job(
    "build",
    [
        cargo("build", "cargo build --workspace --all-targets --locked"),
        cargo(
            "clippy",
            "cargo clippy --workspace --all-targets --locked",
            depends_on=["build"],
        ),
        # The suite must not see this job's token or the live server's URL, and it
        # starts its own Postgres in the checkout.
        cargo(
            "test",
            TEST,
            depends_on=["clippy"],
            junit=["src/target/nextest/ci/junit.xml"],
        ),
    ],
)

provider = nix_job("provider", [task("provider", [PROVIDER], depends_on=["checkout"])])

jobs = [
    build,
    provider,
    nix_job(
        "web",
        [cargo("web", "just web\nls -lh dist", artifacts=["src/dist/**/*"])],
    ),
    # After `build`, so publishing never competes with the test suite for the disk, and
    # only commits that pass get images.
    nix_job(
        "images",
        [
            task(
                "publish",
                [PUBLISH],
                depends_on=["checkout"],
                env={"DOCKERHUB_REPOSITORY": DOCKERHUB_REPOSITORY},
            )
        ],
        depends_on=[build],
    ),
    # On the deployer, the only runner that holds the admin token and may reach the state.
    job(
        "terraform",
        [checkout(), task("terraform", [TERRAFORM], depends_on=["checkout"])],
        selector=contains("tags", "deploy"),
        depends_on=[build],
    ),
]

# Only main and provider release tags publish, and only commits whose build and provider checks
# pass.
ref = os.environ.get("GITHUB_REF", "")
if ref == "refs/heads/main" or ref.startswith("refs/tags/terraform-provider-mci/v"):
    jobs.append(
        job(
            "provider-publish",
            [
                checkout(),
                task(
                    "publish",
                    [PUBLISH_PROVIDER],
                    depends_on=["checkout"],
                    env={"PROVIDER_REPOSITORY": PROVIDER_REPOSITORY},
                ),
            ],
            selector=contains("tags", "deploy"),
            depends_on=[build, provider],
        )
    )

submit(jobs)
