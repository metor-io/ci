//! Plan 26: gates, from opening to submitting, asking again and timing out, and previews.

mod common;

use chrono::TimeDelta;
use common::*;
use metor_ci_auth::Role;
use metor_ci_server::db::ObjectQueries;
use metor_ci_server::tasks::reaper::reap_once;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::spec::JobSpec;
use metor_ci_types::*;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

/// Build, then bench tests people choose, then a release, and an optional deploy after it.
const PIPELINE: &str = r#"
def flash(bench = choice(["a", "b"]), ctx = None):
    return job("flash " + bench, [task("t", "flash " + ctx.values["sha"])],
               runner = runner.contains("tags", bench))

def hil(plan = stages([block("Flash", flash), block("Soak", spec = "soak")],
                      presets = {"Both": [stage("Flash", id = "one", bench = "a"),
                                          stage("Soak", after = ["one"], hours = 8)]}),
        ctx = None):
    if len(plan.stages) > 3:
        fail("at most three stages")
    return plan.jobs()

def deploy(env = choice(["staging", "prod"])):
    return job("deploy " + env, [task("t", "true")])

def main(sha = string("abc")):
    v = {"sha": sha}
    build = job("build", [task("t", "true")])
    tests = gate("HIL", hil, depends_on = [build], values = v)
    release = job("release", [task("t", "true")], depends_on = [tests])
    return [build, tests, release,
            gate("Deploy", deploy, depends_on = [release], values = v, optional = True)]
"#;

const SOAK: &str = "def main(hours = integer(4, min = 1), ctx = None):\n    \
    return job('soak %d r%d' % (hours, ctx.spec.revision), [task('t', 'true')])";

const APPROVE: &str = "def main():\n    return []";
const ONE: &str = "def main(n = integer(1)):\n    return job('job %d' % n, [task('t', 'true')])";

struct Ci {
    server: TestServer,
    db: PgPool,
    user: String,
    runner: RunnerId,
}

impl Ci {
    async fn new(db: PgPool) -> Self {
        let server = spawn_test_server(db.clone()).await;
        let user = server.mint(Role::User, None);
        let runner = new_runner(&db, "r").await.id;
        Self {
            server,
            db,
            user,
            runner,
        }
    }

    /// The pipeline and its soak spec, saved.
    async fn with_specs(db: PgPool) -> Self {
        let ci = Self::new(db).await;
        ci.save("soak", SOAK).await;
        ci.save("pipeline", PIPELINE).await;
        ci
    }

    async fn post_as(&self, token: &str, path: &str, body: Value) -> Resp {
        let path = format!("/api/v1/projects/default/{path}");
        call(
            &self.server.url,
            Method::POST,
            &path,
            Some(token),
            Some(body),
        )
        .await
    }

    async fn post(&self, path: &str, body: Value) -> Resp {
        self.post_as(&self.user, path, body).await
    }

    async fn save(&self, name: &str, program: &str) {
        let body = json!({"name": name, "program": program});
        let r = self
            .post_as(&self.server.admin_token, "job_specs", body)
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
    }

    async fn resave(&self, name: &str, program: &str) {
        let specs = client(&self.server, &self.server.admin_token)
            .project("default")
            .job_specs();
        let r = metor_ci_types::api::Ref::<JobSpec>::parse(name);
        let mut spec = specs.get(r).await.unwrap();
        spec.spec.program = program.into();
        specs.update(&spec).await.unwrap();
    }

    /// Runs the spec and returns its jobs, in the order `main` returned them.
    async fn run(&self, spec: &str) -> Vec<JobId> {
        let r = self
            .post(&format!("job_specs/{spec}/runs"), json!({}))
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        serde_json::from_value(r.body["run"]["jobs"].clone()).unwrap()
    }

    async fn gate(&self, program: &str, extra: Value) -> JobId {
        let mut gate = json!({"program": program});
        gate.as_object_mut()
            .unwrap()
            .extend(extra["gate"].as_object().cloned().unwrap_or_default());
        let deps = extra["depends_on"].as_array().cloned().unwrap_or_default();
        let body = json!({"name": "Gate", "gate": gate, "depends_on": deps});
        let r = self.post("jobs", body).await;
        assert_eq!(r.status, 201, "{}", r.body);
        JobId(r.body["id"].as_i64().unwrap())
    }

