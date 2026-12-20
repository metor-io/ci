//! Gates on the job page (plan 26 §8, D301): an open one is edited in its box in the graph or its
//! row in the list, with the settings of what is selected in a side panel.

use gpui::{
    AnyElement, App, Context, Div, Entity, Focusable, IntoElement, KeyDownEvent, Pixels, Point,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::gate::{Gate, Submission};
use metor_ci_types::plan::Plan;
use metor_ci_types::{Job, JobId, Object};
use metor_gpui::graph::{
    EdgeStyle, GraphEdge, GraphGroup, GraphItem, GraphModel, GraphNode, GroupButton, GroupFooter,
};
use metor_gpui::{Icon, StateTone, theme};
use serde_json::{Map, Value};

use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobTab, Route};
use crate::session::session;
use crate::views::common::{TimeStyle, arg_pairs, button, field, muted, primary_button};
use crate::views::form::StageBuilder;
use crate::views::items::Line;
use crate::views::job::JobPage;
use crate::views::job::family::FamilyGraph;
use crate::views::run_form::RunForm;
use crate::views::side_panel::SidePanel;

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

/// The button that submits a gate, in its box's footer. The others are numbered after it, a pair
/// for each stages input.
const SUBMIT: u32 = 0;

/// What a button in a gate's box does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GateAction {
    Submit,
    /// Opens the menu of blocks of the nth stages input.
    Add(usize),
    /// Opens its menu of presets.
    Presets(usize),
}

impl From<u32> for GateAction {
    fn from(id: u32) -> Self {
        match (id, id.saturating_sub(1) as usize) {
            (SUBMIT, _) => Self::Submit,
            (_, n) if n.is_multiple_of(2) => Self::Add(n / 2),
            (_, n) => Self::Presets(n / 2),
        }
    }
}

impl From<GateAction> for u32 {
    fn from(action: GateAction) -> Self {
        match action {
            GateAction::Submit => SUBMIT,
            GateAction::Add(n) => 1 + 2 * n as u32,
            GateAction::Presets(n) => 2 + 2 * n as u32,
        }
    }
}

/// A gate that waits for someone to submit it, as its run's graph and list show it (D301).
pub struct OpenGate {
    pub form: Entity<RunForm>,
    pub(super) _subscription: Subscription,
}

impl OpenGate {
    /// The stage lists of its inputs.
    pub fn stages(&self, cx: &App) -> Vec<Entity<StageBuilder>> {
        let form = self.form.read(cx).form().read(cx);
        form.all_stages()
            .into_iter()
            .map(|(_, s)| s.clone())
            .collect()
    }

    /// Whether its side panel has something to fill in or read before it is submitted.
    pub fn has_panel(&self, cx: &App) -> bool {
        !self.form.read(cx).only_stages(cx)
    }

    /// Its button's label. One that opens the side panel first ends in an ellipsis.
    fn submit_label(&self, cx: &App) -> SharedString {
        let label = self.form.read(cx).label(cx);
        match self.has_panel(cx) && !label.ends_with('…') {
            true => format!("{label}…").into(),
            false => label.into(),
        }
    }

    /// Puts its stages and buttons in `group`, the box of its job. `node` gives the graph id of the
    /// nth stage of all its inputs.
    pub(super) fn fill(&self, group: &mut GraphGroup, node: impl Fn(usize) -> u64, cx: &App) {
        let mut footer = GroupFooter {
            note: self
                .form
                .read(cx)
                .why_not(cx)
                .map(|why| (StateTone::Failure, why)),
            end: vec![GroupButton {
                id: GateAction::Submit.into(),
                label: Some(self.submit_label(cx)),
                primary: true,
                ..GroupButton::default()
            }],
            ..GroupFooter::default()
        };
        let mut first = 0;
        for (n, stages) in self.stages(cx).iter().enumerate() {
            let stages = stages.read(cx);
            let model = stages.model();
            let count = model.nodes.len();
            let id = |local: u64| node(first + local as usize);
            group.nodes.extend(
                model
                    .nodes
                    .into_iter()
                    .map(|n| GraphNode { id: id(n.id), ..n }),
            );
            group
                .edges
                .extend(model.edges.into_iter().map(|e| GraphEdge {
                    from: id(e.from),
                    to: id(e.to),
                    ..e
                }));
            first += count;
            footer.start.push(GroupButton {
                id: GateAction::Add(n).into(),
                icon: Some(Icon::Add),
                tooltip: Some("Add a stage".into()),
                ..GroupButton::default()
            });
            if stages.has_presets() {
                footer.start.push(GroupButton {
                    id: GateAction::Presets(n).into(),
                    label: Some("Presets".into()),
                    menu: true,
                    ..GroupButton::default()
                });
            }
        }
        group.editable = true;
        group.footer = Some(footer);
    }
}

