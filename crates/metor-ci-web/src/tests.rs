//! App tests against an in-process server.
//!
//! The server runs on the test's tokio runtime. The gpui app runs on a blocking thread with that
//! runtime entered, so the client's sockets work while gpui's test scheduler polls the app's
//! tasks. Tests wait for the app to catch up with [`Harness::wait`].

use std::time::{Duration, Instant};

use chrono::DateTime;
use gpui::{TestAppContext, WindowHandle};
use metor_ci_auth::Role;
use metor_ci_client::Client;
use metor_ci_client::Mutate;
use metor_ci_server::testing::{TestServer, spawn_test_server_with, test_store};
use metor_ci_types::api::{CreateJob, CreateTask, LogChunkIn};
use metor_ci_types::{
    Job, JobId, JobState, JobStateKind, LogStream, Object, RunnerId, TaskFailure, TaskKey,
    TaskState,
};
use sqlx::PgPool;
use tokio::runtime::Handle;

use crate::app::Root;
use crate::session::Session;
use crate::settings::Settings;
use crate::store::Stores;

/// A signed-in app and a client for driving the server.
pub struct Harness {
    pub cx: TestAppContext,
    /// The server, for minting tokens and starting sessions.
    pub server: std::sync::Arc<TestServer>,
    pub client: Client,
    /// A registered runner, `fake-1`, for running jobs by hand.
    runner: Client,
    runner_id: RunnerId,
    runtime: Handle,
}

impl Harness {
    /// Runs `body` with an app whose session holds `token` (the admin token when `None`).
    pub async fn run(
        pool: PgPool,
        token: Option<&str>,
        body: impl FnOnce(&mut Harness) + Send + 'static,
    ) {
        Self::run_with(pool, token, |_| {}, body).await;
    }

    /// Like [`Harness::run`], adjusting the server's config first.
    pub async fn run_with(
        pool: PgPool,
        token: Option<&str>,
        adjust: impl FnOnce(&mut metor_ci_server::ServerConfig),
        body: impl FnOnce(&mut Harness) + Send + 'static,
    ) {
        let server = std::sync::Arc::new(spawn_test_server_with(pool, adjust).await);
        let shared = server.clone();
        let url = server.url.clone();
        let admin = server.admin_token.clone();
        let token = token.map_or_else(|| admin.clone(), str::to_string);
        let runner_token = server.mint(Role::Runner, Some("fake-1"));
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
            let runner = Client::new(&url, runner_token).expect("runner client");
            let me = runtime
                .block_on(runner.runners().register("fake-1", Default::default()))
                .expect("register runner");
            let mut harness = Harness {
                cx,
                server: shared,
                client: Client::new(&url, admin).expect("client"),
                runner,
                runner_id: me.id,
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
        self.create(spec(name, &[], None))
    }

    pub fn create(&self, body: CreateJob) -> JobId {
        self.block(self.client.project("default").jobs().create(&body))
            .expect("create job")
            .id
    }
}

/// A one-task job named `name`.
fn spec(name: &str, depends_on: &[JobId], parent: Option<JobId>) -> CreateJob {
    CreateJob {
        gate: None,
        metadata: Default::default(),
        name: Some(name.to_string()),
        tasks: vec![CreateTask {
            metadata: Default::default(),
            id: TaskKey::new("main").unwrap(),
            name: None,
            env_vars: Default::default(),
            cmds: vec!["echo hi".into()],
            depends_on: vec![],
            timeout_secs: None,
            allow_failure: false,
            artifacts: Vec::new(),
            junit: Vec::new(),
            state: None,
        }],
        depends_on: depends_on.to_vec(),
        parent,
        runner_selector: Default::default(),
        allow_failure: false,
        queue: None,
        state: None,
    }
}

impl Harness {
    // `retry_on_conflict` closures return the client's large `Error`.
    #[allow(clippy::result_large_err)]
    fn put(&self, id: JobId, f: impl Fn(&mut Object<Job>)) {
        self.block(
            self.runner
                .project("default")
                .jobs()
                .retry_on_conflict(id, |job| {
                    f(job);
                    Ok(Mutate::Write)
                }),
        )
        .expect("update job");
    }

    /// Starts job `id` and all its tasks as the fake runner.
    pub fn start(&self, id: JobId) {
        let runner_id = self.runner_id;
        self.put(id, |job| {
            job.spec.state = JobState::Running {
                runner_id,
                started_at: DateTime::default(),
            };
        });
        self.put(id, |job| {
            for task in &mut job.spec.tasks {
                task.state = TaskState::Running {
                    started_at: DateTime::default(),
                };
            }
        });
    }

    /// Appends one stdout chunk to task `key` of job `id`.
    pub fn append(&self, id: JobId, key: &str, seq: i32, data: &str) {
        let chunk = LogChunkIn {
            seq,
            stream: LogStream::Stdout,
            data: data.to_string(),
        };
        self.block(
            self.runner
                .logs(id, TaskKey::new(key).unwrap())
                .append(&[chunk]),
        )
        .expect("append logs");
    }

    /// Succeeds every task of job `id`.
    pub fn succeed(&self, id: JobId) {
        self.put(id, |job| {
            for task in &mut job.spec.tasks {
                task.state = TaskState::Succeeded {
                    started_at: None,
                    finished_at: DateTime::default(),
                };
            }
        });
    }

    /// Fails every task of job `id` with `exit`.
    pub fn fail(&self, id: JobId, exit: i32) {
        self.put(id, |job| {
            for task in &mut job.spec.tasks {
                task.state = TaskState::Failed {
                    reason: TaskFailure::ExitCode { code: exit },
                    started_at: None,
                    finished_at: DateTime::default(),
                };
            }
        });
    }
}

/// Navigates the app to `location`.
fn go(cx: &mut TestAppContext, location: &str) {
    let location = location.to_owned();
    cx.update(|cx| crate::app::visit(location, cx));
}

/// The job page's route and the line count of its open log.
fn job_page(root: &WindowHandle<Root>, cx: &mut TestAppContext) -> Option<(String, Option<usize>)> {
    root.update(cx, |root, _, cx| {
        let page = root.job_page()?.read(cx);
        let lines = page.log().map(|log| log.read(cx).line_count(cx));
        Some((root.location(), lines))
    })
    .ok()
    .flatten()
}

#[sqlx::test]
async fn the_job_page_tails_a_log_and_opens_the_failed_task(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let id = h.create_job("logs");
        h.start(id);
        h.append(id, "main", 1, "hello\nwor");
        let root = h.open();
        // Arriving on Tasks opens the running task. The partial second line waits for its
        // newline.
        go(&mut h.cx, &format!("/projects/default/jobs/{id}/tasks"));
        h.wait("the running task's first log line", |cx| {
            job_page(&root, cx)
                == Some((format!("/projects/default/jobs/{id}/tasks/main"), Some(1)))
        });
        h.append(id, "main", 2, "ld\n");
        h.wait("the live line", |cx| {
            job_page(&root, cx).and_then(|(_, lines)| lines) == Some(2)
        });

        // Closing the task, then failing the job, opens the failed task by itself.
        go(&mut h.cx, &format!("/projects/default/jobs/{id}/tasks"));
        h.wait("the closed task", |cx| {
            job_page(&root, cx) == Some((format!("/projects/default/jobs/{id}/tasks"), None))
        });
        h.fail(id, 3);
        h.wait("the failed task's log", |cx| {
            job_page(&root, cx)
                == Some((format!("/projects/default/jobs/{id}/tasks/main"), Some(2)))
        });
    })
    .await;
}

#[sqlx::test]
async fn a_job_whose_events_were_pruned_stays_live(pool: PgPool) {
    let db = pool.clone();
    Harness::run(pool, None, move |h| {
        let id = h.create_job("old");
        let newer = h.create_job("newer");
        // Lists report the hub's head as `as_of`; wait until it has the newer job's event, so
        // only the old job falls below the watermark, as after a real prune.
        let caught_up = Instant::now() + Duration::from_secs(10);
        loop {
            let (_, as_of) = h
                .block(
                    h.client
                        .project("default")
                        .jobs()
                        .snapshot(Default::default()),
                )
                .expect("list jobs");
            let version = h
                .block(h.client.project("default").jobs().get(newer))
                .expect("get job")
                .version;
            if as_of >= version {
                break;
            }
            assert!(Instant::now() < caught_up, "the hub never caught up");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Prune past the old job's last event, as the hourly prune does, so its version is
        // below the watermark.
        h.block(
            sqlx::query(
                "UPDATE event_watermark SET pruned_through = (SELECT max(seq) FROM events)",
            )
            .execute(&db),
        )
        .expect("prune");
        let root = h.open();
        go(&mut h.cx, &format!("/projects/default/jobs/{id}"));
        let state = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                Some(root.job_page()?.read(cx).job(cx)?.spec.state.kind())
            })
            .ok()
            .flatten()
        };
        h.wait("the job", |cx| state(&root, cx).is_some());
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            h.cx.run_until_parked();
            let reconnecting = h.cx.read(crate::store::Links::any_reconnecting);
            assert!(
                !reconnecting,
                "the job's watch should resume, not reconnect"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        h.start(id);
        h.wait("the job's next change", |cx| {
            state(&root, cx) == Some(metor_ci_types::JobStateKind::Running)
        });
    })
    .await;
}

