//! The stage builder (plan 26 §7): one plan, edited on a canvas or as a list, with a sidebar
//! that slides out for the selected stage.
//!
//! The list has a row per stage in the order they run. With the sidebar, which can also say what a
//! stage depends on, every plan can be made from it alone. The canvas is in
//! [`canvas`](super::canvas), and the dialog for a new stage in [`draft`](super::draft).
//!
//! An open gate's stages are shown in its run's graph and list instead (D301), which draw the
//! plan from [`model`](StageBuilder::model) and the rest from [`panel`](StageBuilder::panel) and
//! [`overlays`](StageBuilder::overlays).

use std::collections::{BTreeMap, HashMap};

use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Render, Subscription,
    Window, div, point, prelude::*, px,
};
use metor_ci_types::api::Place;
use metor_ci_types::plan::{Block, Plan, PlanProblem, Preset, Stage};
use metor_ci_types::spec::Input;
use metor_gpui::graph::{GraphItem, GraphModel, GraphView};
use metor_gpui::menu::{menu_heading, menu_icon_item, menu_item, menu_switch};
use metor_gpui::row::row_value;
use metor_gpui::{CONTROL_RADIUS, Icon, StateTone, primary_modifier, theme};
use serde_json::{Map, Value};

use super::draft::Draft;
use super::{FormEvent, InputForm};
use crate::plan_edit::PlanEdit;
use crate::views::common::{
    CARD_RADIUS, arg_pairs, icon_only_button, menu_button, muted, selector,
};
use crate::views::dropdown::OpenMenu;
use crate::views::preview::place_pill;
use crate::views::side_panel::SidePanel;
use crate::views::sidebar::Layout;

/// What an empty plan says.
pub(super) const NO_STAGES: &str = "No stages yet. Add one, or go on without any.";
/// The least height the builder takes. It grows into the room there is.
const MIN_HEIGHT: f32 = 380.0;
/// Height of the bar over the stages.
const BAR_HEIGHT: f32 = 36.0;

/// How the builder shows its plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuilderView {
    Canvas,
    List,
}

/// The builder's menus.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Menu {
    /// The blocks to add, under the bar's button or at a window position.
    Add(Option<Point<Pixels>>),
    Presets(Option<Point<Pixels>>),
    DependsOn,
    /// The context menu of a stage or connection, at a window position.
    Item(GraphItem, Point<Pixels>),
}

/// The settings form of the selected stage.
struct OpenStage {
    id: String,
    form: Entity<InputForm>,
    _subscription: Subscription,
}

/// What the sidebar shows. It outlives the selection while the sidebar slides out.
#[derive(Clone)]
struct Shown {
    stage: Stage,
    form: Option<Entity<InputForm>>,
}