    async fn submit(&self, id: JobId, args: Value) -> Resp {
        self.post(&format!("jobs/{id}/submit"), json!({"args": args}))
            .await
    }

    async fn job(&self, id: JobId) -> Object<Job> {
        self.db.get::<Job>(id).await.unwrap()
    }

    async fn state(&self, id: JobId) -> JobStateKind {
        self.job(id).await.spec.state.kind()
    }

    async fn finish(&self, id: JobId, outcome: TaskState) {
        let job = self.job(id).await;
        run_job(&self.db, &job, self.runner, outcome).await;
    }
}

fn ids(r: &Resp) -> Vec<JobId> {
    assert_eq!(r.status, 201, "{}", r.body);
    serde_json::from_value(r.body["jobs"].clone()).unwrap()
}

fn plan(bench: &str) -> Value {
    json!({"plan": {"stages": [{"id": "x", "block": "Flash", "args": {"bench": bench}}]}})
}

#[sqlx::test]
async fn db_a_gate_pauses_its_run_until_it_is_submitted(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    let [build, hil, release, deploy] = ci.run("pipeline").await[..] else {
        panic!("four jobs")
    };
    assert_eq!(ci.state(hil).await, JobStateKind::Blocked);
    assert_eq!(
        ci.submit(hil, plan("a")).await.code(),
        "MCI-3037",
        "not open"
    );
    ci.finish(build, succeeded()).await;
    assert_eq!(ci.state(hil).await, JobStateKind::AwaitingInput);
    assert_eq!(ci.state(release).await, JobStateKind::Blocked);

    // Wrong arguments and the author's own rules leave it open.
    let r = ci.submit(hil, plan("z")).await;
    assert_eq!((r.status, r.code()), (422, "MCI-1032"), "{}", r.body);
    let detail = r.body["details"]["violations"][0]["message"]
        .as_str()
        .unwrap();
    assert!(detail.contains("stage \"x\": bench"), "{detail}");
    let stage = |i: usize| json!({"id": format!("s{i}"), "block": "Soak"});
    let four: Vec<Value> = (0..4).map(stage).collect();
    let r = ci.submit(hil, json!({"plan": {"stages": four}})).await;
    assert_eq!((r.status, r.code()), (422, "MCI-3023"), "{}", r.body);
    assert!(
        r.body["message"]
            .as_str()
            .unwrap()
            .contains("at most three")
    );
    assert_eq!(ci.state(hil).await, JobStateKind::AwaitingInput);

    let made = ids(&ci.submit(hil, json!({"plan": "preset:Both"})).await);
    let [flash, soak] = made[..] else {
        panic!("two jobs: {made:?}")
    };
    let gate = ci.job(hil).await;
    assert_eq!(gate.spec.state.kind(), JobStateKind::Waiting);
    let submission = gate.spec.gate.unwrap().submission.unwrap();
    assert!(matches!(submission.submitted_by, Principal::Token { .. }));
    assert_eq!(submission.args["plan"]["stages"][1]["args"]["hours"], 8);
    let flash_job = ci.job(flash).await;
    assert_eq!(flash_job.name, "flash a");
    assert_eq!(flash_job.spec.tasks[0].cmds, ["flash abc"]);
    assert_eq!(flash_job.spec.parent, Some(hil));
    assert_eq!(flash_job.spec.spec_run, gate.spec.spec_run);
    let soak_job = ci.job(soak).await;
    assert_eq!(
        (soak_job.name.as_str(), soak_job.spec.depends_on),
        ("soak 8 r1", vec![flash])
    );
    assert_eq!(
        ci.submit(hil, plan("a")).await.code(),
        "MCI-3037",
        "submissions are final"
    );

    ci.finish(flash, succeeded()).await;
    ci.finish(soak, succeeded()).await;
    assert_eq!(ci.state(hil).await, JobStateKind::Succeeded);
    ci.finish(release, succeeded()).await;

    // The optional gate is outside the run, which is over.
    let open = ci.job(deploy).await;
    assert_eq!(open.spec.state.kind(), JobStateKind::AwaitingInput);
    assert_eq!((open.spec.parent, open.spec.spec_run), (None, None));
    let specs = client(&ci.server, &ci.user).project("default").job_specs();
    let name = metor_ci_types::api::Ref::<JobSpec>::parse("pipeline");
    let last = specs.get(name).await.unwrap().spec.last_run.unwrap();
    assert_eq!(last.state, JobStateKind::Succeeded);
    let made = ids(&ci.submit(deploy, json!({"env": "prod"})).await);
    assert_eq!(ci.job(made[0]).await.name, "deploy prod");
    ci.finish(made[0], failed()).await;
    assert_eq!(ci.state(deploy).await, JobStateKind::Failed);
    assert_eq!(ci.state(release).await, JobStateKind::Succeeded);
}

