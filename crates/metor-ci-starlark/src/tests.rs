use metor_ci_types::spec::InputKind;
use serde_json::json;

use super::*;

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
    assert!(invalid("x = 1").contains("no main"));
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
    assert_eq!(super::run(RELEASE, &args, &ctx).unwrap().output, *o);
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
            .contains("twice")
    );
    assert!(
        output(
            "def main():\n    a = job('a', [task('t', 'true')])\n    \
         return [job('b', [task('t', 'true')], depends_on = [a])]"
        )
        .contains("doesn't return")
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
        let after = if r#ref.starts_with("refs/tags/") { tag_object } else { sha };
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
    let release = push("push", "metor-io/ci", "refs/tags/terraform-provider-mci/v0.1.0");
    assert_eq!(eval_when(when, &release), Ok(true));
    let release_args = eval_args(args, &release).unwrap();
    assert_eq!(release_args["sha"], sha);
    assert_eq!(release_args["ref"], "refs/tags/terraform-provider-mci/v0.1.0");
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
    assert!(err.to_string().contains("artifacts must be strings"), "{err}");
}
