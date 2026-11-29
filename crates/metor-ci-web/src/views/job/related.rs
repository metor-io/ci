//! The Related tab (D73): the job's neighbourhood as a graph or a Gantt chart.
//!
//! The anchor, its dependents and its children are watched live. Jobs further out are as of the
//! last fetch; refresh or reopening the tab fetches again, since watching every node would need
//! a socket per job.

use gpui::{
    Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::JobFilter;
use metor_ci_types::{Job, JobId};
use metor_gpui::gantt::{Gantt, GanttBar, GanttEvent, GanttLane, GanttModel};
use metor_gpui::graph::{EdgeStyle, GraphEdge, GraphEvent, GraphModel, GraphNode, GraphView};
use metor_gpui::{StateTone, theme};
use smallvec::SmallVec;

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::related::{Link, Neighbourhood};
use crate::store::{Scope, Store, Stores};
use crate::tone::Tone;
use crate::topo;
use crate::views::common::{button, error_message, message, muted};
use crate::views::job::graph::micros;

/// The neighbourhood as a graph: solid dependency edges, dashed parent edges.
pub fn graph_model(n: &Neighbourhood) -> GraphModel {
    GraphModel {
        groups: Vec::new(),
        nodes: n
            .jobs
            .values()
            .map(|job| GraphNode {
                state: Some(job.spec.state.kind().tone()),
                detail: Some(job.name.clone().into()),
                ..GraphNode::new(job.id.0 as u64, format!("#{}", job.id))
            })
            .collect(),
        edges: n
            .links()
            .into_iter()
            .map(|(from, to, link)| GraphEdge {
                from: from.0 as u64,
                to: to.0 as u64,
                style: match link {
                    Link::DependsOn => EdgeStyle::Solid,
                    Link::Parent => EdgeStyle::Dashed,
                },
            })
            .collect(),
    }
}

/// One lane per job in topological order (dependencies and parents first): the run from
/// `started_at` to `finished_at` (D78), after a faint queued bar from `created_at`.
pub fn gantt_model(n: &Neighbourhood) -> GanttModel {
    let jobs: Vec<&metor_ci_types::Object<Job>> = n.jobs.values().collect();
    let nodes: Vec<(JobId, Vec<JobId>)> = jobs
        .iter()
        .map(|j| {
            let mut deps = j.spec.depends_on.clone();
            deps.extend(j.spec.parent);
            (j.id, deps)
        })
        .collect();
    let lanes = topo::order(&nodes)
        .into_iter()
        .map(|i| {
            let job = jobs[i];
            let state = &job.spec.state;
            let mut bars: SmallVec<[GanttBar; 1]> = SmallVec::new();
            let created = micros(job.created_at);
            let queued_end = match state.started_at() {
                Some(started) => Some(micros(started)),
                None if !state.is_terminal() => None,
                None => state.finished_at().map(micros),
            };
            if queued_end != Some(created) {
                bars.push(GanttBar {
                    start: created,
                    end: queued_end,
                    tone: StateTone::Queued,
                    faint: true,
                });
            }
            if let Some(started) = state.started_at() {
                bars.push(GanttBar {
                    start: micros(started),
                    end: state.finished_at().map(micros),
                    tone: state.kind().tone(),
                    faint: false,
                });
            }
            GanttLane {
                id: job.id.0 as u64,
                label: format!("#{} {}", job.id, job.name).into(),
                bars,
            }
        })
        .collect();
    let links = n
        .links()
        .into_iter()
        .filter(|(_, _, link)| *link == Link::DependsOn)
        .map(|(from, to, _)| (from.0 as u64, to.0 as u64))
        .collect();
    GanttModel { lanes, links }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Graph,
    Gantt,
}

/// The neighbourhood of one job.
pub struct RelatedView {
    anchor: JobId,
    hops: u8,
    mode: Mode,
    data: Option<Neighbourhood>,
    error: Option<SharedString>,
    graph: Option<Entity<GraphView>>,
    gantt: Option<Entity<Gantt>>,
    /// The anchor, its dependents and its children, kept live.
    watches: Vec<Entity<Store<Job>>>,
    _subscriptions: Vec<Subscription>,
    _fetch: Task<()>,
}

impl RelatedView {
    pub fn new(anchor: JobId, cx: &mut Context<Self>) -> Self {
        let watches = vec![
            Stores::open(Scope::One(anchor), cx),
            Stores::open(
                Scope::All(JobFilter {
                    depends_on: Some(anchor),
                    ..Default::default()
                }),
                cx,
            ),
            Stores::open(
                Scope::All(JobFilter {
                    parent: Some(anchor),
                    ..Default::default()
                }),
                cx,
            ),
        ];
        let subscriptions = watches
            .iter()
            .map(|store| cx.observe(store, |this, store, cx| this.merge(&store, cx)))
            .collect();
        let mut view = Self {
            anchor,
            hops: 2,
            mode: Mode::Graph,
            data: None,
            error: None,
            graph: None,
            gantt: None,
            watches,
            _subscriptions: subscriptions,
            _fetch: Task::ready(()),
        };
        view.refresh(cx);
        view
    }

    /// Fetches the neighbourhood again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let (anchor, hops) = (self.anchor, self.hops);
        self.error = None;
        self._fetch = cx.spawn(async move |this, cx| {
            let result = Neighbourhood::fetch(&client, anchor, hops).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(data) => {
                        this.data = Some(data);
                        let watched: Vec<_> = this.watches.clone();
                        for store in watched {
                            this.merge(&store, cx);
                        }
                        this.rebuild(cx);
                    }
                    Err(e) => this.error = Some(e.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn merge(&mut self, store: &Entity<Store<Job>>, cx: &mut Context<Self>) {
        let Some(data) = &mut self.data else {
            return;
        };
        data.merge(store.read(cx).items.iter().cloned());
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(data) = &self.data else {
            return;
        };
        let anchor = self.anchor.0 as u64;
        let graph_model = graph_model(data);
        let gantt_model = gantt_model(data);
        match &self.graph {
            Some(graph) => graph.update(cx, |g, cx| g.set_model(graph_model, cx)),
            None => {
                let graph = cx.new(|cx| {
                    let mut view = GraphView::new(graph_model, cx);
                    view.highlight(Some(anchor), cx);
                    view
                });
                let subscription = cx.subscribe(&graph, |_, _, event: &GraphEvent, cx| {
                    if let GraphEvent::NodeClicked(id) = event {
                        navigate(Route::Job(JobRoute::new(JobId(*id as i64))), cx);
                    }
                });
                self._subscriptions.push(subscription);
                self.graph = Some(graph);
            }
        }
        match &self.gantt {
            Some(gantt) => gantt.update(cx, |g, cx| g.set_model(gantt_model, cx)),
            None => {
                let gantt = cx.new(|cx| Gantt::new(gantt_model, cx));
                let subscription = cx.subscribe(&gantt, |_, _, event: &GanttEvent, cx| {
                    let GanttEvent::BarClicked(id) = event;
                    navigate(Route::Job(JobRoute::new(JobId(*id as i64))), cx);
                });
                self._subscriptions.push(subscription);
                self.gantt = Some(gantt);
            }
        }
        cx.notify();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let selected = |b: gpui::Stateful<gpui::Div>, on: bool| {
            if on { b.bg(theme.selection_bg) } else { b }
        };
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                selected(
                    button("related-graph", "Graph", cx),
                    self.mode == Mode::Graph,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Graph;
                    cx.notify();
                })),
            )
            .child(
                selected(
                    button("related-gantt", "Gantt", cx),
                    self.mode == Mode::Gantt,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Gantt;
                    cx.notify();
                })),
            )
            .child(div().w(px(16.0)))
            .child(div().text_color(muted(cx)).child("Hops"));
        for hops in 1..=4u8 {
            bar = bar.child(
                selected(
                    button(("hops", hops as usize), hops.to_string(), cx),
                    self.hops == hops,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.hops != hops {
                        this.hops = hops;
                        this.refresh(cx);
                    }
                })),
            );
        }
        let note = match &self.data {
            Some(data) if data.truncated => {
                format!(
                    "{} jobs · truncated at {}",
                    data.jobs.len(),
                    crate::store::related::MAX_JOBS
                )
            }
            Some(data) => format!("{} jobs", data.jobs.len()),
            None => String::new(),
        };
        bar.child(div().flex_1())
            .child(div().text_color(muted(cx)).child(note))
            .child(
                button("related-refresh", "Refresh", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }
}