#[sqlx::test]
async fn db_a_submission_without_jobs_lets_the_run_go_on(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    assert!(ids(&ci.submit(jobs[1], json!({"plan": {"stages": []}})).await).is_empty());
    assert_eq!(ci.state(jobs[1]).await, JobStateKind::Succeeded);
    assert_eq!(ci.state(jobs[2]).await, JobStateKind::Pending);
}

#[sqlx::test]
async fn db_declining_is_cancelling(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    let api = client(&ci.server, &ci.user);
    api.jobs().cancel(jobs[1]).await.unwrap();
    for (id, want) in [
        (jobs[1], JobStateKind::Cancelled),
        (jobs[2], JobStateKind::Skipped),
        (jobs[3], JobStateKind::Skipped),
    ] {
        assert_eq!(ci.state(id).await, want);
    }
    // Cancelling a whole run reaches its open gates.
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    let r = ci.post("job_specs/pipeline/runs/2/cancel", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(ci.state(jobs[1]).await, JobStateKind::Cancelled);
}

#[sqlx::test]
async fn db_only_one_of_two_submissions_counts(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let gate = ci.gate(ONE, json!({})).await;
    let (a, b) = tokio::join!(
        ci.submit(gate, json!({"n": 1})),
        ci.submit(gate, json!({"n": 2}))
    );
    let mut got = [a.status, b.status];
    got.sort_unstable();
    assert_eq!(got, [201, 409], "{} {}", a.body, b.body);
    let children: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM objects WHERE type = 'job' AND (payload->>'parent')::bigint = $1",
    )
    .bind(gate.0)
    .fetch_one(&ci.db)
    .await
    .unwrap();
    assert_eq!(children, 1);
}

#[sqlx::test]
async fn db_a_gate_whose_jobs_are_all_skipped_settles(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let broken = new_job(&ci.db, &[]).await;
    ci.finish(broken.id, failed()).await;
    let program = format!(
        "def main():\n    return job('after', [task('t', 'true')], depends_on = {})",
        broken.id
    );
    let gate = ci.gate(&program, json!({})).await;
    let made = ids(&ci.submit(gate, json!({})).await);
    assert_eq!(ci.state(made[0]).await, JobStateKind::Skipped);
    assert!(ci.job(gate).await.spec.state.is_terminal());
}

#[sqlx::test]
async fn db_job_tokens_offer_gates_but_never_submit_them(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let job = new_job(&ci.db, &[]).await;
    let token = ci.server.mint(Role::Runner, Some("r"));
    let runner = client(&ci.server, &token);
    http_claim_running(&runner, job.id, ci.runner).await;
    let scoped =
        metor_ci_auth::attenuate_for_job(&token, job.id.0, std::time::SystemTime::now()).unwrap();
    let gate = |optional: bool| json!({"name": "Deploy", "gate": {"program": APPROVE, "optional": optional}});
    let r = ci.post_as(&scoped, "jobs", gate(true)).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let optional = JobId(r.body["id"].as_i64().unwrap());
    let made = ci.job(optional).await.spec;
    assert_eq!((made.parent, made.depends_on), (None, vec![job.id]));
    let r = ci.post_as(&scoped, "jobs", gate(false)).await;
    let required = JobId(r.body["id"].as_i64().unwrap());
    assert_eq!(ci.job(required).await.spec.parent, Some(job.id));
    let path = format!("jobs/{required}/submit");
    assert_eq!(ci.post_as(&scoped, &path, json!({})).await.status, 403);
    assert_eq!(ci.post(&path, json!({})).await.status, 201);

    let after = json!({"tasks": [{"id": "t", "cmds": ["true"]}], "depends_on": [optional]});
    let r = ci.post("jobs", after).await;
    assert_eq!(
        r.status, 422,
        "nothing waits for an optional gate: {}",
        r.body
    );
}

