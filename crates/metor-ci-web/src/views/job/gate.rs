//! A gate on the job page (plan 26 §8): its form while it waits, who submitted it and with what
//! after, and the buttons that submit the gates around another subject.

use gpui::{
    AnyElement, App, AppContext, Context, Div, Entity, IntoElement, SharedString, div, prelude::*,
    px,
};
use metor_ci_types::gate::{Gate, Submission};
use metor_ci_types::plan::Plan;
use metor_ci_types::{Job, JobId, JobStateKind, Object};
use metor_gpui::graph::{EdgeStyle, GraphEdge, GraphModel, GraphNode, GraphView};
use metor_gpui::theme;
use serde_json::{Map, Value};

use crate::app::{History, navigate_with};
use crate::route::{JobTab, Route};
use crate::session::session;
use crate::views::common::{
    CARD_RADIUS, TimeStyle, arg_pairs, button, field, message, muted, primary_button,
};
use crate::views::job::JobPage;
use crate::views::specs::run_dialog::{RunDialog, RunEvent};

/// Height of a submitted plan's graph.
const PLAN_HEIGHT: f32 = 260.0;

/// A stage's settings on one line, without their names. `None` if it has none.
pub fn settings_line(args: &Map<String, Value>) -> Option<SharedString> {
    let values: Vec<String> = arg_pairs(args)
        .into_iter()
        .map(|(_, v)| v.to_string())
        .collect();
    (!values.is_empty()).then(|| values.join(" · ").into())
}

/// A plan as a graph: a node per stage, named by its block, with its settings beside.
pub fn plan_model(plan: &Plan) -> GraphModel {
    let index = |id: &str| plan.stages.iter().position(|s| s.id == id);
    let nodes = plan
        .stages
        .iter()
        .enumerate()
        .map(|(i, s)| GraphNode {
            detail: settings_line(&s.args),
            ..GraphNode::new(i as u64, s.block.clone())
        })
        .collect();
    let edges = plan
        .stages
        .iter()
        .enumerate()
        .flat_map(|(to, s)| {
            s.after.iter().filter_map(move |a| {
                Some(GraphEdge {
                    from: index(a)? as u64,
                    to: to as u64,
                    style: EdgeStyle::Solid,
                })
            })
        })
        .collect();
    GraphModel {
        nodes,
        edges,
        ..GraphModel::default()
    }
}

/// What the Gate tab holds for one gate.
pub(super) struct GateView {
    pub job: JobId,
    /// The form, while the gate is open.
    pub form: Option<Entity<RunDialog>>,
    /// Each plan of the submission, by input.
    plans: Vec<(String, Entity<GraphView>)>,
    submitted: bool,
}

impl GateView {
    fn new(job: &Object<Job>, gate: &Gate, cx: &mut Context<JobPage>) -> Self {
        let open = job.spec.state.kind() == JobStateKind::AwaitingInput;
        let form = open.then(|| cx.new(|cx| RunDialog::for_gate(job, gate, true, cx)));
        let plans = gate
            .submission
            .iter()
            .flat_map(plans)
            .map(|(name, plan)| {
                let graph = cx.new(|cx| GraphView::new(plan_model(&plan), cx));
                (name, graph)
            })
            .collect();
        Self {
            job: job.id,
            form,
            plans,
            submitted: gate.submission.is_some(),
        }
    }

    /// Whether this still shows `job` as it is now, so a form being filled in is kept.
    fn fits(&self, job: &Object<Job>, gate: &Gate) -> bool {
        let open = job.spec.state.kind() == JobStateKind::AwaitingInput;
        self.job == job.id
            && self.form.is_some() == open
            && self.submitted == gate.submission.is_some()
    }
}

/// The plans in `submission`, by input.
///
/// Only a stages input's value is an object, so they are told by that. A form may have asked for
/// inputs that the gate doesn't list (D300).
fn plans(submission: &Submission) -> Vec<(String, Plan)> {
    submission
        .args
        .iter()
        .filter_map(|(name, v)| Some((name.clone(), serde_json::from_value(v.clone()).ok()?)))
        .collect()
}

impl JobPage {
    /// Keeps the Gate tab in step with the subject. Landing on an open gate's graph goes to its
    /// form instead, once.
    pub(super) fn sync_gate(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        let Some(gate) = &job.spec.gate else {
            self.gate = None;
            return;
        };
        if self.gate.as_ref().is_none_or(|g| !g.fits(job, gate)) {
            self.gate = Some(GateView::new(job, gate, cx));
        }
        if std::mem::replace(&mut self.landed, true) {
            return;
        }
        let open = job.spec.state.kind() == JobStateKind::AwaitingInput;
        if let Some(route) = self.route().filter(|r| open && r.tab == JobTab::Graph) {
            let route = route.clone().with_tab(JobTab::Tasks);
            navigate_with(Route::Job(route), History::Replace, cx);
        }
    }

