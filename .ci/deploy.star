# The Deploy gate (plan 26) that the `images` job offers once it has pushed a commit's images.
# Pressing it rolls the cluster's server and runners to that commit's Docker Hub tags. `images`
# passes the commit as a value, so each gate deploys its own, and the gate records who did.
#
# The job runs on the deployer (example/k8s/github/deployer/deployer.yaml), the only runner tagged
# `deploy`, whose ServiceAccount may patch those two workloads and nothing else. kubectl comes
# from the commit's own flake inputs. The env name isn't GITHUB_SHA: the reporter would post the
# deploy as the commit's status.

DEPLOY = """
set -euo pipefail
tag=${DEPLOY_SHA:0:7}
image=docker.io/sphw/metor-ci
nix shell --inputs-from "github:metor-io/ci/$DEPLOY_SHA" nixpkgs#kubectl -c bash -euo pipefail -s "$tag" "$image" <<'SH'
tag=$1 image=$2
# Pulled from Docker Hub, so the imported images' imagePullPolicy Never has to go too.
roll() {
    local kind=$1 name=$2 container=$3
    kubectl -n metor-ci patch "$kind" "$name" -p "{\\"spec\\": {\\"template\\": {\\"spec\\": {\\"containers\\": [
        {\\"name\\": \\"$container\\", \\"image\\": \\"$image:$container-$tag\\", \\"imagePullPolicy\\": \\"IfNotPresent\\"}]}}}}"
}
roll deployment metor-ci-server server
roll statefulset metor-ci-runner runner
kubectl -n metor-ci rollout status deployment/metor-ci-server --timeout=10m
# A runner drains before it stops (D40), so this waits for the job it's running, if any.
kubectl -n metor-ci rollout status statefulset/metor-ci-runner --timeout=65m
echo "deployed $image:server-$tag and $image:runner-$tag"
SH
"""

def main(ctx = None):
    return job(
        "deploy",
        [task("deploy", [DEPLOY], env = {"DEPLOY_SHA": ctx.values["sha"]}, timeout = 80 * 60)],
        runner = runner.contains("tags", "deploy"),
    )