#[sqlx::test]
async fn db_spec_blocks_stay_at_the_revision_people_saw(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    ci.resave("soak", &SOAK.replace("4, min = 1", "9, min = 9"))
        .await;
    // The open gate still runs revision 1, which allows 8 hours.
    let made = ids(&ci.submit(jobs[1], json!({"plan": "preset:Both"})).await);
    assert_eq!(ci.job(made[1]).await.name, "soak 8 r1");

    let missing = "def f(p = stages([block('x', spec = 'gone')])):\n    return p.jobs()\n";
    let body = json!({"gate": {"program": missing, "entry": "f"}});
    let r = ci.post("jobs", body).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body["message"].as_str().unwrap().contains("\"gone\""));
}

#[sqlx::test]
async fn db_asking_again_opens_on_the_old_submission(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let dep = new_job(&ci.db, &[]).await.id;
    ci.finish(dep, succeeded()).await;
    let gate = ci.gate(ONE, json!({"depends_on": [dep]})).await;
    let rerun = format!("jobs/{gate}/rerun");
    assert_eq!(ci.post(&rerun, json!({})).await.status, 422, "still open");
    ids(&ci.submit(gate, json!({"n": 7})).await);
    let r = ci.post(&rerun, json!({})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let again = ci.job(JobId(r.body["id"].as_i64().unwrap())).await;
    assert_eq!(again.spec.state.kind(), JobStateKind::AwaitingInput);
    assert_eq!(again.spec.depends_on, [dep]);
    let asked = again.spec.gate.unwrap();
    assert!(asked.optional && asked.submission.is_none());
    let prefill = asked.prefill.unwrap();
    assert_eq!((prefill.from, &prefill.args["n"]), (gate, &json!(7)));
    assert_eq!(
        ci.post(&format!("jobs/{dep}/rerun"), json!({}))
            .await
            .status,
        422
    );
}

#[sqlx::test]
async fn db_a_replayed_run_prefills_its_gates(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    ids(&ci.submit(jobs[1], plan("b")).await);
    for query in ["", "?latest=true"] {
        let path = format!("job_specs/pipeline/runs/1/rerun{query}");
        let r = ci.post(&path, json!({})).await;
        assert_eq!(r.status, 201, "{}", r.body);
        let again: Vec<JobId> = serde_json::from_value(r.body["run"]["jobs"].clone()).unwrap();
        let gate = ci.job(again[1]).await.spec.gate.unwrap();
        let prefill = gate.prefill.unwrap();
        assert_eq!(prefill.from, jobs[1]);
        assert_eq!(prefill.args["plan"]["stages"][0]["args"]["bench"], "b");
        assert_eq!(ci.job(again[3]).await.spec.gate.unwrap().prefill, None);
    }
}

#[sqlx::test]
async fn db_open_gates_time_out(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let timed = ci
        .gate(APPROVE, json!({"gate": {"timeout_secs": 3600}}))
        .await;
    let patient = ci.gate(APPROVE, json!({})).await;
    let endless = ci
        .gate(APPROVE, json!({"gate": {"timeout_secs": u64::MAX}}))
        .await;
    let after = new_job(&ci.db, &[timed]).await.id;
    let sweep = || async { reap_once(&ci.db, TimeDelta::seconds(60)).await.unwrap() };
    sweep().await;
    assert_eq!(ci.state(timed).await, JobStateKind::AwaitingInput);
    sqlx::query(
        "UPDATE objects SET payload = jsonb_set(payload, '{state,since}', \
         '\"2020-01-01T00:00:00Z\"') WHERE type = 'job' AND payload->'gate' IS NOT NULL",
    )
    .execute(&ci.db)
    .await
    .unwrap();
    sweep().await;
    assert_eq!(ci.state(timed).await, JobStateKind::Cancelled);
    assert_eq!(ci.state(after).await, JobStateKind::Skipped);
    for id in [patient, endless] {
        assert_eq!(ci.state(id).await, JobStateKind::AwaitingInput);
    }
}

#[sqlx::test]
async fn db_an_open_optional_gate_goes_with_its_job(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let dep = new_job(&ci.db, &[]).await.id;
    ci.finish(dep, succeeded()).await;
    let optional = json!({"depends_on": [dep], "gate": {"optional": true}});
    let mut offered = Vec::new();
    // More than one page of dependents.
    for _ in 0..25 {
        offered.push(ci.gate(APPROVE, optional.clone()).await);
    }
    let required = ci.gate(APPROVE, json!({"depends_on": [dep]})).await;
    let admin = client(&ci.server, &ci.server.admin_token);
    let err = admin.jobs().delete(dep).await.unwrap_err();
    assert!(err.is(Code::JobHasDependents), "{err}");
    assert_eq!(ci.state(offered[0]).await, JobStateKind::AwaitingInput);
    ids(&ci.submit(required, json!({})).await);
    admin.jobs().delete(dep).await.unwrap();
    for id in offered {
        assert!(ci.db.find::<Job>(id).await.unwrap().is_none());
    }
}

#[sqlx::test]
async fn db_previews_show_places_and_create_nothing(pool: PgPool) {
    let ci = Ci::with_specs(pool).await;
    for (name, tags) in [("bench-a", json!(["a"])), ("off", json!(["b"]))] {
        let req = serde_json::from_value(json!({"name": name, "metadata": {"tags": tags}}));
        let tx = metor_ci_server::db::Tx::begin(&ci.db).await.unwrap();
        let r = metor_ci_server::model::runner::create(tx, RunnerCreator::Admin, req.unwrap())
            .await
            .unwrap();
        if name == "off" {
            make_stale(&ci.db, r.id).await;
        }
    }
    let jobs = ci.run("pipeline").await;
    ci.finish(jobs[0], succeeded()).await;
    // Two jobs any runner takes, so bench a could take them first.
    for _ in 0..2 {
        new_job(&ci.db, &[]).await;
    }
    let count = "SELECT count(*) FROM objects";
    let before: i64 = sqlx::query_scalar(count).fetch_one(&ci.db).await.unwrap();
    let flash = |id: &str, bench: &str, after: &[&str]| json!({"id": id, "block": "Flash", "args": {"bench": bench}, "after": after});
    let args = json!({"args": {"plan": {"stages": [
        flash("one", "a", &[]), flash("two", "a", &[]), flash("three", "a", &["one"]),
    ]}}});
    let path = format!("jobs/{}/preview", jobs[1]);
    let r = ci.post(&path, args).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let place = |i: usize| r.body["jobs"][i]["place"]["position"].clone();
    assert_eq!([place(0), place(1)], [json!(3), json!(4)], "{}", r.body);
    assert_eq!(
        place(2),
        5,
        "where it would stand now, behind both: {}",
        r.body
    );
    assert_eq!(r.body["jobs"][0]["place"]["runners"], 1);
    assert_eq!(r.body["jobs"][2]["starts_now"], false);
    assert_eq!(r.body["jobs"][2]["stage"], "three");

    let offline = json!({"args": {"plan": {"stages": [flash("x", "b", &[])]}}});
    let r = ci.post(&path, offline).await;
    assert_eq!(r.body["jobs"][0]["place"], json!({"kind": "no_runner"}));
    assert_eq!(ci.post(&path, json!({"args": {}})).await.status, 422);

    // A spec run previews the same way. Its gates have no place.
    let r = ci
        .post("job_specs/pipeline/preview", json!({"args": {}}))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["jobs"][0]["place"]["position"], 3);
    assert_eq!(r.body["jobs"][1].get("place"), None);
    let after: i64 = sqlx::query_scalar(count).fetch_one(&ci.db).await.unwrap();
    assert_eq!(before, after);
}

