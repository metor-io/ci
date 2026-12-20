use metor_ci_types::spec::InputKind;
use serde_json::json;

use super::*;

fn run(program: &str, args: &Map<String, Json>, ctx: &Json) -> Result<Run, Error> {
    Program::new(program).run(args, ctx)
}

fn describe(program: &str) -> Result<Described, Error> {
    Program::new(program).describe()
}

fn obj(v: Json) -> Map<String, Json> {
    v.as_object().cloned().unwrap()
}

const RELEASE: &str = r#"
def build(platform):
    return job(
        "build-" + platform,
        [task("compile", "make " + platform), task("test", ["make test"], depends_on = ["compile"])],
        runner = runner.contains("tags", platform),
    )

def main(
    env = choice(["staging", "prod"], default = "staging", description = "Where to deploy"),
    platforms = choices(["linux", "macos", "windows"], default = ["linux"]),
    shards = integer(2, min = 1, max = 8),
    dry_run = boolean(),
    ref = string(None, pattern = "[a-z0-9/._-]+"),
    ctx = None,
):
    print("building", ref, "for", platforms)
    builds = [build(p) for p in platforms]
    shard_jobs = [job("shard-%d" % i, [task("run", "echo %d" % i)]) for i in range(shards)]
    test = job("test", [task("spawn", "true")], depends_on = builds, children = shard_jobs)
    deploy = job(
        "deploy-" + env,
        [task("deploy", "deploy %s %s" % (env, ctx.run.number))],
        depends_on = [test],
        queue = "deploys",
    )
    return builds + [test] if dry_run else builds + [test, deploy]
"#;

#[test]
fn inputs_come_from_mains_defaults() {
    let inputs = inputs_of(RELEASE).unwrap();
    let names: Vec<&str> = inputs.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["env", "platforms", "shards", "dry_run", "ref"]);
    assert_eq!(
        inputs[0].kind,
        InputKind::Choice {
            options: vec!["staging".into(), "prod".into()]
        }
    );
    assert_eq!(inputs[0].default, Some(json!("staging")));
    assert_eq!(inputs[0].description.as_deref(), Some("Where to deploy"));
    assert_eq!(
        inputs[2].kind,
        InputKind::Integer {
            min: Some(1),
            max: Some(8)
        }
    );
    assert!(inputs[4].required() && !inputs[3].required());
}

