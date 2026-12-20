# A run that stops to ask people what to do (plan 26):
#
#   metor-ci spec apply -f example/specs/gates.star
#   metor-ci spec run gates -a sha=abc123
#
# `build` runs first. Then the `HIL tests` gate opens, where someone composes the bench tests to
# run, or picks a preset. `release` waits for them. The run is then over, and `Deploy` is offered
# as an optional gate, which can be run again for another environment.

BENCHES = ["bench-a", "bench-b"]

# What `Flash` asks for depends on the bench: it runs again whenever a value changes.
def flash_form(v):
    fields = {"bench": choice(BENCHES, default = "bench-a", description = "The bench to flash")}
    if v.bench == "bench-a":
        fields["voltage"] = number(3.3, min = 1.8, max = 5, description = "The supply, in volts")
    else:
        fields["slot"] = choice(["left", "right"], description = "Where the board sits")
    return fields

def flash(v = form(flash_form), ctx = None):
    where = "at %s V" % v.voltage if v.bench == "bench-a" else "in the %s slot" % v.slot
    return job("flash " + v.bench, [
        task("flash", "echo flashing %s onto %s %s; sleep 4" % (ctx.values["sha"], v.bench, where)),
    ])

def soak(
        bench = choice(BENCHES, default = "bench-a"),
        seconds = integer(20, min = 1, max = 600, description = "How long to run")):
    return job("soak %s %ds" % (bench, seconds), [
        task("soak", "for i in $(seq %d); do echo tick $i; sleep 1; done" % seconds),
    ])

# `to` has no default, so adding this stage asks for it first.
def report(to = string(description = "Who to tell")):
    return job("report", [task("report", "echo telling %s that every stage before this passed" % to)])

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
                stage("Flash", id = "flash-b", bench = "bench-b", slot = "left"),
                stage("Soak", id = "soak-a", after = ["flash-a"], bench = "bench-a"),
                stage("Soak", id = "soak-b", after = ["flash-b"], bench = "bench-b", seconds = 30),
                stage("Report", id = "report", after = ["soak-a", "soak-b"], to = "everyone"),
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
