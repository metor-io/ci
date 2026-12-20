# A run that stops to ask people what to do (plan 26):
#
#   metor-ci spec apply -f example/specs/gates.star
#   metor-ci spec run gates -a sha=abc123
#
# `build` runs first. Then the `HIL tests` gate opens, where someone composes the bench tests to
# run, or picks a preset. `release` waits for them. The run is then over, and `Deploy` is offered
# as an optional gate, which can be run again for another environment.

BENCHES = ["bench-a", "bench-b"]

def flash(bench = choice(BENCHES, default = "bench-a", description = "The bench to flash"), ctx = None):
    return job("flash " + bench, [
        task("flash", "echo flashing %s onto %s; sleep 4" % (ctx.values["sha"], bench)),
    ])

def soak(
        bench = choice(BENCHES, default = "bench-a"),
        seconds = integer(20, min = 1, max = 600, description = "How long to run")):
    return job("soak %s %ds" % (bench, seconds), [
        task("soak", "for i in $(seq %d); do echo tick $i; sleep 1; done" % seconds),
    ])

def report():
    return job("report", [task("report", "echo every stage before this one passed")])

def hil(plan = stages(
        [
            block("Flash", flash, description = "Write this build to a bench"),
            block("Soak", soak, description = "Keep a bench under load"),
            block("Report", report, description = "Sum up the stages before it"),
        ],
        presets = {
            "Smoke": [stage("Flash", id = "flash")],
            "Both benches": [
                stage("Flash", id = "flash-a", bench = "bench-a"),
                stage("Flash", id = "flash-b", bench = "bench-b"),
                stage("Soak", id = "soak-a", after = ["flash-a"], bench = "bench-a"),
                stage("Soak", id = "soak-b", after = ["flash-b"], bench = "bench-b", seconds = 30),
                stage("Report", id = "report", after = ["soak-a", "soak-b"]),
            ],
        },
        description = "The tests to run on the benches")):
    return plan.jobs()

def deploy(
        env = choice(["staging", "prod"], description = "Where to"),
        ctx = None):
    return job("deploy " + env, [
        task("deploy", "echo deploying %s to %s; sleep 3" % (ctx.values["sha"], env)),
    ])

def main(sha = string("abc123", description = "The commit to build")):
    values = {"sha": sha}
    build = job("build", [task("build", "echo building; sleep 3")])
    tests = gate("HIL tests", hil, depends_on = [build], values = values)
    release = job("release", [task("release", "echo releasing; sleep 2")], depends_on = [tests])
    return [
        build,
        tests,
        release,
        gate("Deploy", deploy, depends_on = [release], values = values, optional = True),
    ]
