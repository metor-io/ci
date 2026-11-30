# A spec to try runs and the run dialog on (plan 14). Apply it with
#   metor-ci spec apply -f example/specs/release.star
# then run it from the GUI's Specs page or with
#   metor-ci spec run release -a ref=main --wait

def build(platform, ref):
    return job(
        "build-" + platform,
        [
            task("checkout", "echo checking out " + shell_quote(ref)),
            task("compile", ["sleep 2", "echo compiled for " + platform], depends_on = ["checkout"]),
        ],
    )

def main(
        ref = string("main", description = "Branch or tag to build"),
        platforms = choices(["linux", "macos", "windows"], default = ["linux", "macos"]),
        shards = integer(3, min = 1, max = 8, description = "Test shards"),
        env = choice(["staging", "prod"], default = "staging", description = "Where to deploy"),
        dry_run = boolean(False, description = "Build and test, but don't deploy"),
        ctx = None):
    builds = [build(p, ref) for p in platforms]
    shard_jobs = [
        job("shard-%d" % i, [task("test", ["sleep %d" % (i + 1), "echo shard %d passed" % i])])
        for i in range(shards)
    ]
    test = job("test", [task("plan", "echo %d shards" % shards)], depends_on = builds, children = shard_jobs)
    jobs = builds + [test]
    if not dry_run:
        jobs.append(job(
            "deploy-" + env,
            [task("deploy", "echo deploying %s run %d to %s" % (ref, ctx.run.number, env))],
            depends_on = [test],
        ))
    return jobs
