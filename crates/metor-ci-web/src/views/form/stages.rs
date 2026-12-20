//! The stage builder (plan 26 §7): one plan, edited on a canvas or as a list.
//!
//! The list has a row per stage in the order they run, each opening to its settings and to the
//! stages it waits for. Every plan can be made from it alone. The canvas is in
//! [`canvas`](super::canvas).

use std::collections::{BTreeMap, HashMap};

use gpui::{
    AnyElement, Context, Div, Entity, EventEmitter, IntoElement, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::plan::{Block, Plan, PlanProblem, Preset, Stage};
use metor_ci_types::spec::Input;
use metor_gpui::graph::{GraphItem, GraphModel, GraphView};
use metor_gpui::{CONTROL_RADIUS, Pill, Reveal, StateTone, Theme, theme};
use serde_json::{Map, Value};

use super::{FormEvent, InputForm};
use crate::plan_edit::PlanEdit;
use crate::views::common::{CARD_RADIUS, arg_pairs, button, disabled_button, muted};
use crate::views::sidebar::Layout;

/// What an empty plan says.
pub(super) const NO_STAGES: &str = "No stages. Add one below, or go on without any.";

/// A stage's settings, sliding open or shut under its row.
struct OpenStage {
    id: String,
    form: Entity<InputForm>,
    reveal: Reveal,
    _subscription: Subscription,
}

/// How the builder shows its plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuilderView {
    Canvas,
    List,
}

/// Composes one plan from the blocks an author offers.
pub struct StageBuilder {
    blocks: Vec<Block>,
    presets: Vec<Preset>,
    view: BuilderView,
    pub(super) canvas: Entity<GraphView>,
    _canvas_events: Subscription,
    /// The settings of each stage whose block is dynamic, by stage id, as the server last said
    /// (D300).
    settings: BTreeMap<String, Vec<Input>>,
    pub(super) edit: PlanEdit,
    /// What is wrong with the plan now.
    problems: Vec<PlanProblem>,
    /// The stages whose settings show: the selected one, and any still sliding shut.
    open: Vec<OpenStage>,
    /// Each stage's place in line, from the last preview.
    places: HashMap<String, SharedString>,
}

impl EventEmitter<FormEvent> for StageBuilder {}

impl StageBuilder {
    pub fn new(
        blocks: Vec<Block>,
        presets: Vec<Preset>,
        plan: Plan,
        cx: &mut Context<Self>,
    ) -> Self {
        let canvas = cx.new(|cx| GraphView::new(GraphModel::default(), cx).editable());
        let events = cx.subscribe(&canvas, Self::on_canvas);
        let mut this = Self {
            blocks,
            presets,
            // A phone has no room to draw connections.
            view: match Layout::get(cx).narrow {
                true => BuilderView::List,
                false => BuilderView::Canvas,
            },
            canvas,
            _canvas_events: events,
            settings: BTreeMap::new(),
            edit: PlanEdit::new(plan),
            problems: Vec::new(),
            open: Vec::new(),
            places: HashMap::new(),
        };
        this.check(cx);
        this
    }

    /// Finds what is wrong with the plan and draws it. The stages the server has yet to describe
    /// pass.
    fn check(&mut self, cx: &mut Context<Self>) {
        let plan = self.edit.plan();
        self.problems = plan.check(&self.blocks).err().unwrap_or_default();
        for stage in &plan.stages {
            if self.is_dynamic(stage)
                && let Some(inputs) = self.settings.get(&stage.id)
            {
                self.problems
                    .extend(stage.check_args(inputs).err().unwrap_or_default());
            }
        }
        self.sync_canvas(cx);
    }

    /// What is wrong with stage `id`.
    pub(super) fn problems_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a PlanProblem> {
        self.problems
            .iter()
            .filter(move |p| p.stage.as_deref() == Some(id))
    }

    pub fn view(&self) -> BuilderView {
        self.view
    }

    /// Switches between the canvas and the list.
    pub fn set_view(&mut self, view: BuilderView, cx: &mut Context<Self>) {
        self.view = view;
        let edit = &self.edit;
        self.open.retain(|o| edit.selected() == Some(o.id.as_str()));
        cx.notify();
    }

    /// The canvas's graph.
    pub fn canvas(&self) -> &Entity<GraphView> {
        &self.canvas
    }

    /// Stage `id`'s place in line, from the last preview.
    pub(super) fn place(&self, id: &str) -> Option<SharedString> {
        self.places.get(id).cloned()
    }