/// The top-level job ids of the jobs table, in order.
fn job_ids(root: &WindowHandle<Root>, cx: &mut TestAppContext) -> Vec<JobId> {
    root.update(cx, |root, _, cx| {
        let Some(page) = root.jobs_page() else {
            return Vec::new();
        };
        let table = page.read(cx).table().clone();
        table.read(cx).delegate().job_ids()
    })
    .unwrap_or_default()
}

#[sqlx::test]
async fn the_jobs_table_updates_a_cancelled_job_in_place(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let id = h.create_job("first");
        crate::platform::replace("/projects/default/jobs");
        let root = h.open();
        let state = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let table = root.jobs_page()?.read(cx).table().clone();
                let job = table.read(cx).delegate().job(id)?;
                Some(job.spec.state.kind())
            })
            .ok()
            .flatten()
        };
        h.wait("the job listed", |cx| job_ids(&root, cx) == [id]);

        // The watch delivers the cancel, and the job stays where it is, finished.
        h.block(h.client.project("default").jobs().cancel(id))
            .expect("cancel");
        h.wait("the job cancelled in place", |cx| {
            job_ids(&root, cx) == [id] && state(&root, cx).is_some_and(|s| s.is_terminal())
        });

        // A new job appears live, above the older one.
        let second = h.create_job("second");
        h.wait("the new job", |cx| job_ids(&root, cx) == [second, id]);
    })
    .await;
}

#[sqlx::test]
async fn a_rerun_from_the_jobs_list_lands_in_the_jobs_project(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let id = h.create_job("first");
        h.block(h.client.project("default").jobs().cancel(id))
            .expect("cancel");
        crate::platform::replace("/projects/default/jobs");
        let root = h.open();
        h.wait("the job listed", |cx| job_ids(&root, cx) == [id]);

        // Creating a job needs its project's route, so the copy must name the project. The
        // action runs on the app's executor, so the test waits through the app, not the runtime.
        let outcome = std::rc::Rc::new(std::cell::RefCell::new(None));
        let sink = outcome.clone();
        h.cx.update(|cx| {
            let task = crate::actions::rerun(id, false, cx);
            cx.spawn(async move |_| *sink.borrow_mut() = Some(task.await))
                .detach();
        });
        h.wait("the re-run to finish", |_| outcome.borrow().is_some());
        assert_eq!(outcome.borrow_mut().take(), Some(Ok(())));
        h.wait("the copy listed", |cx| job_ids(&root, cx).len() == 2);
    })
    .await;
}

#[sqlx::test]
async fn a_waiting_parent_stays_active_until_its_child_finishes(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let parent = h.create_job("parent");
        let child = h.create(spec("child", &[], Some(parent)));
        crate::platform::replace("/projects/default/jobs");
        let root = h.open();
        let state = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let table = root.jobs_page()?.read(cx).table().clone();
                let job = table.read(cx).delegate().job(parent)?;
                Some(job.spec.state.kind())
            })
            .ok()
            .flatten()
        };
        h.wait("the parent listed", |cx| job_ids(&root, cx) == [parent]);

        h.start(parent);
        h.succeed(parent);
        h.wait("the parent waiting", |cx| {
            state(&root, cx) == Some(JobStateKind::Waiting)
        });
        assert!(crate::views::jobs::ACTIVE.contains(&JobStateKind::Waiting));

        h.start(child);
        h.succeed(child);
        h.wait("the parent settled", |cx| {
            state(&root, cx) == Some(JobStateKind::Succeeded)
        });
        assert_eq!(job_ids(&root, &mut h.cx), [parent], "children stay nested");
    })
    .await;
}

#[sqlx::test]
async fn specs_run_from_a_dialog_built_from_their_inputs(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let spec = metor_ci_types::api::CreateJobSpec {
            name: "release".into(),
            description: Some("Builds and deploys".into()),
            program: "def main(\n\
                      env = choice(['staging', 'prod'], default = 'staging'),\n\
                      shards = integer(2, min = 1, max = 4),\n\
                      ref = string(None, description = 'Branch'),\n\
                      ctx = None):\n    \
                      return job('deploy-' + env, [task('go', 'echo ' + shell_quote(ref))])"
                .into(),
        };
        h.block(h.client.project("default").job_specs().create(&spec))
            .expect("create spec");
        let root = h.open();
        go(&mut h.cx, "/projects/default/specs");
        h.wait("the spec listed", |cx| {
            root.update(cx, |root, _, cx| {
                root.specs_page()
                    .map(|p| p.read(cx).names(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == ["release"]
        });

        go(&mut h.cx, "/projects/default/specs/release");
        h.wait("the spec's page", |cx| {
            root.update(cx, |root, _, cx| {
                root.spec_page()
                    .is_some_and(|p| p.read(cx).spec(cx).is_some())
            })
            .unwrap_or(false)
        });
        let dialog = root
            .update(&mut h.cx, |root, _, cx| {
                let page = root.spec_page().unwrap().clone();
                page.update(cx, |p, cx| p.open_run(cx));
                page.read(cx)
                    .dialog()
                    .map(|d| d.read(cx).run_form().clone())
            })
            .unwrap()
            .expect("the dialog opens");
        // Running with a required input empty and a number out of range marks both fields.
        h.cx.update(|cx| {
            dialog.update(cx, |d, cx| {
                d.set_text("shards", "9", cx);
                d.run(cx);
            })
        });
        let problems = h.cx.read(|cx| dialog.read(cx).problems(cx));
        let names: Vec<&str> = problems.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["shards", "ref"], "{problems:?}");
        h.cx.update(|cx| {
            dialog.update(cx, |d, cx| {
                d.set_text("shards", "3", cx);
                d.set_text("ref", "main", cx);
                d.pick("env", "prod", cx);
                d.run(cx);
            })
        });
        // The run opens on its own page, listing its job.
        h.wait("the run's page", |cx| {
            root.update(cx, |root, _, cx| {
                root.job_page().is_some_and(|p| {
                    let p = p.read(cx);
                    p.shows_run()
                        && p.holds_run("release", 1, cx)
                        && p.run_list()
                            .read(cx)
                            .delegate()
                            .items()
                            .iter()
                            .map(|i| i.row.title.to_string())
                            .collect::<Vec<_>>()
                            == ["deploy-prod"]
                })
            })
            .unwrap_or(false)
        });
        let jobs = h
            .block(h.client.project("default").jobs().list(
                &metor_ci_types::api::JobFilter::default(),
                &Default::default(),
            ))
            .expect("list jobs")
            .items;
        let job = &jobs[0];
        assert_eq!(job.name, "deploy-prod");
        assert_eq!(job.spec.spec_run.map(|r| r.number), Some(1));
        assert_eq!(job.spec.tasks[0].cmds, ["echo 'main'"]);

        // The run's job becomes the subject on the same page, and the run again after (D192).
        let page = root
            .update(&mut h.cx, |root, _, _| root.job_page().cloned())
            .unwrap()
            .expect("the run's page");
        let job_id = job.id;
        h.cx.update(|cx| {
            crate::app::navigate(
                crate::route::Route::Job(crate::route::JobRoute::new(job_id)),
                cx,
            )
        });
        h.wait("the job as subject", |cx| {
            root.update(cx, |root, _, cx| {
                let p = root.job_page()?;
                Some(p.entity_id() == page.entity_id() && p.read(cx).id() == Some(job_id))
            })
            .ok()
            .flatten()
                == Some(true)
        });
        h.cx.update(|cx| {
            crate::app::navigate(crate::route::Route::SpecRun("release".into(), 1), cx)
        });
        h.wait("the run as subject again", |cx| {
            root.update(cx, |root, _, cx| {
                let p = root.job_page()?;
                Some(p.entity_id() == page.entity_id() && p.read(cx).shows_run())
            })
            .ok()
            .flatten()
                == Some(true)
        });

        go(&mut h.cx, "/projects/default/specs/release");
        h.wait("the run listed", |cx| {
            root.update(cx, |root, _, cx| {
                root.spec_page()
                    .map(|p| p.read(cx).run_numbers())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == [1]
        });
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
        assert_eq!(route.ok(), Some(crate::route::Route::Home));
    })
    .await;
}

/// The rows of the jobs table as `(id, depth)`, by reading the list's nodes.
fn tree(root: &WindowHandle<Root>, cx: &mut TestAppContext) -> Vec<(JobId, usize)> {
    root.update(cx, |root, _, cx| {
        let Some(page) = root.jobs_page() else {
            return Vec::new();
        };
        let table = page.read(cx).table().clone();
        table.read(cx).delegate().tree()
    })
    .unwrap_or_default()
}

#[sqlx::test]
async fn filters_come_from_the_url_and_children_expand(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let parent = h.create_job("parent");
        let child = h.create(spec("child", &[], Some(parent)));
        let other = h.create_job("other");
        crate::platform::replace("/projects/default/jobs");
        let root = h.open();
        // This test reads the table's rows, which it only lays out while it shows.
        h.cx.update(|cx| {
            crate::settings::Settings::update(cx, |s| {
                s.views
                    .insert("jobs".into(), crate::settings::ListView::Table);
            })
        });
        // Children never show at the top level.
        h.wait("root jobs", |cx| job_ids(&root, cx) == [other, parent]);

        go(
            &mut h.cx,
            "/projects/default/jobs?name=parent&state=pending",
        );
        h.wait("the filtered list", |cx| job_ids(&root, cx) == [parent]);

        root.update(&mut h.cx, |root, _, cx| {
            let page = root.jobs_page().unwrap().clone();
            page.update(cx, |page, cx| page.toggle_children(parent, cx));
        })
        .unwrap();
        h.wait("the child under its parent", |cx| {
            tree(&root, cx) == [(parent, 0), (child, 1)]
        });
        // The expanded parent lists its task before its child.
        let rows = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let table = root.jobs_page()?.read(cx).table().clone();
                Some(table.read(cx).delegate().rows())
            })
            .ok()
            .flatten()
            .unwrap_or_default()
        };
        h.wait("the parent's task row", |cx| {
            rows(&root, cx)
                == [
                    (format!("#{parent}"), 0),
                    ("main".to_string(), 1),
                    (format!("#{child}"), 1),
                ]
        });

        // Back to the unfiltered list.
        go(&mut h.cx, "/projects/default/jobs");
        h.wait("all root jobs", |cx| job_ids(&root, cx) == [other, parent]);
    })
    .await;
}