impl FamilyGraph {
    /// The lines of open gate `id`'s row in a list of jobs: its stages, then what its box's
    /// buttons do.
    /// `family` is this graph.
    pub(super) fn gate_lines(
        &self,
        id: JobId,
        family: &Entity<FamilyGraph>,
        cx: &App,
    ) -> Vec<Line> {
        let Some(gate) = self.gate(id) else {
            return Vec::new();
        };
        let family = family.downgrade();
        let act = |action: GateAction| {
            let family = family.clone();
            move |at: Point<Pixels>, cx: &mut App| {
                family
                    .update(cx, |f, cx| f.gate_action(id, action, at, cx))
                    .ok();
            }
        };
        let mut lines = Vec::new();
        for (n, stages) in gate.stages(cx).into_iter().enumerate() {
            let list = stages.read(cx);
            let model = list.model();
            for stage in list.edit().ordered() {
                let Some(item @ GraphItem::Node(node)) = list.item_of(&stage.id) else {
                    continue;
                };
                let node = &model.nodes[node as usize];
                let after = (!stage.after.is_empty())
                    .then(|| format!("depends on {}", stage.after.join(", ")));
                let note: Vec<String> = node
                    .detail
                    .iter()
                    .map(|d| d.to_string())
                    .chain(after)
                    .collect();
                let select = stages.downgrade();
                lines.push(
                    Line::new(format!("{} {}", stage.id, stage.block))
                        .with_tone(node.state.unwrap_or(StateTone::Queued))
                        .with_note(note.join(" · "))
                        .with_action(move |_, cx| {
                            select.update(cx, |s, cx| s.select(Some(item), cx)).ok();
                        }),
                );
            }
            lines.push(
                Line::new("Add a stage")
                    .with_icon(Icon::Add)
                    .with_action(act(GateAction::Add(n))),
            );
            if list.has_presets() {
                lines.push(
                    Line::new("Presets")
                        .with_icon(Icon::ChevronDown)
                        .with_action(act(GateAction::Presets(n))),
                );
            }
        }
        let why = gate.form.read(cx).why_not(cx);
        let submit = Line::new(gate.submit_label(cx))
            .with_icon(Icon::Check)
            .with_action(act(GateAction::Submit));
        lines.push(match why {
            Some(why) => submit.with_note(why),
            None => submit,
        });
        lines
    }
}

/// What the side panel shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Side {
    /// The settings of a list's selected stage.
    Stage(Entity<StageBuilder>),
    /// A gate's other inputs, or what was submitted to it.
    Gate(JobId),
}