    /// What is wrong with the plan, on one line.
    pub(super) fn problem(&self) -> Option<String> {
        (!self.problems.is_empty()).then(|| PlanProblem::list(&self.problems))
    }

    /// The settings of `stage`. Empty for a dynamic one until the server has said.
    fn inputs(&self, stage: &Stage) -> &[Input] {
        match self.blocks.iter().find(|b| b.name == stage.block) {
            Some(b) if b.dynamic => self.settings.get(&stage.id).map_or(&[], Vec::as_slice),
            Some(b) => &b.inputs,
            None => &[],
        }
    }

    fn is_dynamic(&self, stage: &Stage) -> bool {
        self.blocks
            .iter()
            .any(|b| b.name == stage.block && b.dynamic)
    }

    /// Replaces the blocks and presets on offer.
    pub(super) fn set_palette(
        &mut self,
        blocks: Vec<Block>,
        presets: Vec<Preset>,
        cx: &mut Context<Self>,
    ) {
        (self.blocks, self.presets) = (blocks, presets);
        self.check(cx);
        cx.notify();
    }

    /// Takes what the server says each dynamic stage's settings are, and drops the values of
    /// settings a stage no longer has. Returns whether any settings changed.
    pub(super) fn set_settings(
        &mut self,
        settings: BTreeMap<String, Vec<Input>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.settings != settings;
        self.settings = settings;
        for (id, inputs) in &self.settings {
            let Some(stage) = self.edit.stage(id) else {
                continue;
            };
            let args = match self.open.iter().find(|o| o.id == *id) {
                Some(open) => open.form.update(cx, |f, cx| {
                    f.set_inputs(inputs, cx);
                    f.chosen(cx)
                }),
                None => {
                    let mut args = stage.args.clone();
                    args.retain(|name, _| inputs.iter().any(|i| i.name == *name));
                    args
                }
            };
            self.edit.amend_args(id, args);
        }
        self.check(cx);
        cx.notify();
        changed
    }

    pub fn plan(&self) -> &Plan {
        self.edit.plan()
    }

    /// The plan and its history, for views and tests.
    pub fn edit(&self) -> &PlanEdit {
        &self.edit
    }

    /// The selected stage's settings form.
    pub fn settings(&self) -> Option<&Entity<InputForm>> {
        let id = self.edit.selected()?;
        self.open.iter().find(|o| o.id == id).map(|o| &o.form)
    }

    pub(super) fn set_places(
        &mut self,
        places: HashMap<String, SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.places != places {
            self.places = places;
            cx.notify();
        }
    }

    /// Applies `f` to the plan, then shows the selected stage's settings as they are now.
    pub fn update_plan(&mut self, f: impl FnOnce(&mut PlanEdit), cx: &mut Context<Self>) {
        let before = self.edit.plan().clone();
        f(&mut self.edit);
        let block = |e: &PlanEdit, id: &str| e.stage(id).map(|s| s.block.clone());
        let old = PlanEdit::new(before.clone());
        self.settings
            .retain(|id, _| block(&self.edit, id) == block(&old, id));
        self.open_settings(cx);
        if *self.edit.plan() != before {
            self.canvas.update(cx, |c, cx| {
                // Its ends may be numbered anew.
                if matches!(c.selection(), Some(GraphItem::Edge { .. })) {
                    c.select_item(None, cx);
                }
            });
            self.changed(FormEvent::Changed, cx);
        } else {
            self.sync_canvas(cx);
        }
        cx.notify();
    }

    fn changed(&mut self, event: FormEvent, cx: &mut Context<Self>) {
        self.check(cx);
        cx.emit(event);
        cx.notify();
    }