/// The list view's chevron expands and collapses a row, as the table's does.
#[sqlx::test]
async fn list_rows_expand_and_collapse_from_their_chevron(pool: PgPool) {
    use metor_gpui::ListDelegate;

    Harness::run(pool, None, |h| {
        let parent = h.create_job("parent");
        let child = h.create(spec("child", &[], Some(parent)));
        crate::platform::replace("/projects/default/jobs");
        let root = h.open();
        h.cx.update(|cx| {
            crate::settings::Settings::update(cx, |s| {
                s.views
                    .insert("jobs".into(), crate::settings::ListView::List);
            })
        });
        h.wait("the parent", |cx| job_ids(&root, cx) == [parent]);

        // The chevron's own path: the list's delegate, inside an update of the list.
        let chevron = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let list = root.jobs_page().unwrap().read(cx).list().clone();
                list.update(cx, |list, cx| list.delegate_mut().toggle(0, cx));
            })
            .unwrap();
        };
        let expanded = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let list = root.jobs_page()?.read(cx).list().clone();
                let list = list.read(cx);
                Some(list.delegate().row(0, cx).expanded)
            })
            .ok()
            .flatten()
            .flatten()
        };
        chevron(&root, &mut h.cx);
        h.wait("the parent expanded", |cx| {
            expanded(&root, cx) == Some(true)
        });
        h.wait("the child under its parent", |cx| {
            tree(&root, cx) == [(parent, 0), (child, 1)]
        });
        chevron(&root, &mut h.cx);
        h.wait("the parent collapsed", |cx| {
            expanded(&root, cx) == Some(false)
        });
    })
    .await;
}

#[sqlx::test]
async fn the_graph_tab_shows_the_whole_family_live(pool: PgPool) {
    use crate::views::job::family::task_id;

    Harness::run(pool, None, |h| {
        let upstream = h.create_job("upstream");
        let anchor = h.create(spec("anchor", &[upstream], None));
        let dependent = h.create(spec("dependent", &[anchor], None));
        let child = h.create(spec("child", &[], Some(anchor)));
        let far = h.create(spec("far", &[dependent], None));
        let unrelated = h.create_job("unrelated");
        // A finished member, so its box starts collapsed.
        h.start(upstream);
        h.succeed(upstream);

        let root = h.open();
        go(&mut h.cx, &format!("/projects/default/jobs/{anchor}"));
        let members = |root: &WindowHandle<Root>, cx: &mut TestAppContext| -> Vec<JobId> {
            root.update(cx, |root, _, cx| {
                let page = root.job_page()?.read(cx);
                let family = page.family().read(cx);
                Some(family.family()?.jobs.keys().copied().collect())
            })
            .ok()
            .flatten()
            .unwrap_or_default()
        };
        h.wait("the family on the default tab", |cx| {
            members(&root, cx) == [upstream, anchor, dependent, child, far]
        });
        assert!(!members(&root, &mut h.cx).contains(&unrelated));
        root.update(&mut h.cx, |root, _, cx| {
            let family = root.job_page().unwrap().read(cx).family().read(cx);
            assert!(family.expanded(anchor) && family.expanded(child));
            assert!(!family.expanded(upstream), "finished and fine: collapsed");
        })
        .unwrap();

        // A new child of a member joins without a refresh.
        let late = h.create(spec("late", &[], Some(child)));
        h.wait("the new grandchild", |cx| {
            members(&root, cx).contains(&late)
        });

        // A task in another job's box makes that job the subject, without a new page, and
        // opens its log in the side panel (D173).
        let (page_before, family_before) = root
            .update(&mut h.cx, |root, _, cx| {
                let page = root.job_page().unwrap().clone();
                let family = page.read(cx).family().clone();
                (page.entity_id(), family.entity_id())
            })
            .unwrap();
        root.update(&mut h.cx, |root, _, cx| {
            let family = root.job_page().unwrap().read(cx).family().clone();
            let graph = family.read(cx).graph().unwrap().clone();
            graph.update(cx, |_, cx| {
                cx.emit(metor_gpui::graph::GraphEvent::NodeClicked(task_id(
                    child, 0,
                )))
            });
        })
        .unwrap();
        h.wait("the child's log in the panel", |cx| {
            root.update(cx, |root, _, cx| {
                root.job_page()?
                    .read(cx)
                    .panel_task()
                    .map(|(job, task)| (*job, task.as_str().to_string()))
            })
            .ok()
            .flatten()
                == Some((child, "main".to_string()))
        });
        root.update(&mut h.cx, |root, _, cx| {
            let page = root.job_page().unwrap().clone();
            assert_eq!(page.read(cx).id(), Some(child));
            assert_eq!(page.entity_id(), page_before, "the same page");
            assert_eq!(page.read(cx).family().entity_id(), family_before);
            assert_eq!(
                root.location(),
                format!("/projects/default/jobs/{child}/graph/tasks/main")
            );
        })
        .unwrap();

        // Clicking the anchor's box header switches back, and closes the panel.
        root.update(&mut h.cx, |root, _, cx| {
            let family = root.job_page().unwrap().read(cx).family().clone();
            let graph = family.read(cx).graph().unwrap().clone();
            graph.update(cx, |_, cx| {
                cx.emit(metor_gpui::graph::GraphEvent::GroupClicked(
                    crate::views::job::family::box_id(anchor),
                ))
            });
        })
        .unwrap();
        h.wait("the anchor as subject again", |cx| {
            root.update(cx, |root, _, cx| {
                let page = root.job_page()?.read(cx);
                Some((page.id(), page.panel_task().is_none(), root.location()))
            })
            .ok()
            .flatten()
                == Some((
                    Some(anchor),
                    true,
                    format!("/projects/default/jobs/{anchor}"),
                ))
        });
    })
    .await;
}

