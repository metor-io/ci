//! Plan 03 §9.3–§9.4 over real HTTP: a table crossing tokens with operations.

mod common;

use std::time::{Duration, SystemTime};

use common::*;
use metor_ci_auth::{MintSpec, Role, attenuate_for_job};
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::api::headers::{WS_PROTOCOL, bearer_protocol};
use metor_ci_types::*;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
    Admin,
    User,
    RunnerA,
    RunnerB,
    /// A runner token whose runner hasn't registered yet.
    RunnerNew,
    /// Runner A attenuated for a job A owns.
    Job,
    /// Runner A attenuated for a job A ran that is now terminal.
    JobTerminal,
    /// Runner A attenuated for a job B owns.
    JobLying,
    Expired,
    Garbage,
    OtherRoot,
    Missing,
}

const TOKENS: [Tok; 12] = [
    Tok::Admin,
    Tok::User,
    Tok::RunnerA,
    Tok::RunnerB,
    Tok::RunnerNew,
    Tok::Job,
    Tok::JobTerminal,
    Tok::JobLying,
    Tok::Expired,
    Tok::Garbage,
    Tok::OtherRoot,
    Tok::Missing,
];

#[derive(Clone, Copy, Debug)]
enum Op {
    ListJobs,
    GetJob,
    CreateJob,
    CreateJobOtherParent,
    Claim,
    TaskUpdate,
    CancelSelf,
    CancelChild,
    CancelGrandchild,
    RunnerCreateOwn,
    RunnerCreateOther,
    RunnerTouchOwn,
    RunnerTouchOther,
    RunnerDelete,
    ListRunners,
    Info,
    /// `GET /jobs/watch` with the token as a `Sec-WebSocket-Protocol` entry (D67).
    WatchSubprotocol,
}

const OPS: [Op; 17] = [
    Op::ListJobs,
    Op::GetJob,
    Op::CreateJob,
    Op::CreateJobOtherParent,
    Op::Claim,
    Op::TaskUpdate,
    Op::CancelSelf,
    Op::CancelChild,
    Op::CancelGrandchild,
    Op::RunnerCreateOwn,
    Op::RunnerCreateOther,
    Op::RunnerTouchOwn,
    Op::RunnerTouchOther,
    Op::RunnerDelete,
    Op::ListRunners,
    Op::Info,
    Op::WatchSubprotocol,
];