impl Render for RelatedView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if let Some(error) = self.error.clone() {
            error_message(error, cx).into_any_element()
        } else {
            match (self.mode, &self.graph, &self.gantt) {
                (Mode::Graph, Some(graph), _) => graph.clone().into_any_element(),
                (Mode::Gantt, _, Some(gantt)) => gantt.clone().into_any_element(),
                _ => message("Loading…", cx).into_any_element(),
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use metor_ci_types::{JobState, Object, RunnerId};

    use super::*;

    fn job(id: i64, deps: &[i64], parent: Option<i64>, state: JobState) -> Object<Job> {
        Object {
            id: JobId(id),
            name: format!("j{id}"),
            version: 1,
            created_at: DateTime::from_timestamp(1000 + id, 0).unwrap(),
            updated_at: DateTime::default(),
            derived: Default::default(),
            spec: Job {
                tasks: vec![],
                state,
                depends_on: deps.iter().map(|d| JobId(*d)).collect(),
                parent: parent.map(JobId),
                queue: None,
                queue_entry: None,
                enqueued_at: None,
                trigger: None,
                created_by: None,
                runner_selector: Default::default(),
                allow_failure: false,
            },
        }
    }

    #[test]
    fn models_show_dependencies_solid_and_parents_dashed() {
        let mut n = Neighbourhood::default();
        let running = JobState::Running {
            runner_id: RunnerId(1),
            started_at: DateTime::from_timestamp(1100, 0).unwrap(),
        };
        n.merge([
            job(3, &[2], None, JobState::Pending),
            job(2, &[], Some(1), running),
            job(1, &[], None, JobState::Pending),
        ]);
        let graph = graph_model(&n);
        assert_eq!(graph.nodes.len(), 3);
        let styles: Vec<_> = graph
            .edges
            .iter()
            .map(|e| (e.from, e.to, e.style))
            .collect();
        assert!(styles.contains(&(1, 2, EdgeStyle::Dashed)));
        assert!(styles.contains(&(2, 3, EdgeStyle::Solid)));

        let gantt = gantt_model(&n);
        let order: Vec<u64> = gantt.lanes.iter().map(|l| l.id).collect();
        assert_eq!(order, [1, 2, 3]);
        // The running job: queued from creation to start, then an open bar.
        let running = &gantt.lanes[1].bars;
        assert_eq!(running.len(), 2);
        assert!(running[0].faint && running[1].end.is_none());
        // Pending jobs are queued until now.
        assert!(gantt.lanes[0].bars[0].end.is_none());
        assert_eq!(gantt.links, [(2, 3)]);
    }
}