    /// The subject gate's form, while it is open.
    pub fn gate_form(&self) -> Option<&Entity<RunDialog>> {
        self.gate.as_ref()?.form.as_ref()
    }

    /// The gates to submit from the subject: all those open in a run, or those that wait on
    /// or were made by a job.
    pub fn open_gates(&self, cx: &App) -> Vec<Object<Job>> {
        let Some(family) = self.family.read(cx).family() else {
            return Vec::new();
        };
        family
            .open_gates()
            .into_iter()
            .filter(|g| match self.id() {
                Some(id) => g.spec.parent == Some(id) || g.spec.depends_on.contains(&id),
                None => true,
            })
            .cloned()
            .collect()
    }

    /// Opens the form of `gate` as a dialog over the page.
    pub fn open_gate(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        let Some(gate) = &job.spec.gate else {
            return;
        };
        let dialog = cx.new(|cx| RunDialog::for_gate(job, gate, false, cx));
        self.run_dialog_sub = Some(cx.subscribe(&dialog, |this, _, _: &RunEvent, cx| {
            this.run_dialog = None;
            this.run_dialog_sub = None;
            cx.notify();
        }));
        self.run_dialog = Some(dialog);
        cx.notify();
    }

    /// The header's buttons for [`open_gates`](Self::open_gates). The ones a run waits for
    /// stand out.
    pub(super) fn gate_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.open_gates(cx)
            .into_iter()
            .map(|gate| {
                let id = ("gate", gate.id.0 as usize);
                let name = gate.name.clone();
                let button = if gate.spec.is_optional_gate() {
                    button(id, name, cx)
                } else {
                    primary_button(id, name, cx)
                };
                button
                    .on_click(cx.listener(move |this, _, _, cx| this.open_gate(&gate, cx)))
                    .into_any_element()
            })
            .collect()
    }

    /// The Gate tab.
    pub(super) fn render_gate(&self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(job), Some(view)) = (self.job(cx).cloned(), &self.gate) else {
            return message("Loading…", cx).into_any_element();
        };
        if let Some(form) = &view.form {
            return form.clone().into_any_element();
        }
        let Some(gate) = &job.spec.gate else {
            return div().into_any_element();
        };
        let Some(submission) = &gate.submission else {
            let note = match job.spec.state.kind() {
                JobStateKind::Blocked => "It opens once the jobs it depends on succeed.",
                JobStateKind::Skipped => {
                    "A job it depends on didn't succeed, so it was never asked."
                }
                _ => "It was cancelled before anyone submitted it.",
            };
            return message(note, cx).size_full().into_any_element();
        };
        self.render_submission(gate, submission, view, cx)
    }

    /// Who submitted, when, and with what. A plan is drawn as a graph.
    fn render_submission(
        &self,
        gate: &Gate,
        submission: &Submission,
        view: &GateView,
        cx: &App,
    ) -> AnyElement {
        let theme = theme(cx);
        let time = TimeStyle::from_settings(cx);
        let at = time.format(submission.submitted_at, session(cx).now());
        let plain: Map<_, _> = submission
            .args
            .iter()
            .filter(|(name, _)| !view.plans.iter().any(|(plan, _)| plan == *name))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let graphs = view.plans.iter().map(|(name, graph)| -> Div {
            let empty = graph.read(cx).model().nodes.is_empty();
            let shown = if empty {
                div().text_color(muted(cx)).child("No stages.")
            } else {
                div()
                    .h(px(PLAN_HEIGHT))
                    .rounded(px(CARD_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .overflow_hidden()
                    .child(graph.clone())
            };
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_color(muted(cx)).child(name.clone()))
                .child(shown)
        });
        let approved = if gate.inputs.is_empty() {
            "Approved"
        } else {
            "Submitted"
        };
        div()
            .id("gate-submission")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .px(px(16.0))
            .py(px(14.0))
            .child(div().text_color(theme.text_primary).child(format!(
                "{approved} by {}, {at}",
                submission.submitted_by.label()
            )))
            .children(
                arg_pairs(&plain)
                    .into_iter()
                    .map(|(name, value)| field(name, div().child(value), cx)),
            )
            .children(graphs)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_draws_a_node_per_stage() {
        let plan: Plan = serde_json::from_value(serde_json::json!({"stages": [
            {"id": "a", "block": "Flash", "args": {"bench": "bench-a", "n": 2}},
            {"id": "b", "block": "Soak", "after": ["a", "gone"]},
        ]}))
        .unwrap();
        let model = plan_model(&plan);
        assert_eq!(model.nodes[0].detail.as_deref(), Some("bench-a · 2"));
        assert_eq!(model.nodes[1].detail, None);
        let edges: Vec<_> = model.edges.iter().map(|e| (e.from, e.to)).collect();
        assert_eq!(edges, [(0, 1)]);
    }
}