/// Expected outcome: HTTP status and, for errors, the registry id.
type Want = (u16, &'static str);
const OK: Want = (200, "");
const SWITCHED: Want = (101, "");
const CREATED: Want = (201, "");
const NO_CONTENT: Want = (204, "");
const UNAUTH: Want = (401, "MCI-2001");
const EXPIRED: Want = (401, "MCI-2002");
const SCOPE: Want = (401, "MCI-2003");
const FORBIDDEN: Want = (403, "MCI-2004");
const NOT_OWNER: Want = (403, "MCI-1106");
const ROLE: Want = (403, "MCI-1107");
const EXISTS: Want = (409, "MCI-3006");
const NOT_FOUND: Want = (404, "MCI-3004");

fn expected(t: Tok, op: Op) -> Want {
    use Op::*;
    use Tok::*;
    match t {
        Expired => return EXPIRED,
        Garbage | OtherRoot | Missing => return UNAUTH,
        JobTerminal | JobLying => return SCOPE,
        _ => {}
    }
    match (op, t) {
        (ListJobs | GetJob | ListRunners | Info, _) => OK,
        (WatchSubprotocol, _) => SWITCHED,

        (CreateJob, Admin | User | Job) => CREATED,
        (CreateJob, _) => FORBIDDEN,
        (CreateJobOtherParent, Admin | User) => CREATED,
        (CreateJobOtherParent, _) => FORBIDDEN,

        // Only runners claim; a job token may not (D31).
        (Claim, RunnerA | RunnerB) => OK,
        (Claim, Admin | User) => ROLE,
        (Claim, RunnerNew | Job) => FORBIDDEN,

        (TaskUpdate, RunnerA) => OK,
        (TaskUpdate, RunnerB) => NOT_OWNER,
        (TaskUpdate, Admin | User | Job) => ROLE,
        (TaskUpdate, RunnerNew) => FORBIDDEN,

        (CancelSelf, Admin | User | Job) => OK,
        (CancelSelf, RunnerA) => ROLE,
        (CancelSelf, RunnerB) => NOT_OWNER,
        (CancelSelf, RunnerNew) => FORBIDDEN,

        (CancelChild, Admin | User | Job) => OK,
        (CancelChild, RunnerA | RunnerB) => ROLE,
        (CancelChild, RunnerNew) => FORBIDDEN,

        (CancelGrandchild, Admin | User) => OK,
        (CancelGrandchild, RunnerA | RunnerB) => ROLE,
        (CancelGrandchild, RunnerNew | Job) => FORBIDDEN,

        (RunnerCreateOwn, Admin | RunnerNew) => CREATED,
        (RunnerCreateOwn, RunnerA | RunnerB) => EXISTS,
        (RunnerCreateOwn, User | Job) => FORBIDDEN,
        (RunnerCreateOther, Admin) => CREATED,
        (RunnerCreateOther, _) => FORBIDDEN,

        (RunnerTouchOwn, RunnerA | RunnerB) => OK,
        // Admin passes the policy; plan 01's validator lets only the runner itself PUT.
        (RunnerTouchOwn | RunnerTouchOther, Admin) => ROLE,
        (RunnerTouchOwn, RunnerNew) => NOT_FOUND,
        (RunnerTouchOwn, User | Job) => FORBIDDEN,
        (RunnerTouchOther, _) => FORBIDDEN,

        // D57: admin-only.
        (RunnerDelete, Admin) => NO_CONTENT,
        (RunnerDelete, _) => FORBIDDEN,

        (_, Expired | Garbage | OtherRoot | Missing | JobTerminal | JobLying) => unreachable!(),
    }
}

/// Objects one matrix cell runs against. Runners `ra`/`rb` are shared; jobs are fresh per cell.
struct World {
    ra: Object<Runner>,
    rb: Object<Runner>,
    /// Running on A, with `child` (parent = job_a) and `grandchild` (parent = child).
    job_a: JobId,
    child: JobId,
    grandchild: JobId,
    /// Running on B.
    job_b: JobId,
    /// Ran on A, now failed.
    job_terminal: JobId,
    /// Unclaimed.
    pending: JobId,
    /// A runner name nobody has registered yet.
    fresh: String,
}

struct Fixture {
    server: TestServer,
    admin: metor_ci_client::Client,
    a: metor_ci_client::Client,
    b: metor_ci_client::Client,
    a_token: String,
    ra: Object<Runner>,
    rb: Object<Runner>,
    other_root: metor_ci_auth::KeyPair,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let server = spawn_test_server(pool).await;
        let a_token = server.mint(Role::Runner, Some("ra"));
        let a = client(&server, &a_token);
        let b = client(&server, &server.mint(Role::Runner, Some("rb")));
        let ra = a
            .runners()
            .register("ra", Default::default())
            .await
            .unwrap();
        let rb = b
            .runners()
            .register("rb", Default::default())
            .await
            .unwrap();
        Self {
            admin: client(&server, &server.admin_token),
            server,
            a,
            b,
            a_token,
            ra,
            rb,
            other_root: metor_ci_auth::KeyPair::new(),
        }
    }

    async fn job(&self, parent: Option<JobId>) -> JobId {
        let mut req = create_job(&[("a", &[]), ("b", &["a"])], &[]);
        req.parent = parent;
        self.admin
            .project("default")
            .jobs()
            .create(&req)
            .await
            .unwrap()
            .id
    }

    async fn world(&self) -> World {
        let job_a = self.job(None).await;
        http_claim_running(&self.a, job_a, self.ra.id).await;
        let child = self.job(Some(job_a)).await;
        let grandchild = self.job(Some(child)).await;
        let job_b = self.job(None).await;
        http_claim_running(&self.b, job_b, self.rb.id).await;
        let job_terminal = self.job(None).await;
        let mut t = http_claim_running(&self.a, job_terminal, self.ra.id).await;
        t.spec.state = JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::RunnerLost,
            finished_at: Default::default(),
        };
        self.a.project("default").jobs().update(&t).await.unwrap();
        World {
            ra: self.a.runners().get(self.ra.id).await.unwrap(),
            rb: self.b.runners().get(self.rb.id).await.unwrap(),
            job_a,
            child,
            grandchild,
            job_b,
            job_terminal,
            pending: self.job(None).await,
            fresh: format!("rn-{job_a}"),
        }
    }

    fn token(&self, t: Tok, w: &World) -> Option<String> {
        let now = SystemTime::now();
        let s = &self.server;
        Some(match t {
            Tok::Admin => s.admin_token.clone(),
            Tok::User => s.mint(Role::User, None),
            Tok::RunnerA => self.a_token.clone(),
            Tok::RunnerB => s.mint(Role::Runner, Some("rb")),
            Tok::RunnerNew => s.mint(Role::Runner, Some(&w.fresh)),
            Tok::Job => attenuate_for_job(&self.a_token, w.job_a.0, now).unwrap(),
            Tok::JobTerminal => attenuate_for_job(&self.a_token, w.job_terminal.0, now).unwrap(),
            Tok::JobLying => attenuate_for_job(&self.a_token, w.job_b.0, now).unwrap(),
            Tok::Expired => MintSpec {
                role: Role::Admin,
                runner_name: None,
                ttl: Some(Duration::from_secs(60)),
            }
            .mint(&s.root, now - Duration::from_secs(3600))
            .unwrap(),
            Tok::Garbage => "not-a-biscuit".into(),
            Tok::OtherRoot => MintSpec {
                role: Role::Admin,
                runner_name: None,
                ttl: None,
            }
            .mint(&self.other_root, now)
            .unwrap(),
            Tok::Missing => return None,
        })
    }
}

