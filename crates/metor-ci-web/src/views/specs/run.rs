//! A spec run's page: its arguments, trigger and state, its jobs as one graph, and the
//! re-run buttons.

use gpui::{
    Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::api::{JobFilter, JobSpecFilter, Ref, RunnerFilter};
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRun};
use metor_ci_types::{Job, JobId, Object, Runner};
use metor_gpui::{List, ListRow, Modal, StateTone, theme};

use crate::actions;
use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Store, Stores};
use crate::tone::Tone;
use crate::views::common::{
    TimeStyle, arg_pills, button, error_message, message, muted, primary_button, selector,
    tone_pill,
};
use crate::views::items::{Item, Items, Line};
use crate::views::job::family::{FamilyEvent, FamilyGraph};
use crate::views::job::graph::task_order;
use crate::views::jobs::rows::JobLabels;

/// The page's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Graph,
    Jobs,
}

/// What the page holds once the run has loaded.
struct Loaded {
    run: SpecRun,
    jobs: Entity<Store<Job>>,
    graph: Entity<FamilyGraph>,
}

/// One spec run's page.
pub struct RunPage {
    name: String,
    number: u64,
    tab: Tab,
    loaded: Option<Loaded>,
    error: Option<SharedString>,
    specs: Entity<Store<JobSpec>>,
    runners: Entity<Store<Runner>>,
    list: Entity<List<Items>>,
    /// The sum of the run's job versions at the last fetch.
    job_versions: i64,
    confirm_cancel: bool,
    _subscriptions: Vec<Subscription>,
}

impl RunPage {
    pub fn new(name: String, number: u64, cx: &mut Context<Self>) -> Self {
        let specs = Stores::open(
            Scope::All(JobSpecFilter {
                project: crate::project::here(cx).id(),
                ..JobSpecFilter::default()
            }),
            cx,
        );
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let list = cx.new(|cx| List::new(Items::new("This run made no jobs."), cx));
        let subscriptions = vec![
            cx.observe(&specs, |this, _, cx| this.sync(cx)),
            cx.observe(&runners, |this, _, cx| this.sync(cx)),
        ];
        let mut page = Self {
            name,
            number,
            tab: Tab::Graph,
            loaded: None,
            error: None,
            specs,
            runners,
            list,
            job_versions: 0,
            confirm_cancel: false,
            _subscriptions: subscriptions,
        };
        page.load(cx);
        page
    }

    /// Whether this page shows run `number` of `name`.
    pub fn is(&self, name: &str, number: u64) -> bool {
        self.name == name && self.number == number
    }

    /// The run, once loaded.
    pub fn run(&self) -> Option<&SpecRun> {
        self.loaded.as_ref().map(|l| &l.run)
    }

    /// The jobs list's rows.
    pub fn list(&self) -> &Entity<List<Items>> {
        &self.list
    }