#[sqlx::test]
async fn the_runners_page_shows_owned_jobs(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let id = h.create_job("busy");
        h.start(id);
        let root = h.open();
        go(&mut h.cx, "/runners");
        h.wait("the runner with its job", |cx| {
            root.update(cx, |root, _, cx| {
                root.runners_page()
                    .map(|page| page.read(cx).rows(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == [("fake-1".to_string(), vec![id])]
        });
    })
    .await;
}

#[sqlx::test]
async fn the_queue_pages_follow_entries_live(pool: PgPool) {
    use metor_ci_client::CreateJobOutcome;
    use metor_ci_types::api::{CreateQueue, Ref};

    Harness::run(pool, None, |h| {
        h.block(h.client.project("default").queues().create(&CreateQueue {
            name: "bench".into(),
            concurrency: 1,
            paused: false,
        }))
        .expect("create queue");
        let mut body = spec("flash", &[], None);
        body.queue = Some(Ref::Name("bench".into()));
        let submit = |h: &Harness| {
            h.block(h.client.project("default").jobs().submit(&body))
                .expect("submit")
        };
        let CreateJobOutcome::Created(holder) = submit(h) else {
            panic!("the first job takes the slot");
        };
        let root = h.open();
        go(&mut h.cx, "/projects/default/queues");
        let rows = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                root.queues_page()
                    .map(|page| page.read(cx).rows(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        };
        h.wait("the queue with its holder", |cx| {
            rows(&root, cx) == [("bench".to_string(), 1, 0)]
        });

        let entry = |o| match o {
            CreateJobOutcome::Enqueued(e) => e.entry_id,
            CreateJobOutcome::Created(j) => panic!("job {} was not enqueued", j.id),
        };
        let first = entry(submit(h));
        let second = entry(submit(h));
        h.wait("two waiting", |cx| {
            rows(&root, cx) == [("bench".to_string(), 1, 2)]
        });

        go(&mut h.cx, "/projects/default/queues/bench");
        let entries = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                root.queue_page()
                    .map(|page| page.read(cx).entries(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        };
        h.wait("the entries in order", |cx| {
            entries(&root, cx) == [first, second]
        });

        // Removing from the page takes the entry out; the holder finishing pops the other.
        root.update(&mut h.cx, |root, _, cx| {
            let page = root.queue_page().unwrap().clone();
            page.update(cx, |page, cx| page.remove(second, cx));
        })
        .unwrap();
        h.wait("the removal", |cx| entries(&root, cx) == [first]);
        h.block(h.client.project("default").jobs().cancel(holder.id))
            .expect("cancel");
        h.wait("the pop", |cx| entries(&root, cx).is_empty());
    })
    .await;
}

#[sqlx::test]
async fn the_webhook_pages_show_deliveries(pool: PgPool) {
    use metor_ci_types::api::CreateWebhook;

    Harness::run(pool, None, |h| {
        let spec = metor_ci_types::api::CreateJobSpec {
            name: "echo".into(),
            description: None,
            program: "def main(ref = string(None)):\n    \
                      return job('echo', [task('a', 'echo ' + shell_quote(ref))])"
                .into(),
        };
        h.block(h.client.project("default").job_specs().create(&spec))
            .expect("create spec");
        let body: CreateWebhook = serde_json::from_value(serde_json::json!({
            "name": "gh",
            "spec": "echo",
            "args": "{'ref': body.ref}",
            "when": "'ref' in body",
        }))
        .unwrap();
        h.block(h.client.project("default").webhooks().create(&body))
            .expect("create webhook");
        let send = |h: &Harness, payload: &str| {
            h.block(h.client.project("default").webhooks().deliver(
                "default",
                "gh",
                &[],
                payload.as_bytes().to_vec(),
                &[("content-type".into(), "application/json".into())],
            ))
            .expect("deliver")
        };
        let created = send(h, r#"{"ref": "main"}"#);
        let skipped = send(h, r#"{"zen": "hi"}"#);
        assert!(created.job_id.is_some() && skipped.skipped);

        let root = h.open();
        go(&mut h.cx, "/projects/default/webhooks");
        h.wait("the webhook listed", |cx| {
            root.update(cx, |root, _, cx| {
                root.webhooks_page()
                    .map(|page| page.read(cx).rows(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == [("gh".to_string(), false)]
        });

        go(&mut h.cx, "/projects/default/webhooks/gh");
        let ids = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                root.webhook_page()
                    .map(|page| page.read(cx).delivery_ids())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        };
        h.wait("both deliveries, newest first", |cx| {
            ids(&root, cx) == [skipped.delivery_id, created.delivery_id]
        });

        // A new delivery shows after Refresh, and selecting one loads its body.
        let third = send(h, r#"{"ref": "dev"}"#);
        root.update(&mut h.cx, |root, _, cx| {
            let page = root.webhook_page().unwrap().clone();
            page.update(cx, |page, cx| {
                page.refresh(cx);
                page.select(created.delivery_id, cx);
            });
        })
        .unwrap();
        h.wait("the refreshed list and the open delivery", |cx| {
            let body = root
                .update(cx, |root, _, cx| {
                    root.webhook_page()
                        .and_then(|page| page.read(cx).selected().and_then(|d| d.body.clone()))
                })
                .ok()
                .flatten();
            ids(&root, cx).first() == Some(&third.delivery_id)
                && body.as_deref() == Some(r#"{"ref": "main"}"#)
        });
    })
    .await;
}

#[sqlx::test]
async fn signing_in_through_a_provider(pool: PgPool) {
    use metor_ci_types::api::CreateIdentityProvider;
    use metor_ci_types::{Grant, GrantRole, Identity};

    Harness::run(pool, None, |h| {
        let body: CreateIdentityProvider = serde_json::from_value(serde_json::json!({
            "name": "github", "kind": "github", "display_name": "GitHub", "client_id": "c",
        }))
        .unwrap();
        let provider = h
            .block(h.client.identity_providers().create(&body))
            .expect("create provider");
        let grant = Grant {
            role: Some(GrantRole::User),
            rights: vec![],
        };
        let who = Identity {
            subject: "583231".into(),
            name: "Ada".into(),
            ..Identity::default()
        };
        let token = h.block(h.server.sign_in(&provider, &who, &grant));

        // Signed out, the login page offers the provider and leaves for its sign-in.
        h.cx.update(|cx| {
            use gpui::BorrowAppContext;
            cx.update_global::<Session, _>(|s, _| s.sign_out());
        });
        let root = h.open();
        h.wait("the GitHub button", |cx| {
            root.update(cx, |root, _, cx| {
                root.login_page()
                    .map(|p| p.read(cx).provider_names())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == ["github"]
        });
        // The token form waits behind "Use a token or another server".
        root.update(&mut h.cx, |root, _, cx| {
            let page = root.login_page().unwrap().clone();
            assert!(!page.read(cx).shows_token_form());
            page.update(cx, |p, cx| p.set_advanced(true, cx));
            assert!(page.read(cx).shows_token_form());
            page.update(cx, |p, cx| p.sign_in_with("github", cx));
        })
        .unwrap();
        let opened = crate::platform::opened();
        assert!(
            opened
                .last()
                .is_some_and(|u| u.ends_with("/auth/github/login?return_to=%2Fprojects%2Fdefault")),
            "{opened:?}"
        );

        // Coming back with the token in the fragment signs in and clears it from the URL.
        crate::platform::replace(&format!("/projects/default/jobs#token={token}"));
        h.open();
        h.wait("the session", |cx| {
            cx.read(|cx| {
                let s = cx.global::<Session>();
                s.is_signed_in() && s.is_session()
            })
        });
        assert_eq!(crate::platform::location(), "/projects/default/jobs");
    })
    .await;
}

#[sqlx::test]
async fn role_bindings_are_made_on_the_access_page(pool: PgPool) {
    use metor_ci_types::api::CreateIdentityProvider;
    use metor_ci_types::{Operation, ResourceKind, Right};

    Harness::run(pool, None, |h| {
        let body: CreateIdentityProvider = serde_json::from_value(serde_json::json!({
            "name": "corp", "kind": "oidc", "issuer": "https://id.example.com",
            "display_name": "Corp", "client_id": "c",
        }))
        .unwrap();
        h.block(h.client.identity_providers().create(&body))
            .expect("create provider");
        let root = h.open();
        go(&mut h.cx, "/access/bindings");
        h.wait("the provider known", |cx| {
            root.update(cx, |root, _, cx| {
                root.access_page().map(|p| p.read(cx).provider_count(cx))
            })
            .ok()
            .flatten()
                == Some(1)
        });
        let right = Right {
            op: Operation::Update,
            resource: ResourceKind::Queue,
            name: Some("bench-*".into()),
        };
        root.update(&mut h.cx, |root, _, cx| {
            let page = root.access_page().unwrap().clone();
            page.update(cx, |p, cx| p.new_binding(cx));
            let form = page.read(cx).binding_form().expect("the form opens");
            form.update(cx, |f, cx| {
                f.fill("staff", "staff", right.clone(), cx);
                f.save(cx);
            });
        })
        .unwrap();
        h.wait("the new binding listed", |cx| {
            root.update(cx, |root, _, cx| {
                root.access_page()
                    .map(|p| p.read(cx).binding_names(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
                == ["staff"]
        });
        let b = h
            .block(h.client.role_bindings().get("staff"))
            .expect("the binding exists");
        assert_eq!(b.spec.grant.rights, [right]);
    })
    .await;
}

#[sqlx::test]
async fn home_shows_a_spec_run_as_one_row_beside_loose_jobs(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let spec = metor_ci_types::api::CreateJobSpec {
            name: "release".into(),
            description: None,
            program: "def main():\n    \
                      return [job('a', [task('go', 'true')]), job('b', [task('go', 'true')])]"
                .into(),
        };
        h.block(h.client.project("default").job_specs().create(&spec))
            .expect("create spec");
        h.block(
            h.client
                .project("default")
                .job_specs()
                .run("release", Default::default()),
        )
        .expect("run spec");
        h.create_job("loose");
        let root = h.open();
        let titles = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                let Some(page) = root.home_page() else {
                    return Vec::new();
                };
                let list = page.read(cx).list().clone();
                list.read(cx)
                    .delegate()
                    .items()
                    .iter()
                    .map(|i| (i.row.title.to_string(), i.lines.len()))
                    .collect()
            })
            .unwrap_or_default()
        };
        // The run's two jobs are one row, its jobs behind the chevron; the loose job is newest.
        h.wait("the run and the loose job", |cx| {
            titles(&root, cx) == [("loose".to_string(), 1), ("release #1".to_string(), 2)]
        });
    })
    .await;
}

#[sqlx::test]
async fn the_specs_list_follows_each_specs_last_run(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let spec = metor_ci_types::api::CreateJobSpec {
            name: "release".into(),
            description: None,
            program: "def main():\n    return [job('a', [task('go', 'true')])]".into(),
        };
        h.block(h.client.project("default").job_specs().create(&spec))
            .expect("create spec");
        let root = h.open();
        go(&mut h.cx, "/projects/default/specs");
        let last_runs = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                root.specs_page()
                    .map(|p| p.read(cx).last_runs(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        };
        h.wait("the spec, never run", |cx| last_runs(&root, cx) == [None]);

        // A run made elsewhere shows on the row without a reload (D224).
        h.block(
            h.client
                .project("default")
                .job_specs()
                .run("release", Default::default()),
        )
        .expect("run spec");
        h.wait("the run on the row", |cx| {
            last_runs(&root, cx) == [Some((1, JobStateKind::Pending))]
        });
    })
    .await;
}

#[sqlx::test]
async fn metadata_shows_as_pills_and_filters_the_jobs_list(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let spec = metor_ci_types::api::CreateJobSpec {
            name: "release".into(),
            description: None,
            program: "METADATA = {'git.repo': 'https://github.com/metor-io/ci'}\n\
                      def main():\n    \
                      return run([job('a', [task('go', 'true')], metadata = {'team': 'ci'})],\n               \
                      metadata = {'git.commit': '53ccffd9a1', 'git.branch': 'main'})"
                .into(),
        };
        h.block(h.client.project("default").job_specs().create(&spec)).expect("create spec");
        h.block(h.client.project("default").job_specs().run("release", Default::default()))
            .expect("run spec");
        let other = h.create_job("other");
        let root = h.open();
        // The run's row carries its commit and branch, the commit linked through the spec's repo.
        h.wait("the run's pills", |cx| {
            root.update(cx, |root, _, cx| {
                let Some(page) = root.home_page() else {
                    return false;
                };
                let list = page.read(cx).list().clone();
                let items = list.read(cx).delegate().items().to_vec();
                items.iter().any(|i| {
                    let tags: Vec<(String, Option<String>)> = i
                        .row
                        .tags
                        .iter()
                        .map(|t| (t.text.to_string(), t.href.as_ref().map(|h| h.to_string())))
                        .collect();
                    tags == [
                        ("main".to_string(), Some("https://github.com/metor-io/ci/tree/main".into())),
                        (
                            "53ccffd".to_string(),
                            Some("https://github.com/metor-io/ci/commit/53ccffd9a1".into()),
                        ),
                    ]
                })
            })
            .unwrap_or(false)
        });

        go(&mut h.cx, "/projects/default/jobs?meta.team=ci");
        h.wait("only the labelled job", |cx| {
            let ids = job_ids(&root, cx);
            ids.len() == 1 && !ids.contains(&other)
        });
    })
    .await;
}

#[sqlx::test]
async fn projects_scope_pages_and_the_all_view_mixes_them(pool: PgPool) {
    use metor_ci_types::api::{CreateJobSpec, CreateProject};

    Harness::run(pool, None, |h| {
        h.block(h.client.projects().create(&CreateProject {
            name: "fsw".into(),
            description: None,
            metadata: Default::default(),
            id_token_sub: None,
        }))
        .expect("create project");
        let program = "def main():\n    return job('build', [task('make', 'true')])\n";
        for (project, name) in [("default", "release"), ("fsw", "flash")] {
            h.block(
                h.client
                    .project(project)
                    .job_specs()
                    .create(&CreateJobSpec {
                        name: name.into(),
                        description: None,
                        program: program.into(),
                    }),
            )
            .expect("create spec");
        }
        let fsw_job = h
            .block(
                h.client
                    .project("fsw")
                    .jobs()
                    .create(&spec("fsw-job", &[], None)),
            )
            .expect("create job")
            .id;
        let default_job = h.create_job("default-job");

        let root = h.open();
        let specs = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
            root.update(cx, |root, _, cx| {
                root.specs_page()
                    .map(|p| p.read(cx).names(cx))
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        };
        go(&mut h.cx, "/projects/fsw/specs");
        h.wait("fsw's spec alone", |cx| specs(&root, cx) == ["flash"]);

        // Switching keeps the kind of page, now in the other project.
        h.cx.update(|cx| {
            crate::app::navigate_in(
                crate::route::Within::Project("default".into()),
                crate::route::Route::Specs,
                cx,
            )
        });
        h.wait("default's spec alone", |cx| specs(&root, cx) == ["release"]);
        assert_eq!(crate::platform::location(), "/projects/default/specs");

        // The All view's jobs span both projects.
        go(&mut h.cx, "/all/jobs");
        h.wait("jobs of both projects", |cx| {
            let mut ids = job_ids(&root, cx);
            ids.sort();
            ids == [fsw_job, default_job]
        });

        // Pages by name have no project to look in without a prefix.
        go(&mut h.cx, "/specs/release");
        h.wait("not found", |cx| {
            root.update(cx, |root, _, _| root.not_found())
                .unwrap_or_default()
        });
    })
    .await;
}

/// Outputs on the job page (plan 20 §9): the Artifacts tab lists the files and reports and
/// downloads through a fresh link, the Tests tab loads the cases from the store with the
/// failures first, and the task's row sums them up.
#[sqlx::test]
async fn the_job_page_shows_artifacts_and_tests(pool: PgPool) {
    use metor_ci_types::artifact::TestCounts;
    use metor_ci_types::test_report::{TestCase, TestReport, TestStatus};

    let store = test_store().await;
    Harness::run_with(
        pool,
        None,
        |c| c.artifacts = Some(store),
        |h| {
            let id = h.create_job("outputs");
            h.start(id);
            let runner = h.server.mint(Role::Runner, Some("fake-1"));
            let token =
                metor_ci_auth::attenuate_for_job(&runner, id.0, std::time::SystemTime::now())
                    .expect("job token");
            let job = Client::new(&h.server.url, token).unwrap().artifacts();
            let main = Some(TaskKey::new("main").unwrap());
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("app.txt");
            std::fs::write(&file, "bundle").unwrap();
            h.block(job.upload_file(id, main.clone(), &file, "dist/app.txt"))
                .expect("upload a file");
            let case = |name: &str, status| TestCase {
                suite: "s".into(),
                name: name.into(),
                classname: None,
                status,
                duration_ms: Some(5),
                message: None,
                output: Some(format!("{name} output")),
            };
            let cases = vec![
                case("passes", TestStatus::Passed),
                case("fails", TestStatus::Failed),
            ];
            let report = TestReport {
                counts: TestCounts::of(&cases, Some(10)),
                cases,
            };
            h.block(job.upload_report(id, main.clone(), "junit.xml", &report))
                .expect("upload a report");

            let root = h.open();
            go(&mut h.cx, &format!("/projects/default/jobs/{id}/artifacts"));
            let names = |root: &WindowHandle<Root>, cx: &mut TestAppContext| -> Vec<String> {
                root.update(cx, |root, _, cx| {
                    root.job_page().map_or_else(Vec::new, |p| {
                        p.read(cx)
                            .shown_outputs(cx)
                            .iter()
                            .map(|a| a.spec.name().to_string())
                            .collect()
                    })
                })
                .unwrap()
            };
            h.wait("both artifacts", |cx| {
                names(&root, cx) == ["dist/app.txt", "junit.xml"]
            });
            // A download asks for a link on the click and opens it.
            root.update(&mut h.cx, |root, _, cx| {
                let page = root.job_page().unwrap().clone();
                let first = page.read(cx).shown_outputs(cx)[0].id;
                page.update(cx, |p, cx| p.download(first, cx));
            })
            .unwrap();
            h.wait("the download link", |_| {
                crate::platform::opened()
                    .iter()
                    .any(|u| u.contains("metor-ci-test") && u.contains("X-Amz-Signature"))
            });

            go(&mut h.cx, &format!("/projects/default/jobs/{id}/tests"));
            h.wait("the cases, failures first", |cx| {
                root.update(cx, |root, _, cx| {
                    let page = root.job_page().unwrap().read(cx);
                    let rows: Vec<(TestStatus, String)> = page
                        .case_table()
                        .read(cx)
                        .delegate()
                        .rows()
                        .iter()
                        .map(|r| (r.case.status, r.case.name.clone()))
                        .collect();
                    rows == [
                        (TestStatus::Failed, "fails".to_string()),
                        (TestStatus::Passed, "passes".to_string()),
                    ]
                })
                .unwrap()
            });
            let pills = root
                .update(&mut h.cx, |root, _, cx| {
                    root.job_page()
                        .unwrap()
                        .read(cx)
                        .task_output_pills(id, &TaskKey::new("main").unwrap(), cx)
                        .into_iter()
                        .map(|p| p.text.to_string())
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert_eq!(pills, ["1 file", "tests: 1 failed · 1 passed"]);
        },
    )
    .await;
}

/// Annotation cards (D187): a job shows its own, a root job its children's too, a card with
/// the same context replaces the old one, and removing it takes it off the page.
#[sqlx::test]
async fn annotation_cards_follow_the_job_and_its_children(pool: PgPool) {
    use metor_ci_types::api::{CreateArtifact, NewArtifact};
    use metor_ci_types::artifact::{AnnotationStyle, ArtifactKind};

    Harness::run(pool, None, |h| {
        let root_id = h.create_job("root");
        let child = h.create(spec("child", &[], Some(root_id)));
        let api = h.client.artifacts();
        let note = |job, context: &str, body: &str| CreateArtifact {
            job,
            task: None,
            kind: NewArtifact::Annotation {
                context: Some(context.into()),
                style: AnnotationStyle::Warning,
                body: body.into(),
            },
        };
        h.block(api.create(&note(root_id, "deploy", "Deployed **v1**")))
            .unwrap();
        let theirs = h
            .block(api.create(&note(child, "lint", "3 warnings")))
            .unwrap();

        let root = h.open();
        let cards = |root: &WindowHandle<Root>, cx: &mut TestAppContext| -> Vec<(JobId, String)> {
            root.update(cx, |root, _, cx| {
                root.job_page().map_or_else(Vec::new, |p| {
                    p.read(cx)
                        .shown_cards(cx)
                        .into_iter()
                        .map(|(a, md)| {
                            let ArtifactKind::Annotation { body, .. } = &a.spec.kind else {
                                unreachable!()
                            };
                            assert!(!md.is_empty());
                            (a.spec.job, body.clone())
                        })
                        .collect()
                })
            })
            .unwrap()
        };
        go(&mut h.cx, &format!("/projects/default/jobs/{root_id}"));
        h.wait("the root's and its child's cards", |cx| {
            cards(&root, cx)
                == [
                    (root_id, "Deployed **v1**".to_string()),
                    (child, "3 warnings".to_string()),
                ]
        });
        h.block(api.create(&note(root_id, "deploy", "Deployed **v2**")))
            .unwrap();
        h.wait("the replaced card", |cx| {
            cards(&root, cx).first().map(|c| c.1.as_str()) == Some("Deployed **v2**")
        });
        go(&mut h.cx, &format!("/projects/default/jobs/{child}"));
        h.wait("only the child's own card", |cx| {
            cards(&root, cx) == [(child, "3 warnings".to_string())]
        });
        h.block(api.delete(theirs.id)).unwrap();
        h.wait("no cards", |cx| cards(&root, cx).is_empty());
    })
    .await;
}

/// ID tokens in the GUI (plan 23 §7): the job page lists the subject's tokens as a task mints
/// them, and the project settings page edits the subject template with a live preview.
#[sqlx::test]
async fn id_tokens_show_on_the_job_and_project_pages(pool: PgPool) {
    let keys = std::env::temp_dir().join(format!("metor-ci-web-oidc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&keys);
    let key = metor_ci_auth::OidcKey::generate().unwrap();
    let key_path = metor_ci_auth::write_oidc(&key, &keys, false).unwrap();
    Harness::run_with(
        pool,
        None,
        move |c| {
            c.oidc = Some(metor_ci_server::config::IdTokenConfig::new(key_path));
        },
        |h| {
            let id = h.create_job("deploy");
            h.start(id);
            let runner_token = h.server.mint(Role::Runner, Some("fake-1"));
            let job_token =
                metor_ci_auth::attenuate_for_job(&runner_token, id.0, std::time::SystemTime::now())
                    .unwrap();
            let job_client = Client::new(&h.server.url, job_token).unwrap();
            let mint = |h: &Harness, audience: &str| {
                h.block(job_client.jobs().id_token(
                    id,
                    &metor_ci_types::api::CreateIdToken {
                        audience: Some(audience.into()),
                        ..Default::default()
                    },
                ))
                .expect("mint");
            };
            mint(h, "sts.amazonaws.com");

            let root = h.open();
            go(&mut h.cx, &format!("/projects/default/jobs/{id}"));
            let audiences = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
                root.update(cx, |root, _, cx| {
                    root.job_page()
                        .map(|p| p.read(cx).id_token_audiences())
                        .unwrap_or_default()
                })
                .unwrap_or_default()
            };
            h.wait("the first token", |cx| {
                audiences(&root, cx) == ["sts.amazonaws.com"]
            });
            // A token minted without a job change shows once the running job's list refreshes.
            mint(h, "vault");
            h.succeed(id);
            h.wait("both tokens", |cx| {
                audiences(&root, cx) == ["sts.amazonaws.com", "vault"]
            });

            go(&mut h.cx, "/projects/default/settings");
            let preview = |root: &WindowHandle<Root>, cx: &mut TestAppContext| {
                root.update(cx, |root, _, cx| {
                    root.project_page()
                        .and_then(|p| p.read(cx).subject_preview(cx))
                })
                .ok()
                .flatten()
            };
            h.wait("the default subject", |cx| {
                preview(&root, cx).as_deref()
                    == Some("project:default:spec:deploy:trigger:webhook:push")
            });
            root.update(&mut h.cx, |root, _, cx| {
                let page = root.project_page().unwrap().clone();
                page.update(cx, |p, cx| {
                    p.toggle_key("project_id", cx);
                    p.toggle_key("trigger", cx);
                    p.save_sub(cx);
                });
            })
            .unwrap();
            h.wait("the saved template", |cx| {
                cx.update(|cx| match crate::project::here(cx) {
                    crate::project::Here::Project(p) => {
                        p.spec.id_token_sub
                            == Some(vec!["project_id".to_owned(), "trigger".to_owned()])
                    }
                    _ => false,
                })
            });
            let preview = preview(&root, &mut h.cx).unwrap();
            assert!(
                preview.starts_with("project_id:") && preview.ends_with(":trigger:webhook"),
                "{preview}"
            );
        },
    )
    .await;
    std::fs::remove_dir_all(&keys).ok();
}

/// Builds, then asks which benches to test on, then releases and offers a deploy.
const HIL: &str = r#"
def flash(bench = choice(["a", "b"], default = "a"), ctx = None):
    return job("flash " + bench, [task("t", "true")])

def hil(plan = stages([block("Flash", flash)], presets = {"Both": [
        stage("Flash", id = "one", bench = "a"), stage("Flash", after = ["one"], bench = "b")]})):
    if len(plan.stages) > 2:
        fail("at most two stages")
    return plan.jobs()

def deploy(env = choice(["staging", "prod"])):
    return job("deploy " + env, [task("t", "true")])

def main():
    build = job("build", [task("t", "true")])
    tests = gate("HIL", hil, depends_on = [build])
    release = job("release", [task("t", "true")], depends_on = [tests])
    return [build, tests, release, gate("Deploy", deploy, depends_on = [release], optional = True)]
"#;

/// Gates in the GUI (plan 26 §8, D301): the run offers its open gate, whose box in the graph and row
/// in the list hold the planned stages, with a live preview, and submitting puts its jobs in their
/// place. The optional gate is a button outside the run's state.
#[sqlx::test]
async fn gates_are_submitted_from_the_graph(pool: PgPool) {
    use metor_ci_types::api::CreateJobSpec;

    Harness::run(pool, None, |h| {
        let project = h.client.project("default");
        h.block(project.job_specs().create(&CreateJobSpec {
            name: "pipeline".into(),
            description: None,
            program: HIL.into(),
        }))
        .expect("create spec");
        let spec = metor_ci_types::api::Ref::<metor_ci_types::spec::JobSpec>::parse("pipeline");
        let run = h
            .block(project.job_specs().run(spec, Default::default()))
            .expect("run");
        let [build, hil, release, deploy] = run.run.jobs[..] else {
            panic!("four jobs")
        };
        let finish = |h: &Harness, id: JobId| {
            h.start(id);
            h.succeed(id);
        };
        let root = h.open();
        go(&mut h.cx, "/projects/default/specs/pipeline/runs/1");
        // The optional gate is in the graph, though it isn't one of the run's jobs.
        let on_page =
            |root: &WindowHandle<Root>,
             cx: &mut TestAppContext,
             f: &mut dyn FnMut(&crate::views::job::JobPage, &gpui::App) -> bool| {
                root.update(cx, |root, _, cx| {
                    root.job_page().is_some_and(|p| f(p.read(cx), cx))
                })
                .unwrap_or(false)
            };
        h.wait("every job in the graph", |cx| {
            on_page(&root, cx, &mut |p, cx| p.holds(deploy, cx))
        });
        assert!(!on_page(&root, &mut h.cx, &mut |p, cx| {
            !p.open_gates(cx).is_empty()
        }));
        finish(h, build);
        h.wait("the gate to open", |cx| {
            on_page(&root, cx, &mut |p, cx| {
                p.open_gates(cx).iter().map(|g| g.id).collect::<Vec<_>>() == [hil]
            })
        });

        // The gate has no page of its own: its old link leads to its box in the graph.
        go(&mut h.cx, &format!("/projects/default/jobs/{hil}/tasks"));
        h.wait("the form", |cx| {
            on_page(&root, cx, &mut |p, cx| p.gate_form(cx).is_some())
        });
        let route = crate::route::JobRoute::new(hil);
        assert!(on_page(&root, &mut h.cx, &mut |p, _| p.route() == Some(&route)));
        let (form, family) = root
            .update(&mut h.cx, |root, _, cx| {
                let page = root.job_page().unwrap().read(cx);
                (page.gate_form(cx).cloned().unwrap(), page.family().clone())
            })
            .unwrap();
        let list =
            h.cx.read(|cx| form.read(cx).form().read(cx).stages("plan").cloned())
                .expect("the stage list");
        let gate_box = crate::views::job::family::box_id(hil);
        let in_box = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                let graph = family.read(cx).graph().unwrap().read(cx);
                let group = graph.model().groups.iter().find(|g| g.id == gate_box);
                group.cloned().expect("the gate's box")
            })
        };
        let buttons = |cx: &mut TestAppContext| {
            let footer = in_box(cx).footer.expect("its buttons");
            (footer.start.len(), footer.end[0].label.clone().unwrap())
        };
        assert_eq!(
            buttons(&mut h.cx),
            (2, "Submit".into()),
            "a plus and Presets"
        );
        h.cx.update(|cx| {
            list.update(cx, |l, cx| {
                for _ in 0..3 {
                    l.update_plan(|e| drop(e.add("Flash")), cx);
                }
            })
        });
        h.wait("the stages in the box", |cx| {
            let group = in_box(cx);
            group.editable && (group.nodes.len(), group.edges.len()) == (3, 2)
        });
        // Edits drawn in the graph reach the plan, and what is selected has a side panel.
        let nodes: Vec<u64> = in_box(&mut h.cx).nodes.iter().map(|n| n.id).collect();
        let emit = |cx: &mut TestAppContext, event: metor_gpui::graph::GraphEvent| {
            let graph = cx.read(|cx| family.read(cx).graph().unwrap().clone());
            cx.update(|cx| graph.update(cx, |_, cx| cx.emit(event)));
            cx.run_until_parked();
        };
        use crate::views::job::gate::Side;
        use metor_gpui::graph::{GraphEvent, GraphItem};
        let side = |cx: &mut TestAppContext| cx.read(|cx| family.read(cx).side(cx));
        emit(&mut h.cx, GraphEvent::Selected(None));
        assert_eq!(side(&mut h.cx), None);
        emit(
            &mut h.cx,
            GraphEvent::Connect {
                from: nodes[0],
                to: nodes[2],
            },
        );
        assert_eq!(in_box(&mut h.cx).edges.len(), 3);
        emit(
            &mut h.cx,
            GraphEvent::Selected(Some(GraphItem::Node(nodes[2]))),
        );
        assert_eq!(side(&mut h.cx), Some(Side::Stage(list.clone())));
        let selected = |cx: &mut TestAppContext| {
            cx.read(|cx| list.read(cx).edit().selected().map(str::to_owned))
        };
        assert_eq!(selected(&mut h.cx).as_deref(), Some("s3"));
        // The author's own rule shows in the preview.
        h.wait("the author's rule", |cx| {
            // The preview waits for the edits to settle, on the app's clock.
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.read(|cx| {
                let pane = form.read(cx).preview().read(cx);
                matches!(pane.shown(), Some(Err(e)) if e.contains("at most two"))
            })
        });
        let note = in_box(&mut h.cx).footer.unwrap().note.unwrap().1;
        assert!(note.contains("at most two"), "{note}");
        emit(&mut h.cx, GraphEvent::Delete(GraphItem::Node(nodes[2])));
        assert_eq!(side(&mut h.cx), None, "the panel goes with its stage");
        h.cx.update(|cx| {
            list.update(cx, |l, cx| {
                l.update_plan(|e| e.select(Some("s2")), cx);
                let settings = l.settings().cloned().unwrap();
                settings.update(cx, |s, cx| s.pick("bench", "b", cx));
            })
        });
        h.wait("the preview", |cx| {
            // The preview waits for the edits to settle, on the app's clock.
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.read(|cx| {
                let pane = form.read(cx).preview().read(cx);
                match pane.shown() {
                    Some(Ok(p)) => {
                        let names: Vec<&str> = p.jobs.iter().map(|j| j.name.as_str()).collect();
                        names == ["flash a", "flash b"]
                            && pane.stage_places().get("s1").is_some_and(|p| {
                                matches!(p, metor_ci_types::api::Place::Runner { position: 1, .. })
                            })
                    }
                    _ => false,
                }
            })
        });
        // The run's list has the same plan.
        go(&mut h.cx, "/projects/default/specs/pipeline/runs/1");
        h.cx.run_until_parked();
        let lines = h.cx.read(|cx| {
            let page = root.read(cx).unwrap().job_page().unwrap().read(cx);
            let items = page.run_list().read(cx).delegate().items();
            let gate = items.iter().find(|i| i.key == format!("job-{hil}"));
            let lines = gate.expect("the gate's row").lines.iter();
            lines
                .map(|l| (l.text.to_string(), l.note.clone().unwrap_or_default()))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            lines,
            [
                ("s1 Flash".to_owned(), "a".into()),
                ("s2 Flash".to_owned(), "b · depends on s1".into()),
                ("Add a stage".to_owned(), "".into()),
                ("Presets".to_owned(), "".into()),
                ("Submit".to_owned(), "".into()),
            ]
        );
        go(&mut h.cx, &format!("/projects/default/jobs/{hil}"));
        // Submitting from the box puts the jobs in its place.
        emit(
            &mut h.cx,
            GraphEvent::GroupAction {
                group: gate_box,
                action: 0,
                at: Default::default(),
            },
        );
        h.wait("the submission's jobs in the graph", |cx| {
            on_page(&root, cx, &mut |p, cx| {
                let family = p.family().read(cx).family();
                p.gate_form(cx).is_none() && family.is_some_and(|f| f.children(hil).count() == 2)
            })
        });
        let children: Vec<JobId> = h
            .block(project.jobs().list(
                &metor_ci_types::api::JobFilter {
                    parent: Some(hil),
                    ..Default::default()
                },
                &Default::default(),
            ))
            .unwrap()
            .items
            .iter()
            .map(|j| j.id)
            .collect();
        let mut children = children;
        children.sort();
        for id in children {
            finish(h, id);
        }
        finish(h, release);

        let submitted = in_box(&mut h.cx);
        assert!(submitted.collapsed && !submitted.editable);

        // The run is over. The deploy is offered from it, and its side panel asks for the rest.
        go(&mut h.cx, "/projects/default/specs/pipeline/runs/1");
        h.wait("the deploy offered", |cx| {
            on_page(&root, cx, &mut |p, cx| {
                p.shows_run() && p.open_gates(cx).iter().map(|g| g.id).eq([deploy])
            })
        });
        go(&mut h.cx, &format!("/projects/default/jobs/{deploy}"));
        h.wait("the deploy's form", |cx| {
            on_page(&root, cx, &mut |p, cx| p.gate_form(cx).is_some())
        });
        assert_eq!(side(&mut h.cx), Some(Side::Gate(deploy)));
        emit(&mut h.cx, GraphEvent::Selected(None));
        assert_eq!(side(&mut h.cx), None);
        emit(
            &mut h.cx,
            GraphEvent::GroupAction {
                group: crate::views::job::family::box_id(deploy),
                action: 0,
                at: Default::default(),
            },
        );
        assert_eq!(side(&mut h.cx), Some(Side::Gate(deploy)), "it asks first");
        let form =
            h.cx.read(|cx| family.read(cx).gate(deploy).unwrap().form.clone());
        h.cx.update(|cx| {
            form.update(cx, |d, cx| {
                d.run(cx);
                assert_eq!(
                    d.problems(cx).len(),
                    1,
                    "a choice without a default is required"
                );
                d.pick("env", "prod", cx);
                d.run(cx);
            })
        });
        h.wait("the deploy's page", |cx| {
            on_page(&root, cx, &mut |p, cx| {
                p.id() == Some(deploy)
                    && p.family()
                        .read(cx)
                        .family()
                        .is_some_and(|f| f.children(deploy).any(|j| j.name == "deploy prod"))
            })
        });
    })
    .await;
}

/// A bench picks which other settings a flash needs (D300).
const FORMS: &str = r#"
def flash_form(v):
    fields = {"bench": choice(["a", "b"], default = "a")}
    if v.bench == "a":
        fields["voltage"] = number(3.3, max = 5)
    else:
        fields["slot"] = choice(["left", "right"])
    return fields

def flash(v = form(flash_form)):
    return job("flash %s %s" % (v.bench, v.voltage if v.bench == "a" else v.slot),
               [task("t", "true")])

def main(v = form(flash_form)):
    return flash(v)

def hil(plan = stages([block("Flash", flash)])):
    return plan.jobs()
"#;

/// A form asks the server for its fields as the values change: in the Run dialog and in each
/// stage of a plan. A field that goes away keeps its value for when it comes back, and only the
/// fields that show are sent.
#[sqlx::test]
async fn fields_follow_from_what_is_chosen(pool: PgPool) {
    use crate::views::form::InputForm;
    use crate::views::run_form::RunForm;
    use gpui::{AppContext, Entity};
    use serde_json::{Value, json};

    fn values(form: &Entity<InputForm>, cx: &gpui::App) -> Value {
        Value::Object(form.read(cx).values(cx))
    }

    Harness::run(pool, None, |h| {
        let project = h.client.project("default");
        let flash = h
            .block(
                project
                    .job_specs()
                    .create(&metor_ci_types::api::CreateJobSpec {
                        name: "flash".into(),
                        description: None,
                        program: FORMS.into(),
                    }),
            )
            .expect("create spec");
        assert!(flash.spec.dynamic);
        let gate = CreateJob {
            tasks: Vec::new(),
            gate: Some(metor_ci_types::api::CreateGate {
                program: FORMS.into(),
                entry: "hil".into(),
                values: Default::default(),
                optional: false,
                timeout_secs: None,
            }),
            ..spec("HIL", &[], None)
        };
        let gate = h.block(project.jobs().create(&gate)).expect("create gate");
        let _root = h.open();
        h.wait("the session", |cx| {
            cx.read(|cx| crate::session::session(cx).client().is_some())
        });

        let dialog =
            h.cx.update(|cx| cx.new(|cx| RunForm::for_spec(flash.clone(), cx)));
        let form = h.cx.read(|cx| dialog.read(cx).form().clone());
        let settled = |form: &Entity<InputForm>, cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.read(|cx| !form.read(cx).is_waiting())
        };
        h.wait("the first fields", |cx| settled(&form, cx));
        h.cx.read(|cx| assert_eq!(values(&form, cx), json!({"bench": "a", "voltage": "3.3"})));
        h.cx.update(|cx| {
            form.update(cx, |f, cx| {
                f.set_text("voltage", "4", cx);
                f.pick("bench", "b", cx);
                assert!(!f.passes(cx), "other fields may follow");
            })
        });
        h.wait("bench b's fields", |cx| settled(&form, cx));
        h.cx.update(|cx| {
            assert_eq!(values(&form, cx), json!({"bench": "b"}));
            form.update(cx, |f, cx| {
                assert_eq!(f.submit(cx), None);
                assert_eq!(f.problems(), [("slot".into(), "is required".into())]);
                f.pick("slot", "left", cx);
                f.pick("bench", "a", cx);
            })
        });
        h.wait("bench a's fields again", |cx| settled(&form, cx));
        h.cx.read(|cx| {
            assert_eq!(
                values(&form, cx),
                json!({"bench": "a", "voltage": "4"}),
                "what was typed is still there"
            )
        });
        // Running while the server is asked waits for its reply.
        let runtime = h.runtime.clone();
        h.cx.update(|cx| dialog.update(cx, |d, cx| d.set_text("voltage", "4.5", cx)));
        h.cx.update(|cx| {
            assert!(form.read(cx).is_waiting());
            dialog.update(cx, |d, cx| d.run(cx))
        });
        h.wait("the run", |cx| {
            settled(&form, cx);
            let runs = runtime
                .block_on(project.job_specs().runs(flash.id, &Default::default()))
                .unwrap()
                .items;
            runs.len() == 1 && runs[0].args["voltage"] == 4.5
        });

        // Each stage of a plan asks for its own settings.
        let dialog = h.cx.update(|cx| {
            let asks = gate.spec.gate.clone().unwrap();
            cx.new(|cx| RunForm::for_gate(&gate, &asks, cx))
        });
        let form = h.cx.read(|cx| dialog.read(cx).form().clone());
        let list =
            h.cx.read(|cx| form.read(cx).stages("plan").cloned())
                .expect("the stage list");
        h.cx.update(|cx| {
            list.update(cx, |l, cx| {
                l.add_block("Flash", cx);
                assert!(l.plan().stages.is_empty(), "the server is asked first");
            })
        });
        h.wait("the first stage, which needs nothing filled in", |cx| {
            settled(&form, cx) && cx.read(|cx| list.read(cx).plan().stages.len() == 1)
        });
        h.cx.update(|cx| list.update(cx, |l, cx| l.add_block("Flash", cx)));
        h.wait("the second stage", |cx| {
            settled(&form, cx) && cx.read(|cx| list.read(cx).plan().stages.len() == 2)
        });
        h.wait("the stages' settings", |cx| settled(&form, cx));
        let open = h.cx.read(|cx| list.read(cx).settings().cloned().unwrap());
        h.cx.update(|cx| {
            assert_eq!(values(&open, cx), json!({"bench": "a", "voltage": "3.3"}));
            open.update(cx, |f, cx| {
                f.set_text("voltage", "9", cx);
            })
        });
        h.wait("the voltage to be checked", |cx| settled(&form, cx));
        h.cx.update(|cx| {
            assert!(!form.read(cx).passes(cx));
            open.update(cx, |f, cx| f.pick("bench", "b", cx))
        });
        h.wait("bench b's settings", |cx| settled(&form, cx));
        h.cx.update(|cx| {
            let plan = list.read(cx).plan();
            assert_eq!(
                Value::Object(plan.stages[1].args.clone()),
                json!({"bench": "b"}),
                "the voltage went with its field"
            );
            assert!(!form.read(cx).passes(cx), "the slot is required");
            open.update(cx, |f, cx| f.pick("slot", "right", cx))
        });
        h.wait("the preview", |cx| {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.read(|cx| match dialog.read(cx).preview().read(cx).shown() {
                Some(Ok(p)) => p
                    .jobs
                    .iter()
                    .map(|j| j.name.as_str())
                    .eq(["flash a 3.3", "flash b right"]),
                _ => false,
            })
        });
    })
    .await;
}

/// Home lists what waits for a submission first, and leaves out optional gates nobody submitted.
#[sqlx::test]
async fn home_puts_waiting_gates_first(pool: PgPool) {
    Harness::run(pool, None, |h| {
        let gate = |name: &str, parent: Option<JobId>, optional: bool| CreateJob {
            tasks: Vec::new(),
            gate: Some(metor_ci_types::api::CreateGate {
                program: "def main():\n    return []".into(),
                entry: "main".into(),
                values: Default::default(),
                optional,
                timeout_secs: None,
            }),
            ..spec(name, &[], parent)
        };
        let root = h.open();
        let script = h.create_job("script");
        h.create(gate("Approve", Some(script), false));
        h.create(gate("Deploy", None, true));
        h.create_job("newer");
        go(&mut h.cx, "/projects/default");
        h.wait("home's rows", |cx| {
            root.update(cx, |root, _, cx| {
                let Some(home) = root.home_page() else {
                    return false;
                };
                let list = home.read(cx).list().read(cx);
                let rows: Vec<String> = list
                    .delegate()
                    .items()
                    .iter()
                    .map(|i| i.row.title.to_string())
                    .collect();
                rows == ["Approve", "newer", "script"]
            })
            .unwrap_or(false)
        });
    })
    .await;
}