#[sqlx::test]
async fn db_previews_count_queue_entries(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let admin = ci.server.admin_token.clone();
    let queue = json!({"name": "bench", "concurrency": 1});
    assert_eq!(ci.post_as(&admin, "queues", queue).await.status, 201);
    let program = "def main():\n    \
        return [job('q%d' % i, [task('t', 'true')], queue = 'bench') for i in range(3)]";
    let gate = ci.gate(program, json!({})).await;
    let r = ci.post(&format!("jobs/{gate}/preview"), json!({})).await;
    let kinds: Vec<(&str, i64)> = r.body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| {
            let p = &j["place"];
            (p["kind"].as_str().unwrap(), p["position"].as_i64().unwrap())
        })
        .collect();
    assert_eq!(
        kinds,
        [("runner", 1), ("queue", 1), ("queue", 2)],
        "{}",
        r.body
    );
    // Submitting does what the preview said: one job, two entries, and the gate waits for all.
    let made = ids(&ci.submit(gate, json!({})).await);
    assert_eq!(made.len(), 1);
    ci.finish(made[0], succeeded()).await;
    assert_eq!(ci.state(gate).await, JobStateKind::Waiting);
}

/// A spec whose other inputs depend on `bench`, and which offers a gate whose stages do too.
const FORMS: &str = r#"
def flash_form(v):
    fields = {"bench": choice(["a", "b"], default = "a")}
    if v.bench == "b":
        fields["slot"] = choice(["left", "right"])
    return fields