fn runner_name(t: Tok, w: &World) -> &str {
    match t {
        Tok::RunnerA | Tok::Job | Tok::JobTerminal | Tok::JobLying => "ra",
        Tok::RunnerB => "rb",
        Tok::RunnerNew => &w.fresh,
        _ => "",
    }
}

fn job_body(parent: Option<JobId>) -> Value {
    let mut v = json!({"name": "m", "tasks": [{"id": "a", "cmds": ["true"]}]});
    if let Some(p) = parent {
        v["parent"] = json!(p);
    }
    v
}

async fn get_json(f: &Fixture, path: &str) -> Value {
    let r = call(
        &f.server.url,
        Method::GET,
        path,
        Some(&f.server.admin_token),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{path}: {:?}", r.body);
    r.body
}

/// Runs `op` as `token` against `w`; `cell` makes names unique.
async fn run(f: &Fixture, w: &World, t: Tok, op: Op, token: Option<&str>, cell: usize) -> Resp {
    let base = &f.server.url;
    let job_path = |id: JobId| format!("/api/v1/projects/default/jobs/{id}");
    let put = |path: String, body: Value| async move {
        call(base, Method::PUT, &path, token, Some(body)).await
    };
    match op {
        Op::ListJobs => {
            call(
                base,
                Method::GET,
                "/api/v1/projects/default/jobs",
                token,
                None,
            )
            .await
        }
        Op::GetJob => call(base, Method::GET, &job_path(w.job_a), token, None).await,
        Op::ListRunners => call(base, Method::GET, "/api/v1/runners", token, None).await,
        Op::Info => call(base, Method::GET, "/api/v1/info", token, None).await,
        Op::WatchSubprotocol => {
            let bearer = token.map(bearer_protocol);
            let protocols: Vec<&str> = [Some(WS_PROTOCOL), bearer.as_deref()]
                .into_iter()
                .flatten()
                .collect();
            let r = ws_upgrade(
                base,
                "/api/v1/projects/default/jobs/watch",
                None,
                &protocols,
            )
            .await;
            if r.status == 101 {
                assert_eq!(r.headers["sec-websocket-protocol"], WS_PROTOCOL);
            }
            r
        }
        Op::CreateJob => {
            call(
                base,
                Method::POST,
                "/api/v1/projects/default/jobs",
                token,
                Some(job_body(None)),
            )
            .await
        }
        Op::CreateJobOtherParent => {
            let body = job_body(Some(w.job_b));
            call(
                base,
                Method::POST,
                "/api/v1/projects/default/jobs",
                token,
                Some(body),
            )
            .await
        }
        Op::Claim => {
            let rid = if t == Tok::RunnerB { w.rb.id } else { w.ra.id };
            let mut j = get_json(f, &job_path(w.pending)).await;
            j["state"] = json!({"state": "claimed", "runner_id": rid});
            put(job_path(w.pending), j).await
        }
        Op::TaskUpdate => {
            let mut j = get_json(f, &job_path(w.job_a)).await;
            j["tasks"][0]["state"] = json!({"state": "running"});
            put(job_path(w.job_a), j).await
        }
        Op::CancelSelf => {
            let mut j = get_json(f, &job_path(w.job_a)).await;
            j["state"] = json!({"state": "cancelling", "runner_id": w.ra.id});
            put(job_path(w.job_a), j).await
        }
        Op::CancelChild | Op::CancelGrandchild => {
            let id = if matches!(op, Op::CancelChild) {
                w.child
            } else {
                w.grandchild
            };
            let mut j = get_json(f, &job_path(id)).await;
            j["state"] = json!({"state": "cancelled"});
            put(job_path(id), j).await
        }
        Op::RunnerCreateOwn | Op::RunnerCreateOther => {
            let name = match (op, runner_name(t, w)) {
                (Op::RunnerCreateOwn, n) if !n.is_empty() => n.to_string(),
                _ => format!("other-{cell}"),
            };
            let body = json!({"name": name});
            call(base, Method::POST, "/api/v1/runners", token, Some(body)).await
        }
        Op::RunnerTouchOwn | Op::RunnerTouchOther => {
            let own = match runner_name(t, w) {
                "" => "ra",
                n => n,
            };
            let name = match (op, own) {
                (Op::RunnerTouchOwn, n) => n,
                (_, "ra") => "rb",
                _ => "ra",
            };
            let path = format!("/api/v1/runners/{name}");
            let r = call(base, Method::GET, &path, Some(&f.server.admin_token), None).await;
            let body = if r.status == 200 {
                r.body
            } else {
                json!({"version": 1})
            };
            put(path, body).await
        }
        Op::RunnerDelete => {
            let name = format!("tmp-{cell}");
            f.admin
                .runners()
                .create(&api::CreateRunner {
                    name: name.clone(),
                    metadata: Default::default(),
                })
                .await
                .unwrap();
            let path = format!("/api/v1/runners/{name}");
            call(base, Method::DELETE, &path, token, None).await
        }
    }
}

#[sqlx::test(migrations = false)]
async fn db_auth_matrix(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let mut failures = Vec::new();
    let mut cell = 0;
    for op in OPS {
        // One world per operation; mutating cells get a fresh world each.
        let mut world = f.world().await;
        for t in TOKENS {
            cell += 1;
            let mutating = !matches!(
                op,
                Op::ListJobs | Op::GetJob | Op::ListRunners | Op::Info | Op::WatchSubprotocol
            );
            if mutating {
                world = f.world().await;
            }
            let token = f.token(t, &world);
            let want = expected(t, op);
            let got = run(&f, &world, t, op, token.as_deref(), cell).await;
            if (got.status, got.code()) != want {
                failures.push(format!(
                    "{t:?} x {op:?}: want {want:?}, got ({}, {:?}) {}",
                    got.status,
                    got.code(),
                    got.body
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[sqlx::test(migrations = false)]
async fn db_job_token_create_fills_parent(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let w = f.world().await;
    let job = client(&f.server, &f.token(Tok::Job, &w).unwrap());
    let child = job
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    assert_eq!(child.spec.parent, Some(w.job_a));
    // An explicit parent other than the scope is denied by the policy.
    let mut req = create_job(&[("a", &[])], &[]);
    req.parent = Some(w.child);
    let err = job
        .project("default")
        .jobs()
        .create(&req)
        .await
        .unwrap_err();
    assert!(err.is(codes::Code::Forbidden), "{err}");
}

#[sqlx::test(migrations = false)]
async fn db_job_token_cannot_claim_or_touch(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let w = f.world().await;
    let job = client(&f.server, &f.token(Tok::Job, &w).unwrap());
    let mut p = job.project("default").jobs().get(w.pending).await.unwrap();
    p.spec.state = JobState::Claimed {
        runner_id: w.ra.id,
        claimed_at: Default::default(),
    };
    let err = job.project("default").jobs().update(&p).await.unwrap_err();
    assert!(err.is(codes::Code::Forbidden), "{err}");
    let err = job.runners().touch(&w.ra).await.unwrap_err();
    assert!(err.is(codes::Code::Forbidden), "{err}");
    // Once the job is terminal the token is dead (D31), even for reads.
    let mut j = f.a.project("default").jobs().get(w.job_a).await.unwrap();
    j.spec.state = JobState::Failed {
        runner_id: None,
        started_at: None,
        reason: JobFailure::RunnerLost,
        finished_at: Default::default(),
    };
    f.a.project("default").jobs().update(&j).await.unwrap();
    let err = job
        .project("default")
        .jobs()
        .get(w.job_a)
        .await
        .unwrap_err();
    assert!(err.is(codes::Code::TokenScopeInvalid), "{err}");
}

#[sqlx::test(migrations = false)]
async fn db_forbidden_hides_details_from_non_admins(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let user = f.server.mint(Role::User, None);
    let path = format!("/api/v1/runners/{}", f.rb.name);
    let r = call(&f.server.url, Method::DELETE, &path, Some(&user), None).await;
    assert_eq!((r.status, r.code()), FORBIDDEN);
    assert!(
        r.body.get("details").is_none(),
        "non-admins get no details: {:?}",
        r.body
    );
    assert!(!r.body["message"].as_str().unwrap().is_empty());
}