    /// Opens the settings of the selected stage, with its current values, and shuts the others.
    fn open_settings(&mut self, cx: &mut Context<Self>) {
        let edit = &self.edit;
        self.open.retain(|o| edit.stage(&o.id).is_some());
        for o in &mut self.open {
            o.reveal.set_open(edit.selected() == Some(o.id.as_str()));
        }
        let Some(stage) = self.edit.selected().and_then(|id| self.edit.stage(id)) else {
            return;
        };
        if !self.blocks.iter().any(|b| b.name == stage.block) {
            return;
        }
        let (id, args) = (stage.id.clone(), stage.args.clone());
        let (inputs, dynamic) = (self.inputs(stage).to_vec(), self.is_dynamic(stage));
        let form = cx.new(|cx| InputForm::new(&inputs, &args, cx));
        let stage_id = id.clone();
        let sub = cx.subscribe(&form, move |this, form, event: &FormEvent, cx| {
            if *event == FormEvent::Submitted {
                cx.emit(FormEvent::Submitted);
                return;
            }
            let form = form.read(cx);
            // A dynamic stage's other defaults may follow from what was chosen.
            let args = match dynamic {
                true => form.chosen(cx),
                false => form.values(cx),
            };
            this.edit.set_args(&stage_id, args);
            this.changed(*event, cx);
        });
        match self.open.iter_mut().find(|o| o.id == id) {
            Some(open) => (open.form, open._subscription) = (form, sub),
            None => self.open.push(OpenStage {
                id,
                form,
                reveal: Reveal::opening(),
                _subscription: sub,
            }),
        }
    }

    /// The presets, then the two views, undo and redo.
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        if !self.presets.is_empty() {
            row = row.child(div().text_color(muted(cx)).child("Start from"));
        }
        for (ix, p) in self.presets.iter().enumerate() {
            let plan = p.plan.clone();
            row = row.child(
                button(("preset", ix), p.name.clone(), cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let plan = plan.clone();
                        this.update_plan(|e| e.load(plan), cx);
                    },
                )),
            );
        }
        let undo = if self.edit.can_undo() {
            button("plan-undo", "Undo", cx)
                .on_click(cx.listener(|this, _, _, cx| this.update_plan(PlanEdit::undo, cx)))
        } else {
            disabled_button("plan-undo", "Undo", cx)
        };
        let redo = if self.edit.can_redo() {
            button("plan-redo", "Redo", cx)
                .on_click(cx.listener(|this, _, _, cx| this.update_plan(PlanEdit::redo, cx)))
        } else {
            disabled_button("plan-redo", "Redo", cx)
        };
        let theme = theme(cx);
        let views =
            [("Canvas", BuilderView::Canvas), ("List", BuilderView::List)].map(|(label, view)| {
                Pill::toggle(self.view == view, label)
                    .render(SharedString::from(format!("view-{label}")), &theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_view(view, cx)))
            });
        row.child(div().flex_1())
            .children(views)
            .child(undo)
            .child(redo)
    }

    /// The blocks on offer. Clicking one adds it after the selected stage, else at the end.
    fn palette(&self, cx: &mut Context<Self>) -> Div {
        let at = match self.edit.selected().and_then(|id| self.edit.stage(id)) {
            Some(s) => format!("Add after {}", s.id),
            None if self.edit.plan().stages.is_empty() => "Add".to_owned(),
            None => "Add at the end".to_owned(),
        };
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(div().text_color(muted(cx)).child(at));
        for (ix, b) in self.blocks.iter().enumerate() {
            let name = b.name.clone();
            let mut add = button(("block", ix), format!("+ {}", b.name), cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.update_plan(
                        |e| {
                            e.add(&name);
                        },
                        cx,
                    );
                },
            ));
            if let Some(d) = b.description.clone() {
                add =
                    add.tooltip(move |_, cx| metor_gpui::TooltipText::build(d.clone().into(), cx));
            }
            row = row.child(add);
        }
        row
    }

    /// `stage`'s settings, with the defaults of those it leaves out.
    pub(super) fn shown_args(&self, stage: &Stage) -> Map<String, Value> {
        let mut args: Map<String, Value> = self
            .inputs(stage)
            .iter()
            .filter_map(|i| Some((i.name.clone(), i.default.clone()?)))
            .collect();
        args.extend(stage.args.clone());
        args
    }

    /// `stage`'s row, with its settings in `body` while they show.
    fn row(
        &self,
        ix: usize,
        stage: &Stage,
        body: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme(cx);
        let selected = self.edit.selected() == Some(stage.id.as_str());
        let border = if self.problems_of(&stage.id).next().is_some() {
            theme.state_color(StateTone::Failure)
        } else if selected {
            theme.state_color(StateTone::Active)
        } else {
            theme.border_primary
        };
        let summary: Vec<String> = arg_pairs(&self.shown_args(stage))
            .into_iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect();
        let after = match stage.after.len() {
            0 => "first".to_owned(),
            _ => format!("after {}", stage.after.join(", ")),
        };
        let (toggled, removed) = (stage.id.clone(), stage.id.clone());
        let head = div()
            .id(("stage", ix))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(6.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.edit.selected() == Some(toggled.as_str());
                let id = (!open).then(|| toggled.clone());
                this.update_plan(|e| e.select(id.as_deref()), cx);
            }))
            .child(div().text_color(muted(cx)).child(stage.id.clone()))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(stage.block.clone()),
            )
            .when(!selected && !summary.is_empty(), |row| {
                row.child(div().child(summary.join(" · ")))
            })
            .child(div().text_color(muted(cx)).child(after))
            .child(div().flex_1())
            .children(
                self.places
                    .get(&stage.id)
                    .map(|p| div().text_color(muted(cx)).child(p.clone())),
            )
            .child(
                button(("stage-remove", ix), "Remove", cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.update_plan(|e| e.remove(&removed), cx);
                    },
                )),
            );
        div()
            .flex()
            .flex_col()
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(border)
            .bg(theme.bg_secondary)
            .child(head)
            .children(body)
            .children(
                self.problem_lines(&stage.id, &theme)
                    .map(|line| line.px(px(10.0)).pb(px(6.0))),
            )
    }

    /// A line for each thing wrong with stage `id`.
    pub(super) fn problem_lines<'a>(
        &'a self,
        id: &'a str,
        theme: &'a Theme,
    ) -> impl Iterator<Item = Div> + 'a {
        self.problems_of(id).map(|p| {
            let text = match &p.input {
                Some(input) => format!("{input} {}", p.message),
                None => p.message.clone(),
            };
            div()
                .text_color(theme.state_color(StateTone::Failure))
                .child(text)
        })
    }

    /// What `open` shows under its row: the settings, then what the stage runs after.
    fn body(&self, open: &OpenStage, cx: &mut Context<Self>) -> Option<Div> {
        let order = self.edit.ordered();
        let ix = order.iter().position(|s| s.id == open.id)?;
        let theme = theme(cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .px(px(10.0))
                .pb(px(10.0))
                .child(open.form.clone())
                .children(self.after_picker(ix, order[ix], &theme, cx)),
        )
    }

    /// A toggle for each stage this one waits for or could. Stages that already wait for it
    /// would make a cycle, so they aren't offered.
    pub(super) fn after_picker(
        &self,
        ix: usize,
        stage: &Stage,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let mut pills = div().flex().flex_row().flex_wrap().gap(px(6.0));
        let mut any = false;
        for (other_ix, other) in self.edit.ordered().into_iter().enumerate() {
            let on = stage.after.contains(&other.id);
            if !on && !self.edit.can_connect(&other.id, &stage.id) {
                continue;
            }
            any = true;
            let (from, to) = (other.id.clone(), stage.id.clone());
            pills = pills.child(
                Pill::toggle(on, format!("{} {}", other.id, other.block))
                    .render(SharedString::from(format!("after-{ix}-{other_ix}")), theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_plan(
                            |e| {
                                if on {
                                    e.disconnect(&from, &to);
                                } else {
                                    e.connect(&from, &to);
                                }
                            },
                            cx,
                        );
                    })),
            );
        }
        any.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_color(theme.text_primary).child("Runs after"))
                .child(pills)
        })
    }
}