def flash(v = form(flash_form)):
    return job("flash " + v.bench + (v.slot if v.bench == "b" else ""), [task("t", "true")])

def hil(plan = stages([block("Flash", flash), block("Saved", spec = "flash")])):
    return plan.jobs()

def main(v = form(flash_form)):
    return [flash(v), gate("HIL", hil), gate("One", flash)]
"#;

fn input_names(inputs: &Value) -> Vec<&str> {
    let inputs = inputs.as_array().unwrap().iter();
    inputs.map(|i| i["name"].as_str().unwrap()).collect()
}

/// Which inputs a spec, a gate and a stage have follows from the arguments so far (D300).
#[sqlx::test]
async fn db_forms_follow_from_their_arguments(pool: PgPool) {
    let ci = Ci::new(pool).await;
    let saved = FORMS.split("def hil").next().unwrap();
    ci.save(
        "flash",
        &format!("{saved}def main(v = form(flash_form)):\n    return flash(v)"),
    )
    .await;
    ci.save("forms", FORMS).await;

    let form = async |path: &str, args: Value| {
        let r = ci
            .post(&format!("{path}/form"), json!({"args": args}))
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    };
    let b = form("job_specs/forms", json!({"bench": "b", "slot": "up"})).await;
    assert_eq!(input_names(&b["inputs"]), ["bench", "slot"]);
    let r = ci
        .post("job_specs/forms/runs", json!({"args": {"bench": "b"}}))
        .await;
    assert_eq!(r.code(), "MCI-1032");

    let jobs = ci.run("forms").await;
    let [_, hil, one] = jobs[..] else { panic!() };
    let gate = ci.job(one).await.spec.gate.unwrap();
    assert!(gate.dynamic, "only the first inputs are stored");
    assert_eq!(gate.inputs.len(), 1);
    let b = form(&format!("jobs/{one}"), json!({"bench": "b"})).await;
    assert_eq!(input_names(&b["inputs"]), ["bench", "slot"]);
    let made = ids(&ci.submit(one, json!({"bench": "b", "slot": "left"})).await);
    assert_eq!(ci.job(made[0]).await.name, "flash bleft");

    // Each stage has its own, whether its block is a function or a saved spec.
    let stages = |slot: Value| {
        json!({"plan": {"stages": [
            {"id": "x", "block": "Flash"},
            {"id": "y", "block": "Saved", "args": {"bench": "b", "slot": slot}},
        ]}})
    };
    let f = form(&format!("jobs/{hil}"), stages(Value::Null)).await;
    assert_eq!(input_names(&f["stages"]["plan"]["x"]), ["bench"]);
    assert_eq!(input_names(&f["stages"]["plan"]["y"]), ["bench", "slot"]);
    let r = ci.submit(hil, stages(Value::Null)).await;
    assert_eq!(r.code(), "MCI-1032", "{}", r.body);
    assert_eq!(ids(&ci.submit(hil, stages(json!("left"))).await).len(), 2);
    let r = ci
        .post(&format!("jobs/{hil}/form"), json!({"args": {}}))
        .await;
    assert_eq!(r.code(), "MCI-3037");
}