#[test]
fn specs_need_main_and_input_defaults() {
    let invalid = |src: &str| match inputs_of(src) {
        Err(Error::Invalid(m)) => m,
        other => panic!("{other:?}"),
    };
    assert!(invalid("x = 1").contains("does not define main"));
    assert!(invalid("def main(ref = 'main'):\n    return []").contains("`ref`"));
    assert!(invalid("def main(*args):\n    return []").contains("*args"));
    // A default that breaks its own rules is caught when the spec is saved.
    match inputs_of("def main(n = integer(20, max = 10)):\n    return []") {
        Err(Error::Failed(m)) => assert!(m.contains("at most 10"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(inputs_of("def main(:"), Err(Error::Syntax(_))));
    assert!(
        matches!(
            inputs_of("load('x.star', 'y')\ndef main():\n    return []"),
            Err(Error::Syntax(_))
        ),
        "no load()"
    );
}

#[test]
fn runs_build_a_tree_of_jobs() {
    let args = obj(json!({"ref": "main", "platforms": "macos,linux", "shards": "3"}));
    let ctx = json!({"run": {"number": 42}, "spec": {"name": "release", "revision": 1}});
    let run = run(RELEASE, &args, &ctx).unwrap();
    assert_eq!(
        Json::Object(run.args.clone()),
        json!({"env": "staging", "platforms": ["linux", "macos"], "shards": 3,
               "dry_run": false, "ref": "main"})
    );
    assert_eq!(run.printed, ["building main for [\"linux\", \"macos\"]"]);
    let o = &run.output;
    let names: Vec<&str> = o
        .jobs
        .iter()
        .map(|j| j.job.name.as_deref().unwrap())
        .collect();
    assert_eq!(
        names,
        ["build-linux", "build-macos", "test", "deploy-staging"]
    );
    // Keys follow tree order: the test job's three shards come right after it.
    let keys: Vec<u32> = o.walk().iter().map(|j| j.key).collect();
    assert_eq!(keys, (0..7).collect::<Vec<_>>());
    let test = &o.jobs[2];
    assert_eq!(test.after, [0, 1]);
    assert_eq!(test.children.len(), 3);
    assert_eq!(o.jobs[3].after, [2]);
    assert_eq!(o.jobs[3].job.tasks[0].cmds, ["deploy staging 42"]);
    assert_eq!(
        serde_json::to_value(&o.jobs[0].job.runner_selector).unwrap(),
        json!({"kind": "contains", "key": "tags", "value": "linux"})
    );
    assert_eq!(o.jobs[0].job.tasks[1].depends_on[0].as_str(), "compile");
    // Running again gives the same output.
    assert_eq!(Program::new(RELEASE).run(&args, &ctx).unwrap().output, *o);
}

#[test]
fn bad_args_and_outputs_are_reported() {
    match run(
        RELEASE,
        &obj(json!({"shards": 99, "bogus": 1})),
        &Json::Null,
    ) {
        Err(Error::Args(p)) => {
            let names: Vec<&str> = p.iter().map(|p| p.input.as_str()).collect();
            assert_eq!(names, ["shards", "ref", "bogus"]);
        }
        other => panic!("{other:?}"),
    }
    let output = |src: &str| match run(src, &Map::new(), &Json::Null) {
        Err(Error::Output(m)) => m,
        other => panic!("{other:?}"),
    };
    assert!(output("def main():\n    return 3").contains("must return a job()"));
    assert!(
        output("def main():\n    a = job('a', [task('t', 'true')])\n    return [a, a]")
            .contains("more than once")
    );
    assert!(
        output(
            "def main():\n    a = job('a', [task('t', 'true')])\n    \
         return [job('b', [task('t', 'true')], depends_on = [a])]"
        )
        .contains("not returned by main")
    );
    match run("def main():\n    fail('nope')", &Map::new(), &Json::Null) {
        Err(Error::Failed(m)) => assert!(m.contains("nope"), "{m}"),
        other => panic!("{other:?}"),
    }
    match run(
        "def main():\n    return job('x', [task('a b', 'true')])",
        &Map::new(),
        &Json::Null,
    ) {
        Err(Error::Failed(m)) => assert!(m.contains("task id"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn jobs_may_depend_on_jobs_elsewhere_in_the_tree() {
    // A child may depend on a job outside its own subtree, and on a sibling. It can't name its
    // own ancestor: a job's value only exists after its children are built.
    let src = "def main():\n    \
               p = job('p', [task('t', 'true')])\n    \
               q = job('q', [task('t', 'true')], children = [job('c', [task('t', 'true')], depends_on = [p])])\n    \
               s = job('s', [task('t', 'true')])\n    \
               return [p, q, job('top', [task('t', 'true')], children = [s, \
               job('d', [task('t', 'true')], depends_on = [s])])]";
    let out = run(src, &Map::new(), &Json::Null).unwrap().output;
    let c = &out.jobs[1].children[0];
    assert_eq!(c.after, [out.jobs[0].key]);
    let top = &out.jobs[2];
    assert_eq!(top.children[1].after, [top.children[0].key]);
}

#[test]
fn runaway_programs_hit_the_step_limit() {
    let src =
        "def main():\n    n = 0\n    for i in range(1000000000):\n        n += i\n    return []";
    match run(src, &Map::new(), &Json::Null) {
        Err(Error::Limit(_)) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn expressions_read_payloads_by_field_or_key() {
    let vars = obj(json!({
        "body": {"ref": "refs/heads/main", "after": "abc123", "commits": [{"id": "1"}],
                 "repository": {"full_name": "metor-io/ci"}},
        "headers": {"x-github-event": "push"},
    }));
    let when = "headers['x-github-event'] == 'push' and body.ref == 'refs/heads/main'";
    assert_eq!(eval_when(when, &vars), Ok(true));
    assert_eq!(
        eval_when("'deleted' in body and body.deleted", &vars),
        Ok(false)
    );
    assert_eq!(
        eval(
            "{'ref': body.ref.removeprefix('refs/heads/'), 'sha': body.after, \
              'repo': body.repository['full_name'], 'n': len(body.commits)}",
            &vars
        ),
        Ok(json!({"ref": "main", "sha": "abc123", "repo": "metor-io/ci", "n": 1}))
    );
    assert_eq!(
        eval("getattr(body, 'pusher', None)", &vars),
        Ok(Json::Null),
        "optional fields"
    );
    match eval_when("body.nope == 1", &vars) {
        Err(Error::Failed(_)) => {}
        other => panic!("{other:?}"),
    }
    assert!(check_expr("body.ref ==").is_err());
    assert!(check_expr("claims.tid == '9188040d'").is_ok());
}

#[test]
fn identity_when_and_args_helpers() {
    let who = metor_ci_types::Identity {
        subject: "583231".into(),
        email: Some("ada@example.com".into()),
        name: "ada".into(),
        groups: vec!["metor-io".into(), "metor-io/core".into()],
        claims: json!({"tid": "t-1", "login": "ada"}),
    };
    assert_eq!(
        eval_identity_when("claims.tid == 't-1' and 'metor-io/core' in groups", &who),
        Ok(true)
    );
    assert_eq!(eval_identity_when("name != 'ada'", &who), Ok(false));
    assert!(eval_identity_when("claims.nope.deeper", &who).is_err());
    let vars = obj(json!({"body": {"ref": "refs/heads/x y"}}));
    assert_eq!(
        eval_args("{'cmd': 'echo ' + shell_quote(body.ref)}", &vars),
        Ok(obj(json!({"cmd": "echo 'refs/heads/x y'"})))
    );
    assert!(matches!(eval_args("[1]", &vars), Err(Error::Output(_))));
    // GitHub's form-encoded `payload=` is JSON inside a field.
    let form = obj(json!({"body": {"payload": "{\"ref\": \"main\"}"}}));
    assert_eq!(
        eval("json.decode(body.payload)['ref']", &form),
        Ok(json!("main"))
    );
}

/// The k8s GitHub example's spec and webhook (example/k8s/github), run against a push.
#[test]
fn the_github_example_runs_for_a_push_only() {
    let program = include_str!("../../../example/k8s/github/terraform/github.star");
    let when = include_str!("../../../example/k8s/github/terraform/webhook_when.star").trim();
    let args = include_str!("../../../example/k8s/github/terraform/webhook_args.star").trim();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let tag_object = "fedcba9876543210fedcba9876543210fedcba98";
    let push = |event: &str, repo: &str, r#ref: &str| {
        let after = if r#ref.starts_with("refs/tags/") {
            tag_object
        } else {
            sha
        };
        obj(json!({
            "headers": {"x-github-event": event},
            "body": {"ref": r#ref, "after": after, "deleted": false,
                     "head_commit": {"id": sha},
                     "repository": {"full_name": repo}},
        }))
    };
    let vars = push("push", "metor-io/ci", "refs/heads/main");
    assert_eq!(eval_when(when, &vars), Ok(true));
    for skipped in [
        push("ping", "metor-io/ci", "refs/heads/main"),
        push("push", "someone/fork", "refs/heads/main"),
        push("push", "metor-io/ci", "refs/tags/v1"),
        push("push", "metor-io/ci", "refs/tags/terraform-provider-mci-v1"),
    ] {
        assert_eq!(eval_when(when, &skipped), Ok(false));
    }
    // A provider release tag runs, and builds the commit an annotated tag points to.
    let release = push(
        "push",
        "metor-io/ci",
        "refs/tags/terraform-provider-mci/v0.1.0",
    );
    assert_eq!(eval_when(when, &release), Ok(true));
    let release_args = eval_args(args, &release).unwrap();
    assert_eq!(release_args["sha"], sha);
    assert_eq!(
        release_args["ref"],
        "refs/tags/terraform-provider-mci/v0.1.0"
    );
    let args = eval_args(args, &vars).unwrap();
    let inputs = inputs_of(program).unwrap();
    assert_eq!(inputs.len(), 3);
    let out = run(program, &args, &Json::Null).unwrap().output;
    let job = &out.jobs[0].job;
    assert_eq!(job.name.as_deref(), Some("github"));
    assert_eq!(job.tasks[0].env_vars["GITHUB_SHA"], sha);
    assert!(
        job.tasks[0].cmds.iter().all(|c| !c.contains(sha)),
        "cmds stay literal"
    );
}

fn inputs_of(program: &str) -> Result<Vec<Input>, Error> {
    describe(program).map(|d| d.inputs)
}

#[test]
fn metadata_labels_runs_jobs_tasks_and_specs() {
    let program = "METADATA = {'git.repo': 'https://github.com/metor-io/ci'}\n\
        def main(sha = string('abc')):\n    \
            t = task('make', 'make', metadata = {'artifact': {'url': 'https://x/a', 'label': 'a'}})\n    \
            j = job('build', [t], metadata = {'git.commit': sha})\n    \
            return run([j], metadata = {'git.branch': 'main'})";
    let described = describe(program).unwrap();
    assert_eq!(
        described.metadata.get("git.repo"),
        Some(&serde_json::json!("https://github.com/metor-io/ci"))
    );
    let out = run(program, &Default::default(), &serde_json::json!({}))
        .unwrap()
        .output;
    assert_eq!(
        out.metadata.get("git.branch"),
        Some(&serde_json::json!("main"))
    );
    let job = &out.jobs[0].job;
    assert_eq!(
        job.metadata.get("git.commit"),
        Some(&serde_json::json!("abc"))
    );
    assert!(job.tasks[0].metadata.get("artifact").is_some());

    // Bad keys fail where they are written.
    let bad = "def main():\n    return job('j', [task('t', 'true')], metadata = {'Bad': 1})";
    let err = run(bad, &Default::default(), &serde_json::json!({})).unwrap_err();
    assert!(err.to_string().contains("job \"j\" metadata"), "{err}");
    assert!(matches!(
        describe("METADATA = [1]\ndef main():\n    return []"),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn print_and_job_tree_host_memory_are_bounded() {
    let print_bomb = r#"
def main():
    s = "x" * 100000
    for _ in range(50):
        print(s)
    return job("j", [task("t", ["true"])])
"#;
    assert!(matches!(
        run(print_bomb, &Map::new(), &Json::Null),
        Err(Error::Limit(_))
    ));
    // Expression evaluators discard print() output instead of buffering it.
    let expr_print = r#"
s = "x" * 100000
[print(s) for _ in range(50)]
True
"#;
    assert_eq!(eval_when(expr_print, &Map::new()), Ok(true));

    // Exponential children cloning is stopped before cloning 2^25 nodes.
    let clone_bomb = r#"
def main():
    j = job("j", [task("t", ["true"])])
    for _ in range(25):
        j = job("j", [task("t", ["true"])], children=[j, j])
    return j
"#;
    assert!(matches!(
        run(clone_bomb, &Map::new(), &Json::Null),
        Err(Error::Failed(_))
    ));

    // Deep linear nesting is capped before overflowing the stack in renumber/Drop.
    let deep_bomb = r#"
def main():
    j = job("j", [task("t", ["true"])])
    for _ in range(100):
        j = job("j", [task("t", ["true"])], children=[j])
    return j
"#;
    assert!(matches!(
        run(deep_bomb, &Map::new(), &Json::Null),
        Err(Error::Failed(_))
    ));
}

#[test]
fn tasks_declare_artifacts_and_junit() {
    let program = "def main():\n    \
        return job('build', [task('t', 'make', artifacts = ['dist/*.tar.gz'], junit = 'junit.xml')])";
    let out = run(program, &Default::default(), &serde_json::json!({}))
        .unwrap()
        .output;
    let t = &out.jobs[0].job.tasks[0];
    assert_eq!(t.artifacts, ["dist/*.tar.gz"]);
    assert_eq!(t.junit, ["junit.xml"]);
    let bad = "def main():\n    return job('j', [task('t', 'true', artifacts = [1])])";
    let err = run(bad, &Default::default(), &serde_json::json!({})).unwrap_err();
    assert!(
        err.to_string().contains("artifacts must be strings"),
        "{err}"
    );
}

// ---------- gates and stages (plan 26) ----------

/// The example of plan 26 §1.
const HIL: &str = r#"
def flash(bench = choice(["bench-a", "bench-b"]), ctx = None):
    return job("flash " + bench, [task("flash", "./flash.sh", env = {"SHA": ctx.values["sha"]})])

def hil(
        plan = stages(
            blocks = [block("Flash", flash), block("Soak", spec = "hil-soak")],
            presets = {
                "Smoke": [stage("Flash", bench = "bench-a")],
                "Nightly": [
                    stage("Flash", id = "flash", bench = "bench-b"),
                    stage("Soak", after = ["flash"], hours = 8),
                ],
            }),
        ctx = None):
    return plan.jobs()

def deploy(env = choice(["staging", "prod"]), ctx = None):
    return job("deploy " + env, [task("d", "./deploy.sh")])

def main(sha = string(None)):
    v = {"sha": sha}
    build = job("build", [task("build", "make")])
    tests = gate("HIL tests", hil, depends_on = [build], values = v, timeout = 3600)
    release = job("release", [task("r", "./release.sh")], depends_on = [tests])
    return [build, tests, release,
            gate("Deploy", deploy, depends_on = [release], values = v, optional = True)]
"#;

const SOAK: &str = r#"
def main(hours = integer(4, min = 1), ctx = None):
    print("soaking for", hours)
    return run([job("soak %dh by %s@%d" % (hours, ctx.spec.name, ctx.spec.revision),
                    [task("t", "./soak.sh")])], metadata = {"git.branch": "x"})
"#;

fn specs() -> Specs {
    let source = SpecSource {
        pin: SpecPin {
            spec: metor_ci_types::JobSpecId(3),
            revision: 7,
        },
        program: SOAK.into(),
        inputs: describe(SOAK).unwrap().inputs,
        dynamic: false,
    };
    [("hil-soak".to_owned(), source)].into()
}

fn submit(program: &str, entry: &str, args: Json) -> Result<Run, Error> {
    Program::new(program)
        .with_entry(entry)
        .with_specs(specs())
        .run(&obj(args), &json!({"values": {"sha": "abc"}}))
}

/// Each job's name with the names of the jobs it runs after.
fn edges(o: &SpecOutput) -> Vec<(String, Vec<String>)> {
    let all = o.walk();
    let name = |k: &u32| all[*k as usize].job.name.clone().unwrap();
    all.iter()
        .map(|j| (name(&j.key), j.after.iter().map(name).collect()))
        .collect()
}

/// Runs a function `f` whose `plan` offers blocks over the functions `a`, `b` and `none`.
fn plan_edges(body: &str, stages: Json) -> Result<Vec<(String, Vec<String>)>, Error> {
    let program = format!(
        "def a(n = integer(1)):\n    return [job('a%d.%d' % (n, i), [task('t', 'x')]) for i in range(n)]\n\
         def none():\n    return []\n\
         def opt():\n    return gate('opt', none, optional = True)\n\
         def f(plan = stages([block('a', a), block('none', none), block('opt', opt)])):\n    {body}"
    );
    submit(&program, "f", json!({"plan": {"stages": stages}})).map(|r| edges(&r.output))
}

fn pairs(v: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    v.iter()
        .map(|(n, a)| (n.to_string(), a.iter().map(ToString::to_string).collect()))
        .collect()
}

#[test]
fn gates_carry_the_program_and_their_values() {
    let out = run(HIL, &obj(json!({"sha": "abc"})), &Json::Null)
        .unwrap()
        .output;
    assert_eq!(
        edges(&out),
        pairs(&[
            ("build", &[]),
            ("HIL tests", &["build"]),
            ("release", &["HIL tests"]),
            ("Deploy", &["release"]),
        ])
    );
    let hil = out.jobs[1].job.gate.as_ref().unwrap();
    assert_eq!((hil.entry.as_str(), hil.optional), ("hil", false));
    assert_eq!(hil.program, HIL);
    assert_eq!(hil.timeout_secs, Some(3600));
    assert_eq!(Json::Object(hil.values.clone()), json!({"sha": "abc"}));
    assert!(out.jobs[3].job.gate.as_ref().unwrap().optional);
}

#[test]
fn gate_functions_are_described_by_name() {
    let program = Program::new(HIL).with_entry("hil");
    let InputKind::Stages { blocks, presets } = &program.describe().unwrap().inputs[0].kind else {
        panic!("not a stages input")
    };
    assert_eq!(blocks[0].inputs[0].name, "bench");
    assert!(!blocks[1].is_resolved() && blocks[1].inputs.is_empty());
    assert_eq!(presets[1].plan.stages[1].id, "s1", "numbered, unlike flash");

    let resolved = program.clone().with_specs(specs()).describe().unwrap();
    let InputKind::Stages { blocks, .. } = &resolved.inputs[0].kind else {
        panic!("not a stages input")
    };
    assert_eq!(blocks[1].inputs[0].name, "hours");
    assert_eq!(blocks[1].spec.as_ref().unwrap().pin.unwrap().revision, 7);

    // Once the spec is known, presets that use it are checked too.
    let bad = HIL.replace("hours = 8", "hours = 0");
    assert!(Program::new(&bad).with_entry("hil").describe().is_ok());
    let err = Program::new(&bad)
        .with_entry("hil")
        .with_specs(specs())
        .describe()
        .unwrap_err();
    assert!(
        err.to_string().contains("hours must be at least 1"),
        "{err}"
    );
    assert!(matches!(
        Program::new(HIL).with_entry("nope").describe(),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_submission_runs_its_functions_and_specs() {
    let got = submit(HIL, "hil", json!({"plan": "preset:Nightly"})).unwrap();
    assert_eq!(
        edges(&got.output),
        pairs(&[
            ("flash bench-b", &[]),
            ("soak 8h by hil-soak@7", &["flash bench-b"]),
        ])
    );
    assert_eq!(got.output.jobs[0].job.tasks[0].env_vars["SHA"], "abc");
    assert_eq!(got.output.jobs[0].stage.as_deref(), Some("flash"));
    assert!(got.output.metadata.is_empty(), "a block's run() has no run");
    assert_eq!(got.printed, ["soaking for 8"]);
    assert_eq!(got.args["plan"]["stages"][1]["args"]["hours"], 8);

    let empty = submit(HIL, "hil", json!({"plan": {"stages": []}})).unwrap();
    assert!(empty.output.jobs.is_empty());

    // Without the spec, only plans that use it fail.
    let offline = |plan: &str| {
        Program::new(HIL).with_entry("hil").run(
            &obj(json!({"plan": plan})),
            &json!({"values": {"sha": "abc"}}),
        )
    };
    assert!(offline("preset:Smoke").is_ok());
    let err = offline("preset:Nightly").unwrap_err().to_string();
    assert!(
        err.contains("stage \"s1\"") && err.contains("isn't available here"),
        "{err}"
    );
}

#[test]
fn stages_wait_for_every_job_of_the_stages_before_them() {
    let diamond = json!([
        {"id": "last", "block": "a", "args": {"n": 1}, "after": ["x", "y"]},
        {"id": "x", "block": "a", "args": {"n": 2}},
        {"id": "y", "block": "a", "args": {"n": 3}},
    ]);
    let want: &[(&str, &[&str])] = &[
        ("a2.0", &[]),
        ("a2.1", &[]),
        ("a3.0", &[]),
        ("a3.1", &[]),
        ("a3.2", &[]),
        ("a1.0", &["a2.0", "a2.1", "a3.0", "a3.1", "a3.2"]),
    ];
    assert_eq!(
        plan_edges("return plan.jobs()", diamond).unwrap(),
        pairs(want)
    );
}

#[test]
fn a_stage_without_jobs_to_wait_for_passes_its_order_on() {
    for between in ["none", "opt"] {
        let got = plan_edges(
            "s = job('setup', [task('t', 'x')])\n    return [s] + plan.jobs(after = s)",
            json!([
                {"id": "one", "block": between},
                {"id": "two", "block": "a", "args": {"n": 1}, "after": ["one"]},
                {"id": "three", "block": between, "after": ["two"]},
                {"id": "four", "block": "a", "args": {"n": 2}, "after": ["three"]},
            ]),
        )
        .unwrap();
        let of = |name: &str| got.iter().find(|(n, _)| n == name).unwrap().1.clone();
        assert_eq!(of("a1.0"), ["setup"], "{between}");
        assert_eq!(of("a2.1"), ["a1.0"], "{between}");
    }
}

#[test]
fn functions_can_read_the_plan() {
    let body = "if not plan or plan.stages[0].args['n'] > 2:\n        fail('no tickets left')\n    \
                return plan.jobs(after = 12)";
    let stages = |n: i64| json!([{"id": "s", "block": "a", "args": {"n": n}}]);
    assert!(plan_edges(body, stages(1)).is_ok());
    for refused in [stages(3), json!([])] {
        match plan_edges(body, refused) {
            Err(Error::Failed(m)) => assert!(m.contains("no tickets left"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_failing_block_names_its_stage() {
    let program = |body: &str| {
        format!(
            "def b():\n    {body}\ndef f(plan = stages([block('b', b)])):\n    return plan.jobs()"
        )
    };
    let plan = json!({"plan": {"stages": [{"id": "soak", "block": "b"}]}});
    // "ticket" and "cancel" must not read as the evaluator's own limits.
    match submit(
        &program("fail('the ticket was cancelled')"),
        "f",
        plan.clone(),
    ) {
        Err(Error::Failed(m)) => assert!(m.contains("\"soak\"") && m.contains("ticket"), "{m}"),
        other => panic!("{other:?}"),
    }
    match submit(&program("return 3"), "f", plan.clone()) {
        Err(Error::Failed(m)) => assert!(m.contains("b must return a job()"), "{m}"),
        other => panic!("{other:?}"),
    }
    let endless = program("return [job('x', []) for i in range(1000000000) if i < 0]");
    assert!(matches!(submit(&endless, "f", plan), Err(Error::Limit(_))));
}

#[test]
fn wide_stages_are_bounded() {
    let wide = |id: &str, after: &[&str]| json!({"id": id, "block": "a", "args": {"n": 4000}, "after": after});
    let err = plan_edges(
        "return plan.jobs()",
        json!([wide("x", &[]), wide("y", &["x"])]),
    );
    assert!(
        matches!(&err, Err(Error::Failed(m)) if m.contains("maximum size")),
        "{err:?}"
    );
}

#[test]
fn bad_gates_and_stages_are_refused() {
    let refused = |body: &str, want: &str| {
        let program = format!(
            "def ok(x = string('')):\n    return []\n\
             def plain(x = 1):\n    return []\n\
             def _hidden():\n    return []\n\
             def nested(p = stages([block('ok', ok)])):\n    return []\n\
             J = job('j', [task('t', 'x')])\n\
             O = gate('o', ok, optional = True)\n\
             def main():\n    {body}\n    return J"
        );
        let err = run(&program, &Map::new(), &Json::Null)
            .unwrap_err()
            .to_string();
        assert!(err.contains(want), "{body}: {err}");
    };
    refused("gate('g', lambda: [])", "top level");
    refused(
        "def inner():\n        return []\n    gate('g', inner)",
        "top level",
    );
    refused("gate('g', _hidden)", "top level");
    refused("gate('g', plain)", "parameter `x` of plain");
    refused("gate('g', ok, values = [1])", "values must be a dict");
    refused("gate('g', ok, timeout = 0)", "timeout must be a positive");
    refused(
        "job('x', [], depends_on = O)",
        "nothing can wait for the optional gate(\"o\")",
    );
    refused("job('x', [], children = [O])", "can't be a child job");
    refused("block('b')", "either a function or spec");
    refused("block('b', ok, spec = 's')", "either a function or spec");
    refused("stages([])", "no blocks");
    refused("stages([block('n', nested)])", "can't be nested");
    refused(
        "stages([block('b', ok)], presets = {'p': [stage('c')]})",
        "there is no block",
    );
    refused(
        "stages([block('b', ok)], presets = {'p': [stage('b', y = 1)]})",
        "y is not a declared input",
    );
    refused(
        "stages([block('b', ok)], default = 'gone')",
        "has no preset",
    );
    // Expressions have no program for a gate to carry.
    assert!(eval("gate('g', len)", &Map::new()).is_err());
}

#[test]
fn a_default_plan_is_used_without_an_argument() {
    let src = |default: &str| {
        HIL.replace("bench = \"bench-a\")],", "bench = \"bench-a\")],\n")
            .replace(
                "            }),",
                &format!("            }}, default = {default}),"),
            )
    };
    let names = |default: &str| {
        let out = submit(&src(default), "hil", json!({})).unwrap().output;
        edges(&out).into_iter().map(|(n, _)| n).collect::<Vec<_>>()
    };
    assert_eq!(names("'Smoke'"), ["flash bench-a"]);
    assert_eq!(names("[]"), Vec::<String>::new());
    // The spec's own default is filled in once the spec is known.
    assert_eq!(names("[stage('Soak')]"), ["soak 4h by hil-soak@7"]);
}

// ---------- forms whose fields depend on each other (D300) ----------

/// A bench picks which other settings a flash needs.
const FORMS: &str = r#"
def flash_form(v):
    fields = {"bench": choice(["a", "b"], default = "a")}
    if v.bench == "a":
        fields["voltage"] = number(3.3, max = 5)
    else:
        fields["slot"] = choice(["left", "right"])
    return fields

def flash(v = form(flash_form), ctx = None):
    print("flashing")
    name = "a at %s" % v.voltage if v.bench == "a" else "b in " + v.slot
    return job(name, [task("t", "true", env = {"SHA": ctx.values["sha"]})])

def hil(plan = stages([block("Flash", flash), block("Soak", spec = "hil-soak")], presets = {
        "Both": [stage("Flash", id = "x"), stage("Flash", id = "y", bench = "b", slot = "left")]})):
    return plan.jobs()

def hil_form(v):
    fields = {"tests": boolean(False)}
    if v.tests:
        fields["plan"] = stages([block("Flash", flash)])
    return fields

def outer(v = form(hil_form)):
    return v.plan.jobs() if v.tests else []

def main(v = form(flash_form)):
    return job("main " + v.bench, [task("t", "true")])
"#;

fn names(run: &Run) -> Vec<&str> {
    let jobs = run.output.jobs.iter();
    jobs.map(|j| j.job.name.as_deref().unwrap()).collect()
}

/// The fields `entry` of [`FORMS`] asks for, given `args`.
fn asked(entry: &str, args: Json) -> Vec<String> {
    let form = Program::new(FORMS).with_entry(entry).form(&obj(args));
    form.unwrap().inputs.into_iter().map(|i| i.name).collect()
}

#[test]
fn a_form_asks_for_what_the_values_call_for() {
    let d = Program::new(FORMS).describe().unwrap();
    assert!(d.dynamic);
    let opening: Vec<&str> = d.inputs.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(opening, ["bench", "voltage"], "a default counts as a value");

    assert_eq!(asked("flash", json!({"bench": "b"})), ["bench", "slot"]);
    // What doesn't pass, or belongs to a field that isn't shown, counts as not given.
    assert_eq!(asked("flash", json!({"bench": "c"})), ["bench", "slot"]);
    assert_eq!(
        asked("flash", json!({"slot": "left", "voltage": "x"})),
        ["bench", "voltage"]
    );

    assert_eq!(
        names(&submit(FORMS, "flash", json!({})).unwrap()),
        ["a at 3.3"]
    );
    let b = submit(FORMS, "flash", json!({"bench": "b", "slot": "right"})).unwrap();
    assert_eq!(names(&b), ["b in right"]);
    assert_eq!(b.printed, ["flashing"]);
}

#[test]
fn a_submission_must_fit_the_form_it_leads_to() {
    let says = |args: Json, want: &str| {
        let e = submit(FORMS, "flash", args).unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    };
    says(json!({"bench": "b"}), "slot is required");
    says(json!({"voltage": 9}), "voltage must be at most 5");
    says(
        json!({"bench": "a", "slot": "left"}),
        "slot is not a declared input",
    );
}

#[test]
fn each_stage_of_a_plan_has_its_own_form() {
    let given = json!({"plan": {"stages": [
        {"id": "x", "block": "Flash"},
        {"id": "y", "block": "Flash", "args": {"bench": "b"}},
        {"id": "z", "block": "Soak"},
    ]}});
    let program = Program::new(FORMS).with_entry("hil").with_specs(specs());
    let d = program.describe().unwrap();
    assert!(!d.dynamic && d.inputs[0].has_dynamic_blocks());
    let form = program.form(&obj(given.clone())).unwrap();
    let stages: Vec<(&str, Vec<&str>)> = form.stages["plan"]
        .iter()
        .map(|(id, inputs)| {
            (
                id.as_str(),
                inputs.iter().map(|i| i.name.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        stages,
        [
            ("x", vec!["bench", "voltage"]),
            ("y", vec!["bench", "slot"])
        ]
    );

    let e = submit(FORMS, "hil", given).unwrap_err().to_string();
    assert!(e.contains("plan stage \"y\": slot is required"), "{e}");
    let both = submit(FORMS, "hil", json!({"plan": "preset:Both"})).unwrap();
    assert_eq!(names(&both), ["a at 3.3", "b in left"]);
    assert_eq!(
        both.args["plan"]["stages"][0]["args"],
        json!({"bench": "a", "voltage": 3.3}),
        "defaults are filled in"
    );
}

#[test]
fn a_form_can_offer_a_plan() {
    assert_eq!(asked("outer", json!({})), ["tests"]);
    let args = json!({"tests": true, "plan": {"stages": [{"id": "x", "block": "Flash"}]}});
    assert_eq!(asked("outer", args.clone()), ["tests", "plan"]);
    assert_eq!(names(&submit(FORMS, "outer", args).unwrap()), ["a at 3.3"]);
    assert!(names(&submit(FORMS, "outer", json!({})).unwrap()).is_empty());
}

#[test]
fn a_spec_with_a_form_can_be_a_block() {
    let program = r#"
def hil(plan = stages([block("Flash", spec = "flash")])):
    return plan.jobs()
"#;
    let source = SpecSource {
        pin: SpecPin {
            spec: metor_ci_types::JobSpecId(4),
            revision: 1,
        },
        program: FORMS.into(),
        inputs: describe(FORMS).unwrap().inputs,
        dynamic: true,
    };
    let program = Program::new(program)
        .with_entry("hil")
        .with_specs([("flash".to_owned(), source)].into());
    let args = json!({"plan": {"stages": [
        {"id": "x", "block": "Flash", "args": {"bench": "b", "slot": "left"}}]}});
    let form = program.form(&obj(args.clone())).unwrap();
    assert_eq!(form.stages["plan"]["x"][1].name, "slot");
    let run = program.run(&obj(args), &json!({})).unwrap();
    assert_eq!(names(&run), ["main b"]);
}

#[test]
fn bad_forms_are_refused_when_saved() {
    let says = |body: &str, main: &str, want: &str| {
        let program = format!(
            "def f(v):\n    {body}\ndef main({main}):\n    return []\n\
             def a(v = form(f)):\n    return []"
        );
        let e = describe(&program).unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    };
    let v = "v = form(f)";
    says(
        "return 3",
        v,
        "must return a dict of field names to inputs, not int",
    );
    says("return {'x': 3}", v, "not a int for \"x\"");
    says("return {'a b': string()}", v, "must be an identifier");
    // Nothing has a value the first time.
    says("return {'n': integer(4)} if v.n > 3 else {}", v, "None");
    says(
        "return {} if v.x else {'x': boolean(True)}",
        v,
        "never settles",
    );
    says("return {}", "v = form(f), x = string()", "other inputs too");
    says("return {}", "v = form(len)", "top level");
    let plan = "plan = stages([block('A', a)], presets = {'P': [stage('A', id = 'x', n = 1)]})";
    let program = format!(
        "def f(v):\n    return {{}}\ndef a(v = form(f)):\n    return []\n\
         def main({plan}):\n    return []"
    );
    let e = describe(&program).unwrap_err().to_string();
    assert!(
        e.contains("preset \"P\": stage \"x\": n is not a declared input"),
        "{e}"
    );
}

/// Starlark turns on serde_json's `arbitrary_precision`, so this has to be tested here.
#[test]
fn number_bounds_survive_the_wire() {
    let inputs = describe("def main(n = number(1.5, min = 0.5, max = 5)):\n    return []")
        .unwrap()
        .inputs;
    let text = serde_json::to_string(&inputs).unwrap();
    assert_eq!(serde_json::from_str::<Vec<Input>>(&text).unwrap(), inputs);
}