impl StageBuilder {
    /// The rows, or a note where there are none.
    fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        self.open.retain(|o| o.reveal.visible());
        let mut open = std::mem::take(&mut self.open);
        let mut bodies: HashMap<String, AnyElement> = HashMap::new();
        for o in &mut open {
            let body = self.body(o, cx);
            if let Some(shown) = body.and_then(|b| o.reveal.render(b, window, cx)) {
                bodies.insert(o.id.clone(), shown);
            }
        }
        self.open = open;
        let rows: Vec<Div> = self
            .edit
            .ordered()
            .into_iter()
            .enumerate()
            .map(|(ix, s)| self.row(ix, s, bodies.remove(&s.id), cx))
            .collect();
        let empty = rows.is_empty().then(|| {
            div()
                .px(px(10.0))
                .py(px(12.0))
                .rounded(px(CONTROL_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .text_color(muted(cx))
                .child(NO_STAGES)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(rows)
            .children(empty)
    }
}

impl Render for StageBuilder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let stages = match self.view {
            BuilderView::Canvas => self.render_canvas(window, cx),
            BuilderView::List => self.render_list(window, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.toolbar(cx))
            .child(stages)
            .child(self.palette(cx))
            .children(self.problems.iter().filter(|p| p.stage.is_none()).map(|p| {
                div()
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(p.message.clone())
            }))
    }
}
