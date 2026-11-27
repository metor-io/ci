//! App tests against an in-process server (D81).
//!
//! The server runs on the test's tokio runtime. The gpui app runs on a blocking thread with that
//! runtime entered, so the client's sockets work while gpui's test scheduler polls the app's
//! tasks. Tests wait for the app to catch up with [`Harness::wait`].

use std::time::{Duration, Instant};

use gpui::{TestAppContext, WindowHandle};
use metor_ci_client::Client;
use metor_ci_server::testing::{TestServer, spawn_test_server};
use metor_ci_types::api::{CreateJob, CreateTask};
use metor_ci_types::{JobId, TaskKey};
use sqlx::PgPool;
use tokio::runtime::Handle;

use crate::app::Root;
use crate::session::Session;
use crate::settings::Settings;
use crate::store::Stores;

/// A signed-in app and a client for driving the server.
pub struct Harness {
    pub cx: TestAppContext,
    pub client: Client,
    runtime: Handle,
}

impl Harness {
    /// Runs `body` with an app whose session holds `token` (the admin token when `None`).
    pub async fn run(
        pool: PgPool,
        token: Option<&str>,
        body: impl FnOnce(&mut Harness) + Send + 'static,
    ) {
        let server: TestServer = spawn_test_server(pool).await;
        let url = server.url.clone();
        let admin = server.admin_token.clone();
        let token = token.map_or_else(|| admin.clone(), str::to_string);
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || {
            let _entered = runtime.enter();
            let cx = TestAppContext::single();
            cx.executor().allow_parking();
            cx.update(|cx| {
                metor_gpui::init(cx);
                Settings::default().install(cx);
                cx.set_global(Session::with_token(url.clone(), token));
                cx.set_global(Stores::default());
            });
            let mut harness = Harness {
                cx,
                client: Client::new(&url, admin).expect("client"),
                runtime,
            };
            body(&mut harness);
        })
        .await
        .expect("test body");
        drop(server);
    }

    /// Opens the app window.
    pub fn open(&mut self) -> WindowHandle<Root> {
        self.cx.add_window(Root::new)
    }

    /// Runs `future` on the server's runtime.
    pub fn block<T>(&self, future: impl Future<Output = T>) -> T {
        self.runtime.block_on(future)
    }

    /// Lets the app run until `done` holds, failing after 10 seconds.
    pub fn wait(&mut self, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.cx.run_until_parked();
            if done(&mut self.cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Creates a one-task job named `name`.
    pub fn create_job(&self, name: &str) -> JobId {
        let body = CreateJob {
            name: Some(name.to_string()),
            tasks: vec![CreateTask {
                id: TaskKey::new("main").unwrap(),
                name: None,
                env_vars: Default::default(),
                cmds: vec!["echo hi".into()],
                depends_on: vec![],
                timeout_secs: None,
                allow_failure: false,
                state: None,
            }],
            depends_on: vec![],
            parent: None,
            runner_selector: Default::default(),
            allow_failure: false,
            queue: None,
            state: None,
        };
        self.block(self.client.jobs().create(&body))
            .expect("create job")
            .id
    }
}

/// The job ids of each section of the jobs table.
fn sections(root: &WindowHandle<Root>, cx: &mut TestAppContext) -> Vec<(&'static str, Vec<JobId>)> {
    root.update(cx, |root, _, cx| {
        let Some(page) = root.jobs_page() else {
            return Vec::new();
        };
        let table = page.read(cx).table().clone();
        table.read(cx).delegate().section_ids()
    })
    .unwrap_or_default()
}

#[sqlx::test]
async fn the_jobs_table_moves_a_cancelled_job_to_finished(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let id = h.create_job("first");
        let root = h.open();
        h.wait("the job in the active section", |cx| {
            sections(&root, cx) == [("Active", vec![id]), ("Recently finished", vec![])]
        });

        // The watch delivers the cancel, and the job changes section.
        h.block(h.client.jobs().cancel(id)).expect("cancel");
        h.wait("the job in the finished section", |cx| {
            sections(&root, cx) == [("Active", vec![]), ("Recently finished", vec![id])]
        });

        // A new job appears live.
        let second = h.create_job("second");
        h.wait("the new job", |cx| sections(&root, cx)[0].1 == [second]);
    })
    .await;
}

#[sqlx::test]
async fn a_rejected_token_returns_to_login(pool: PgPool) {
    Harness::run(pool, Some("bm90LWEtdG9rZW4"), |h| {
        let root = h.open();
        h.wait("the login page", |cx| {
            let signed_in = cx.read(|cx| cx.global::<Session>().is_signed_in());
            let on_login = root
                .read_with(&*cx, |root, _| root.on_login())
                .unwrap_or(false);
            !signed_in && on_login
        });
        // The route asked for survives the detour through login.
        let route = root.read_with(&h.cx, |root, _| root.route().clone());
        assert_eq!(route.ok(), Some(crate::route::Route::jobs()));
    })
    .await;
}