impl JobPage {
    /// The subject gate's form, while it is open.
    pub fn gate_form<'a>(&self, cx: &'a App) -> Option<&'a Entity<RunForm>> {
        Some(&self.family.read(cx).gate(self.id()?)?.form)
    }

    /// A gate has no tasks, so its Tasks and Timeline tabs lead to the graph.
    pub(super) fn leave_tasks(&mut self, cx: &mut Context<Self>) {
        let is_gate = self.job(cx).is_some_and(|j| j.spec.gate.is_some());
        let route = self
            .route()
            .filter(|r| is_gate && matches!(r.tab, JobTab::Tasks | JobTab::Timeline));
        if let Some(route) = route {
            let route = JobRoute::new(route.id);
            navigate_with(Route::Job(route), History::Replace, cx);
        }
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

    /// The header's buttons for [`open_gates`](Self::open_gates), which lead to their boxes in the
    /// graph. The ones a run waits for stand out.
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
                let route = Route::Job(JobRoute::new(gate.id));
                button
                    .on_click(move |_, _, cx| navigate(route.clone(), cx))
                    .into_any_element()
            })
            .collect()
    }

    /// `content` with the side panel beside it, and what its gates' stages open over the page.
    pub(super) fn with_side(
        &mut self,
        content: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let side = self.family.read(cx).side(cx);
        let slid = self.side_panel.slide(side.is_some(), window, cx);
        if side.is_some() {
            self.side = side;
        } else if slid == 0.0 {
            self.side = None;
        }
        let panel = match self.side.clone() {
            Some(Side::Stage(stages)) => stages.update(cx, |s, cx| s.panel(cx)),
            Some(Side::Gate(id)) => self.gate_panel(id, cx),
            None => None,
        };
        let lists = self.family.read(cx).all_stages(cx);
        let mut refocus = false;
        let mut overlays = Vec::new();
        for stages in &lists {
            stages.update(cx, |s, cx| {
                refocus |= s.take_refocus();
                overlays.extend(s.overlays(window, cx));
            });
        }
        if let (true, Some(graph)) = (refocus, self.family.read(cx).graph()) {
            let focus = graph.focus_handle(cx);
            window.focus(&focus, cx);
        }
        let family = self.family.clone();
        div()
            .size_full()
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if family.update(cx, |f, cx| f.stages_key(event, cx)) {
                    cx.stop_propagation();
                }
            })
            .child(SidePanel::beside(content, panel, slid, cx).size_full())
            .children(overlays)
            .into_any_element()
    }

    /// The side panel of gate `id`: its inputs besides stages and the button that submits it while
    /// it is open, and what was submitted after.
    fn gate_panel(&self, id: JobId, cx: &mut Context<Self>) -> Option<Div> {
        let family = self.family.read(cx);
        let job = family.job(id)?;
        let title = div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .min_w_0()
            .child(div().text_color(muted(cx)).child(format!("#{id}")))
            .child(div().truncate().child(job.name.clone()));
        let body = match (family.gate(id), &job.spec.gate) {
            (Some(open), _) => {
                let form = open.form.clone();
                let (fields, label, errors) =
                    form.update(cx, |f, cx| (f.body(cx), f.label(cx), f.errors(cx)));
                let submit = primary_button("gate-submit", label, cx)
                    .on_click(move |_, _, cx| form.update(cx, |f, cx| f.run(cx)));
                div()
                    .child(fields)
                    .child(div().flex().child(submit))
                    .child(errors)
            }
            (None, Some(gate)) => submission_body(gate, gate.submission.as_ref()?, cx),
            (None, None) => return None,
        };
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.family.update(cx, |f, cx| f.close_side(cx));
        };
        let close = SidePanel::button("gate-close", Icon::Close, "Close", close, cx);
        Some(SidePanel::frame(title, vec![close], body, cx))
    }
}

/// Who submitted `gate`, when, and with what: the settings of each stage of a plan on a line.
fn submission_body(gate: &Gate, submission: &Submission, cx: &App) -> Div {
    let time = TimeStyle::from_settings(cx);
    let at = time.format(submission.submitted_at, session(cx).now());
    let plans = plans(submission);
    let plain: Map<_, _> = submission
        .args
        .iter()
        .filter(|(name, _)| !plans.iter().any(|(plan, _)| plan == *name))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let stages = plans.iter().map(|(name, plan)| {
        let rows = plan.stages.iter().map(|s| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_x(px(8.0))
                .child(div().text_color(muted(cx)).child(s.id.clone()))
                .child(s.block.clone())
                .children(settings_line(&s.args).map(|l| div().text_color(muted(cx)).child(l)))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().text_color(muted(cx)).child(name.clone()))
            .children(plan.stages.is_empty().then_some("No stages."))
            .children(rows)
    });
    let approved = if gate.inputs.is_empty() {
        "Approved"
    } else {
        "Submitted"
    };
    div()
        .text_color(theme(cx).text_primary)
        .child(format!(
            "{approved} by {}, {at}",
            submission.submitted_by.label()
        ))
        .children(
            arg_pairs(&plain)
                .into_iter()
                .map(|(name, value)| field(name, div().child(value), cx)),
        )
        .children(stages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_are_numbered() {
        let all = [
            GateAction::Submit,
            GateAction::Add(0),
            GateAction::Presets(0),
            GateAction::Add(1),
            GateAction::Presets(1),
        ];
        for (n, action) in all.into_iter().enumerate() {
            assert_eq!(u32::from(action), n as u32);
            assert_eq!(GateAction::from(n as u32), action);
        }
    }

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