/// Composes one plan from the blocks an author offers.
pub struct StageBuilder {
    pub(super) blocks: Vec<Block>,
    presets: Vec<Preset>,
    view: BuilderView,
    pub(super) canvas: Entity<GraphView>,
    _canvas_events: Subscription,
    /// The settings of each stage whose block is dynamic, by stage id, as the server last said
    /// (D300).
    pub(super) settings: BTreeMap<String, Vec<Input>>,
    pub(super) edit: PlanEdit,
    /// What is wrong with the plan now.
    problems: Vec<PlanProblem>,
    open: Option<OpenStage>,
    sidebar: SidePanel,
    shown: Option<Shown>,
    /// The stage being added, while its settings are asked for.
    pub(super) draft: Option<Draft>,
    menu: OpenMenu<Menu>,
    /// Each stage's place in line, from the last preview.
    places: HashMap<String, Place>,
    focus: FocusHandle,
    /// Whether to take the focus on the next draw, after what had it went away.
    pub(super) refocus: bool,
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
            open: None,
            sidebar: SidePanel::default(),
            shown: None,
            draft: None,
            menu: OpenMenu::default(),
            places: HashMap::new(),
            focus: cx.focus_handle(),
            refocus: false,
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
        cx.notify();
    }

    /// The canvas's graph.
    pub fn canvas(&self) -> &Entity<GraphView> {
        &self.canvas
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
            let args = match self.open.as_ref().filter(|o| o.id == *id) {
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
        if let Some(draft) = &self.draft
            && let Some(inputs) = self.settings.get(&draft.id).cloned()
        {
            self.set_draft_settings(&inputs, cx);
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
        self.open.as_ref().map(|o| &o.form)
    }

    pub(super) fn set_places(&mut self, places: HashMap<String, Place>, cx: &mut Context<Self>) {
        if self.places != places {
            self.places = places;
            cx.notify();
        }
    }

    /// Applies `f` to the plan, then shows the selected stage's settings as they are now.
    pub fn update_plan(&mut self, f: impl FnOnce(&mut PlanEdit), cx: &mut Context<Self>) {
        let before = self.edit.plan().clone();
        f(&mut self.edit);
        let old = PlanEdit::new(before);
        // A stage that is new to the plan keeps the settings its dialog asked for.
        self.settings
            .retain(|id, _| match (self.edit.stage(id), old.stage(id)) {
                (Some(now), Some(then)) => now.block == then.block,
                (now, _) => now.is_some(),
            });
        self.open_settings(&old, cx);
        if self.edit.plan() != old.plan() {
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

    /// Opens the settings of the selected stage, with its current values. The form stays as it is
    /// if the stage did since `old`.
    fn open_settings(&mut self, old: &PlanEdit, cx: &mut Context<Self>) {
        let Some(stage) = self
            .edit
            .selected()
            .and_then(|id| self.edit.stage(id))
            .filter(|s| self.blocks.iter().any(|b| b.name == s.block))
        else {
            self.open = None;
            return;
        };
        let same = old
            .stage(&stage.id)
            .is_some_and(|o| o.block == stage.block && o.args == stage.args);
        if same && self.open.as_ref().is_some_and(|o| o.id == stage.id) {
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
        self.open = Some(OpenStage {
            id,
            form,
            _subscription: sub,
        });
    }

    /// Selects `item`, or nothing. A connection can only be selected on the canvas.
    pub fn select(&mut self, item: Option<GraphItem>, cx: &mut Context<Self>) {
        let id = match item {
            Some(GraphItem::Node(node)) => self.stage_of(node),
            _ => None,
        };
        self.update_plan(|e| e.select(id.as_deref()), cx);
    }

    /// Selects `item` and opens its context menu at `at`.
    pub(super) fn open_item_menu(
        &mut self,
        item: GraphItem,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.select(Some(item), cx);
        self.menu.show(Menu::Item(item, at));
        cx.notify();
    }

    /// Undo, redo, delete and deselect from the keyboard. Keys typed into a field stay there,
    /// except undo, which fields don't have.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.key(event, cx) {
            cx.stop_propagation();
        }
    }

    /// Handles a key as [`on_key`](Self::on_key) does. Returns whether it did something.
    pub fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        // The dialog is over the plan, though its keys come here.
        if self.draft.as_ref().is_some() {
            let escape = event.keystroke.key == "escape";
            if escape {
                self.cancel_draft(cx);
            }
            return escape;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "z" if primary_modifier(&key.modifiers) => {
                let step = if key.modifiers.shift {
                    PlanEdit::redo
                } else {
                    PlanEdit::undo
                };
                self.update_plan(step, cx);
                self.refocus = true;
            }
            "delete" | "backspace" if self.edit.selected().is_some() => {
                if let Some(id) = self.edit.selected().map(str::to_owned) {
                    self.update_plan(|e| e.remove(&id), cx);
                }
            }
            "escape" if self.menu.close() => cx.notify(),
            "escape" if self.edit.selected().is_some() => self.select(None, cx),
            _ => return false,
        }
        true
    }

    /// Opens the menu of blocks for a press at `at` on a button outside this view.
    pub fn open_add(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu.press(Menu::Add(Some(under(at))), at);
        cx.notify();
    }

    /// Opens the menu of presets for a press at `at` on a button outside this view.
    pub fn open_presets(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu.press(Menu::Presets(Some(under(at))), at);
        cx.notify();
    }

    pub fn has_presets(&self) -> bool {
        !self.presets.is_empty()
    }

    /// Whether an edit took the focus from what had it since this was last asked.
    pub fn take_refocus(&mut self) -> bool {
        std::mem::take(&mut self.refocus)
    }

    /// What opens over the stages: the dialog for a new one, and the menus that are at a place in
    /// the window.
    pub fn overlays(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let menu = match self.menu.current().copied() {
            Some(menu @ Menu::Add(Some(at))) => {
                let rows = |cx: &mut Context<Self>| self.add_items(cx);
                self.menu.card(&menu, menus, Some(at), rows, cx)
            }
            Some(menu @ Menu::Presets(Some(at))) => {
                let rows = |cx: &mut Context<Self>| self.preset_items(cx);
                self.menu.card(&menu, menus, Some(at), rows, cx)
            }
            Some(Menu::Item(..)) => self.item_menu(cx),
            _ => None,
        };
        menu.into_iter()
            .chain(self.render_draft(window, cx))
            .collect()
    }

    /// The bar over the stages: what adds to the plan, then the two views.
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let add = icon_only_button("stage-add", Icon::Add, "Add a stage", cx);
        let add = self
            .menu
            .dropdown(Menu::Add(None), menus, add, |cx| self.add_items(cx), cx);
        let presets = (!self.presets.is_empty()).then(|| {
            let button = menu_button("stage-presets", None, "Presets", cx);
            let rows = |cx: &mut Context<Self>| self.preset_items(cx);
            self.menu
                .dropdown(Menu::Presets(None), menus, button, rows, cx)
        });
        let this = cx.entity().downgrade();
        let views = selector(
            "stage-view",
            &[("Canvas", BuilderView::Canvas), ("List", BuilderView::List)],
            self.view,
            move |view, cx| {
                this.update(cx, |this, cx| this.set_view(view, cx)).ok();
            },
            cx,
        );
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(BAR_HEIGHT))
            .px(px(8.0))
            .border_b_1()
            .border_color(theme(cx).border_primary)
            .child(add)
            .children(presets)
            .child(div().flex_1())
            .child(views)
    }

    /// The context menu of a stage or connection, while it is open.
    fn item_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let &menu @ Menu::Item(item, at) = self.menu.current()? else {
            return None;
        };
        let label = match item {
            GraphItem::Node(_) => "Remove stage",
            GraphItem::Edge { .. } => "Remove connection",
        };
        let rows = |cx: &mut Context<Self>| {
            let remove = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.menu.close();
                this.delete(item, cx);
            });
            vec![
                menu_icon_item(0, Icon::Trash, label, cx)
                    .on_click(remove)
                    .into_any_element(),
            ]
        };
        self.menu.card(&menu, menus, Some(at), rows, cx)
    }

    /// The blocks on offer. One goes after the selected stage, or at the end (D283).
    fn add_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = muted(cx);
        let blocks = self.blocks.iter().enumerate().map(|(ix, b)| {
            let name = b.name.clone();
            menu_item(ix, b.name.clone(), false, cx)
                .gap(px(16.0))
                .children(
                    b.description
                        .clone()
                        .map(|d| row_value(d, muted).relative()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.menu.close();
                    this.add_block(&name, cx);
                }))
                .into_any_element()
        });
        blocks.collect()
    }

    fn preset_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = muted(cx);
        let heading = menu_heading("Replace the plan with", cx).into_any_element();
        let presets = self.presets.iter().enumerate().map(|(ix, p)| {
            let plan = p.plan.clone();
            let stages = match plan.stages.len() {
                1 => "1 stage".to_owned(),
                n => format!("{n} stages"),
            };
            menu_item(ix, p.name.clone(), false, cx)
                .gap(px(16.0))
                .child(row_value(stages, muted).relative())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.menu.close();
                    let plan = plan.clone();
                    this.update_plan(|e| e.load(plan), cx);
                }))
                .into_any_element()
        });
        std::iter::once(heading).chain(presets).collect()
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

    /// The stage list: `stage`'s row, the `ix`th.
    fn row(&self, ix: usize, stage: &Stage, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let selected = self.edit.selected() == Some(stage.id.as_str());
        let border = if self.problems_of(&stage.id).next().is_some() {
            theme.state_color(StateTone::Failure)
        } else if selected {
            theme.text_tertiary
        } else {
            theme.border_primary
        };
        let summary: Vec<String> = arg_pairs(&self.shown_args(stage))
            .into_iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect();
        let after = match stage.after.len() {
            0 => String::new(),
            _ => format!("depends on {}", stage.after.join(", ")),
        };
        let item = self.item_of(&stage.id);
        let hover = theme.selection_bg;
        div()
            .id(("stage", ix))
            .flex_none()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(border)
            .bg(if selected {
                theme.selection_bg
            } else {
                theme.bg_elevated
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.select(item, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(item) = item {
                        cx.stop_propagation();
                        this.open_item_menu(item, event.position, cx);
                    }
                }),
            )
            .child(div().text_color(muted(cx)).child(stage.id.clone()))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(stage.block.clone()),
            )
            .when(!summary.is_empty(), |row| {
                row.child(div().child(summary.join(" · ")))
            })
            .child(div().text_color(muted(cx)).child(after))
            .child(div().flex_1())
            .children(
                self.places
                    .get(&stage.id)
                    .map(|p| place_pill(("stage-place", ix), p, &theme)),
            )
    }

    /// The rows. A click beside them selects nothing, as on the canvas.
    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<AnyElement> = self
            .edit
            .ordered()
            .into_iter()
            .enumerate()
            .map(|(ix, s)| self.row(ix, s, cx).into_any_element())
            .collect();
        div()
            .id("stage-list")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(8.0))
            .on_click(cx.listener(|this, _, _, cx| this.select(None, cx)))
            .children(rows)
            .into_any_element()
    }

    /// The sidebar: the settings of the selected stage, or of the last one while it slides out.
    pub fn panel(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(stage) = self.edit.selected().and_then(|id| self.edit.stage(id)) {
            self.shown = Some(Shown {
                stage: stage.clone(),
                form: self.settings().cloned(),
            });
        }
        let shown = self.shown.clone()?;
        Some(self.render_sidebar(&shown, cx))
    }

    /// The sidebar: a stage's settings and what it depends on.
    fn render_sidebar(&self, shown: &Shown, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let stage = &shown.stage;
        let item = self.item_of(&stage.id);
        let title = div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .min_w_0()
            .child(div().text_color(muted(cx)).child(stage.id.clone()))
            .child(div().truncate().child(stage.block.clone()))
            // In the header, so nothing moves when it arrives.
            .children(
                self.places
                    .get(&stage.id)
                    .map(|p| place_pill("stage-place", p, &theme)),
            );
        let body = div()
            // The form marks its own fields.
            .children(
                self.problems_of(&stage.id)
                    .filter(|p| p.input.is_none())
                    .map(|p| {
                        div()
                            .text_color(theme.state_color(StateTone::Failure))
                            .child(p.message.clone())
                    }),
            )
            .children(shown.form.clone())
            .children(self.depends_on(stage, cx));
        let remove = item.map(|item| {
            let act = move |this: &mut Self, cx: &mut Context<Self>| this.delete(item, cx);
            SidePanel::button("stage-remove", Icon::Trash, "Remove", act, cx)
        });
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.select(None, cx);
            this.refocus = true;
        };
        let close = SidePanel::button("stage-close", Icon::Close, "Close", close, cx);
        SidePanel::frame(title, remove.into_iter().chain([close]).collect(), body, cx)
    }

    /// What `stage` depends on, opening a menu with a switch for each stage it does or could.
    /// Stages that already depend on it would make a cycle, so they aren't offered.
    fn depends_on(&self, stage: &Stage, cx: &mut Context<Self>) -> Option<Div> {
        let name = |s: &Stage| format!("{} {}", s.id, s.block);
        let others: Vec<(String, String, bool)> = self
            .edit
            .ordered()
            .into_iter()
            .map(|s| (s.id.clone(), name(s), stage.after.contains(&s.id)))
            .filter(|(id, _, on)| *on || self.edit.can_connect(id, &stage.id))
            .collect();
        if others.is_empty() {
            return None;
        }
        let picked: Vec<&str> = others
            .iter()
            .filter(|(_, _, on)| *on)
            .map(|(_, name, _)| name.as_str())
            .collect();
        let label = match picked.is_empty() {
            true => div().text_color(muted(cx)).child("None"),
            false => div().truncate().child(picked.join(", ")),
        };
        let trigger = menu_button("depends-on", None, label, cx).max_w_full();
        let to = stage.id.clone();
        let rows = |cx: &mut Context<Self>| {
            let row = |(ix, (from, name, on)): (usize, (String, String, bool))| {
                let to = to.clone();
                menu_switch(ix, name, on, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let toggle = |e: &mut PlanEdit| {
                            if on {
                                e.disconnect(&from, &to);
                            } else {
                                e.connect(&from, &to);
                            }
                        };
                        this.update_plan(toggle, cx);
                    }))
                    .into_any_element()
            };
            others.into_iter().enumerate().map(row).collect()
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_color(theme(cx).text_primary).child("Depends on"))
                .child(
                    self.menu
                        .dropdown(Menu::DependsOn, menus, trigger, rows, cx),
                ),
        )
    }
}