    /// Fetches the run again, keeping its graph and jobs.
    fn refetch(&mut self, cx: &mut Context<Self>) {
        let Some(client) = crate::project::here(cx).api(cx) else {
            return;
        };
        let (name, number) = (self.name.clone(), self.number);
        cx.spawn(async move |this, cx| {
            let result = client
                .job_specs()
                .spec_run(Ref::<JobSpec>::parse(&name), number)
                .await;
            this.update(cx, |this, cx| {
                if let (Ok(run), Some(loaded)) = (result, &mut this.loaded) {
                    loaded.run = run;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(client) = crate::project::here(cx).api(cx) else {
            return;
        };
        let (name, number) = (self.name.clone(), self.number);
        cx.spawn(async move |this, cx| {
            let result = client
                .job_specs()
                .spec_run(Ref::<JobSpec>::parse(&name), number)
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(run) => this.loaded(run, cx),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn loaded(&mut self, run: SpecRun, cx: &mut Context<Self>) {
        let jobs = Stores::open(
            Scope::All(JobFilter {
                spec: Some(run.spec),
                spec_run: Some(run.number),
                ..JobFilter::default()
            }),
            cx,
        );
        let graph = cx.new(|cx| FamilyGraph::for_run(run.spec, run.number, cx));
        self._subscriptions
            .push(cx.observe(&jobs, |this, _, cx| this.sync(cx)));
        self._subscriptions
            .push(cx.subscribe(&graph, |_, _, event: &FamilyEvent, cx| {
                let route = match event {
                    FamilyEvent::TaskClicked(job, task) => {
                        JobRoute::new(*job).with_open(Some(task.clone()))
                    }
                    FamilyEvent::JobClicked(job) => JobRoute::new(*job),
                };
                navigate(Route::Job(route), cx);
            }));
        self.loaded = Some(Loaded { run, jobs, graph });
        self.sync(cx);
    }

    /// The run's top-level jobs: those whose parent isn't in the run.
    fn top_level(&self, cx: &gpui::App) -> Vec<Object<Job>> {
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        let store = loaded.jobs.read(cx);
        let ids: std::collections::HashSet<JobId> = store.items.iter().map(|j| j.id).collect();
        let mut top: Vec<Object<Job>> = store
            .items
            .iter()
            .filter(|j| j.spec.parent.is_none_or(|p| !ids.contains(&p)))
            .cloned()
            .collect();
        top.sort_by_key(|j| j.id);
        top
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        // Refetch the run when its jobs change, which they do when one merges into the run's
        // metadata (plan 16 §8).
        let version: i64 = self
            .loaded
            .as_ref()
            .map_or(0, |l| l.jobs.read(cx).items.iter().map(|j| j.version).sum());
        if self.loaded.is_some() && std::mem::replace(&mut self.job_versions, version) != version {
            self.refetch(cx);
        }
        let labels = JobLabels::new(self.runners.read(cx), self.specs.read(cx), cx);
        let items: Vec<Item> = self
            .top_level(cx)
            .iter()
            .map(|job| Item {
                target: Some(crate::views::menus::Target::job(job)),
                within: None,
                key: format!("job-{}", job.id).into(),
                route: Route::Job(JobRoute::new(job.id)),
                lines: task_order(&job.spec)
                    .into_iter()
                    .map(|ix| {
                        let task = &job.spec.tasks[ix];
                        Line::new(task.display_name().to_owned())
                            .with_tone(task.state.kind().tone())
                            .with_route(Route::Job(
                                JobRoute::new(job.id).with_task(Some(task.id.clone())),
                            ))
                    })
                    .collect(),
                row: ListRow {
                    badge: None,
                    ..labels.row(job)
                },
            })
            .collect();
        self.list.update(cx, |list, cx| {
            list.delegate_mut().set_items(items);
            cx.notify();
        });
        cx.notify();
    }

    /// The worst state among the top-level jobs, as Home shows the run.
    fn state(&self, cx: &gpui::App) -> Option<(StateTone, &'static str)> {
        let top = self.top_level(cx);
        top.iter()
            .map(|j| j.spec.state.kind())
            .min_by_key(|&k| crate::views::home::severity(k.tone()))
            .map(|k| (k.tone(), k.label()))
    }

    fn rerun(&mut self, latest: bool, cx: &mut Context<Self>) {
        let Some(run) = self.run() else {
            return;
        };
        let task = actions::rerun_spec(run.spec, run.number, latest, true, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(e);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Whether any job of the run is unfinished, so Cancel has something to do.
    fn active(&self, cx: &gpui::App) -> bool {
        self.loaded.as_ref().is_some_and(|l| {
            l.jobs
                .read(cx)
                .items
                .iter()
                .any(|j| !j.spec.state.is_terminal())
        })
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.confirm_cancel = false;
        let Some(run) = self.run() else {
            return;
        };
        let task = actions::cancel_run(run.spec, run.number, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Couldn't cancel: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn header(&self, run: &SpecRun, cx: &mut Context<Self>) -> gpui::Div {
        use crate::views::job::header::{field_row, labelled, stamp};
        use crate::views::metadata::{Level, card};

        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let trigger = match &run.trigger {
            RunTrigger::Manual => "manual".to_string(),
            RunTrigger::Webhook { delivery_id, .. } => format!("webhook delivery {delivery_id}"),
            RunTrigger::Job { job_id } => format!("job #{job_id}"),
        };
        let state = self.state(cx);
        let mut fields = vec![
            labelled("revision", div().child(run.revision.to_string()), cx),
            labelled("trigger", div().child(trigger), cx),
        ];
        if let Some(by) = &run.created_by {
            fields.push(labelled("by", div().child(by.label()), cx));
        }
        fields.push(labelled(
            "created",
            stamp("run-created", run.created_at, &time, now),
            cx,
        ));
        let tops = self.top_level(cx);
        if tops.iter().any(|j| j.spec.subtree.is_some()) {
            let counts = tops.iter().filter_map(|j| j.spec.subtree).sum();
            fields.extend(
                crate::views::common::progress(&counts, 96.0, cx).map(|b| b.into_any_element()),
            );
        }
        if let Some(n) = run.rerun_of {
            fields.push(labelled(
                "re-run of",
                crate::views::common::link(
                    "run-rerun-of",
                    format!("#{n}"),
                    Route::SpecRun(self.name.clone(), n),
                    cx,
                ),
                cx,
            ));
        }
        let spec_meta = self
            .specs
            .read(cx)
            .items
            .iter()
            .find(|s| s.id == run.spec)
            .map(|s| s.spec.metadata.clone());
        let mut levels = vec![Level::own(&run.metadata)];
        levels.extend(spec_meta.as_ref().map(|m| Level::from("spec", m)));
        levels.extend(
            crate::project::here(cx)
                .metadata()
                .map(|m| Level::from("project", m)),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .text_color(theme.text_primary)
                            .child(format!("{} #{}", self.name, run.number)),
                    )
                    .children(state.map(|(tone, label)| tone_pill(tone, label, cx)))
                    .child(div().flex_1())
                    .when(self.active(cx), |row| {
                        row.child(button("run-cancel", "Cancel", cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.confirm_cancel = true;
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        button("run-rerun", "Re-run", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.rerun(false, cx))),
                    )
                    .child(
                        primary_button("run-rerun-latest", "Re-run with latest", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.rerun(true, cx))),
                    ),
            )
            .child(field_row(fields, cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().text_color(muted(cx)).child("args"))
                    .child(arg_pills(&run.args, cx)),
            )
            .children(card("run-meta", &levels, cx))
    }
}

impl Render for RunPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = div().size_full().flex().flex_col();
        if let Some(error) = self.error.clone() {
            page = page.child(error_message(error, cx));
        }
        let Some(loaded) = &self.loaded else {
            return page.when(self.error.is_none(), |p| p.child(message("Loading…", cx)));
        };
        let (run, graph) = (loaded.run.clone(), loaded.graph.clone());
        let body = match self.tab {
            Tab::Graph => graph.into_any_element(),
            Tab::Jobs => self.list.clone().into_any_element(),
        };
        let theme = theme(cx);
        let tabs = selector(
            "run-tab",
            &[("Graph", Tab::Graph), ("Jobs", Tab::Jobs)],
            self.tab,
            {
                let page = cx.entity().downgrade();
                move |tab, cx| {
                    if let Some(page) = page.upgrade() {
                        page.update(cx, |page, cx| {
                            page.tab = tab;
                            cx.notify();
                        });
                    }
                }
            },
            cx,
        );
        page.child(self.header(&run, cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .px(px(16.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .child(tabs),
            )
            .child(div().flex_1().min_h_0().child(body))
            .when(self.confirm_cancel, |page| {
                page.relative().child(Modal::confirm(
                    format!("Cancel {} #{}?", self.name, run.number),
                    "Every unfinished job of the run is cancelled, with its child jobs, and its \
                     entries still waiting in queues are removed.",
                    "Cancel run",
                    StateTone::Failure,
                    cx.listener(|this, _, _, cx| this.cancel(cx)),
                    cx.listener(|this, _, _, cx| {
                        this.confirm_cancel = false;
                        cx.notify();
                    }),
                ))
            })
    }
}