/// The builder's menus, for the dropdowns to find them.
fn menus(builder: &mut StageBuilder) -> &mut OpenMenu<Menu> {
    &mut builder.menu
}

/// Where a menu goes for a press at `at` on its button: below the pointer, clear of the button.
fn under(at: Point<Pixels>) -> Point<Pixels> {
    at + point(px(-8.0), px(16.0))
}

impl Render for StageBuilder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        if self.take_refocus() && !self.canvas.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
        let empty = self.edit.plan().stages.is_empty().then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted(cx))
                .child(NO_STAGES)
        });
        let stages = match self.view {
            BuilderView::Canvas => self.canvas.clone().into_any_element(),
            BuilderView::List => self.render_list(cx),
        };
        let main = div()
            .relative()
            .min_w_0()
            .overflow_hidden()
            .child(stages)
            .children(empty);
        let open = self.edit.selected().is_some();
        let slid = self.sidebar.slide(open, window, cx);
        let panel = self.panel(cx);
        let body = SidePanel::beside(main.size_full(), panel, slid, cx)
            .flex_1()
            .min_h_0();
        let overlays = self.overlays(window, cx);
        div()
            .id("stage-builder")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex_1()
            .flex()
            .flex_col()
            .min_h(px(MIN_HEIGHT))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .overflow_hidden()
            .child(self.toolbar(cx))
            .child(body)
            .children(self.problems.iter().filter(|p| p.stage.is_none()).map(|p| {
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(p.message.clone())
            }))
            .children(overlays)
    }
}
