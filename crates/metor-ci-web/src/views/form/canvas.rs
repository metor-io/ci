//! The stage builder as a canvas (plan 26 §7): the plan as a graph to draw connections on, with a
//! panel beside it for what is selected.

use gpui::{Context, Div, Entity, KeyDownEvent, Window, div, prelude::*, px};
use metor_gpui::graph::{GraphEvent, GraphItem, GraphModel, GraphView};
use metor_gpui::{StateTone, theme};

use super::stages::{NO_STAGES, StageBuilder};
use crate::plan_edit::PlanEdit;
use crate::views::common::{CARD_RADIUS, button, muted};
use crate::views::job::gate::{plan_model, settings_line};

/// Height of the canvas, and of the panel beside it.
const HEIGHT: f32 = 340.0;
/// Width of the panel beside the canvas.
const PANEL_WIDTH: f32 = 280.0;
/// The panel goes under the canvas in windows narrower than this.
const SIDE_BY_SIDE: f32 = 800.0;
/// Width of a stage's node, with room for its settings.
const NODE_WIDTH: f32 = 220.0;

impl StageBuilder {
    /// Draws the plan as it is now, with the selected stage selected.
    ///
    /// A node's id is its stage's index, so ids change as stages are removed.
    pub(super) fn sync_canvas(&mut self, cx: &mut Context<Self>) {
        let plan = self.edit.plan();
        let mut model: GraphModel = plan_model(plan);
        for (node, stage) in model.nodes.iter_mut().zip(&plan.stages) {
            node.size.width = px(NODE_WIDTH);
            node.detail = settings_line(&self.shown_args(stage));
            node.state = self
                .problems_of(&stage.id)
                .next()
                .map(|_| StateTone::Failure);
        }
        let selected = self
            .edit
            .selected()
            .and_then(|id| plan.stages.iter().position(|s| s.id == id))
            .map(|ix| GraphItem::Node(ix as u64));
        self.canvas.update(cx, |canvas, cx| {
            if *canvas.model() != model {
                canvas.set_model(model, cx);
            }
            // The plan knows of no selected connection, so one stays until a stage is selected.
            let keep =
                selected.is_none() && matches!(canvas.selection(), Some(GraphItem::Edge { .. }));
            if !keep && canvas.selection() != selected {
                canvas.select_item(selected, cx);
            }
        });
    }

    /// The id of the stage node `node` draws.
    fn stage_of(&self, node: u64) -> Option<String> {
        let stage = self.edit.plan().stages.get(node as usize)?;
        Some(stage.id.clone())
    }

    /// Makes the edit the user drew on the canvas.
    pub(super) fn on_canvas(
        &mut self,
        _: Entity<GraphView>,
        event: &GraphEvent,
        cx: &mut Context<Self>,
    ) {
        match *event {
            GraphEvent::Selected(item) => {
                let id = match item {
                    Some(GraphItem::Node(node)) => self.stage_of(node),
                    _ => None,
                };
                self.update_plan(|e| e.select(id.as_deref()), cx);
            }
            GraphEvent::Connect { from, to } => {
                if let (Some(from), Some(to)) = (self.stage_of(from), self.stage_of(to)) {
                    let connect = |e: &mut PlanEdit| {
                        e.connect(&from, &to);
                    };
                    self.update_plan(connect, cx);
                }
            }
            GraphEvent::Delete(item) => self.delete(item, cx),
            _ => {}
        }
    }

    /// Removes a stage or a connection.
    fn delete(&mut self, item: GraphItem, cx: &mut Context<Self>) {
        match item {
            GraphItem::Node(node) => {
                if let Some(id) = self.stage_of(node) {
                    self.update_plan(|e| e.remove(&id), cx);
                }
            }
            GraphItem::Edge { from, to } => {
                if let (Some(from), Some(to)) = (self.stage_of(from), self.stage_of(to)) {
                    self.update_plan(|e| e.disconnect(&from, &to), cx);
                }
            }
        }
    }

    /// Undo and redo from the keyboard, while the canvas has the focus.
    fn on_canvas_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key != "z" || !key.modifiers.secondary(cx) {
            return;
        }
        let step = if key.modifiers.shift {
            PlanEdit::redo
        } else {
            PlanEdit::undo
        };
        self.update_plan(step, cx);
        cx.stop_propagation();
    }

    /// The graph, with the panel beside it, or under it where there is no room.
    pub(super) fn render_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let wide = f32::from(window.viewport_size().width) >= SIDE_BY_SIDE;
        let card = || {
            div()
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .overflow_hidden()
        };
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
        let canvas = card()
            .relative()
            .h(px(HEIGHT))
            .min_w_0()
            .on_key_down(cx.listener(Self::on_canvas_key))
            .child(self.canvas.clone())
            .children(empty);
        // Always there, so selecting a stage doesn't resize the canvas.
        let panel = card().child(
            div()
                .id("stage-panel")
                .size_full()
                .overflow_y_scroll()
                .p(px(10.0))
                .child(self.render_panel(cx)),
        );
        let row = div().flex().gap(px(8.0));
        if wide {
            row.flex_row()
                .child(canvas.flex_1())
                .child(panel.flex_none().w(px(PANEL_WIDTH)).h(px(HEIGHT)))
        } else {
            row.flex_col().child(canvas.w_full()).child(panel.w_full())
        }
    }

    /// The selected stage's settings, what the selected connection joins, or how to begin.
    fn render_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let column = div().flex().flex_col().gap(px(12.0));
        let order = self.edit.ordered();
        let selected = self
            .edit
            .selected()
            .and_then(|id| order.iter().position(|s| s.id == id));
        if let Some(ix) = selected {
            let stage = order[ix];
            let id = stage.id.clone();
            return column
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().text_color(muted(cx)).child(stage.id.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.text_primary)
                                .child(stage.block.clone()),
                        )
                        .child(button("panel-remove", "Remove", cx).on_click(cx.listener(
                            move |this, _, _, cx| this.update_plan(|e| e.remove(&id), cx),
                        ))),
                )
                .children(
                    self.place(&stage.id)
                        .map(|p| div().text_color(muted(cx)).child(p)),
                )
                .children(self.problem_lines(&stage.id, &theme))
                .children(self.settings().cloned())
                .children(self.after_picker(ix, stage, &theme, cx));
        }
        if let Some(item @ GraphItem::Edge { from, to }) = self.canvas.read(cx).selection() {
            let name = |node: u64| {
                let stage = self.edit.plan().stages.get(node as usize);
                stage.map(|s| format!("{} {}", s.id, s.block))
            };
            let (from, to) = (name(from).unwrap_or_default(), name(to).unwrap_or_default());
            return column
                .child(
                    div()
                        .text_color(theme.text_primary)
                        .child(format!("{to} runs after {from}")),
                )
                .child(
                    div().flex().flex_row().child(
                        button("panel-disconnect", "Disconnect", cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.delete(item, cx))),
                    ),
                );
        }
        column.text_color(muted(cx)).children([
            "Select a stage to change its settings.",
            "Drag from a stage\u{2019}s side to another stage to connect them.",
            "Delete removes what is selected.",
        ])
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use metor_ci_types::plan::{Block, Plan};
    use serde_json::json;

    use super::super::BuilderView;
    use super::*;

    /// Edits drawn on the canvas change the plan, and the canvas draws what the plan became.
    #[gpui::test]
    fn the_canvas_edits_the_plan(cx: &mut TestAppContext) {
        cx.update(metor_gpui::init);
        let blocks: Vec<Block> = serde_json::from_value(
            json!([{"name": "Flash", "inputs": []}, {"name": "Soak", "inputs": []}]),
        )
        .unwrap();
        let (builder, cx) =
            cx.add_window_view(|_, cx| StageBuilder::new(blocks, Vec::new(), Plan::default(), cx));
        let canvas = builder.read_with(cx, |b, _| b.canvas().clone());
        let emit = |event: GraphEvent, cx: &mut gpui::VisualTestContext| {
            canvas.update(cx, |_, cx| cx.emit(event));
            cx.run_until_parked();
        };
        let after = |cx: &mut gpui::VisualTestContext| {
            let plan = builder.read_with(cx, |b, _| b.plan().clone());
            plan.stages
                .iter()
                .map(|s| format!("{}:{}", s.id, s.after.join(",")))
                .collect::<Vec<_>>()
        };
        builder.update(cx, |b, cx| {
            for block in ["Flash", "Soak", "Soak"] {
                b.update_plan(|e| drop(e.add(block)), cx);
            }
        });
        cx.run_until_parked();
        assert_eq!(after(cx), ["s1:", "s2:s1", "s3:s2"]);
        canvas.read_with(cx, |c, _| {
            assert_eq!(c.model().nodes.len(), 3);
            assert_eq!(
                c.selection(),
                Some(GraphItem::Node(2)),
                "the one just added"
            );
        });

        emit(GraphEvent::Connect { from: 0, to: 2 }, cx);
        let edge = GraphItem::Edge { from: 1, to: 2 };
        canvas.update(cx, |c, cx| c.select_item(Some(edge), cx));
        emit(GraphEvent::Selected(Some(edge)), cx);
        builder.read_with(cx, |b, _| assert_eq!(b.edit().selected(), None));
        canvas.read_with(cx, |c, _| {
            assert_eq!(c.selection(), Some(edge), "it stays selected")
        });
        emit(GraphEvent::Delete(edge), cx);
        assert_eq!(after(cx), ["s1:", "s2:s1", "s3:s1"]);
        canvas.read_with(cx, |c, _| assert_eq!(c.selection(), None));

        // Removing the first stage numbers the rest anew, and the selection follows its stage.
        emit(GraphEvent::Selected(Some(GraphItem::Node(2))), cx);
        builder.update(cx, |b, cx| b.update_plan(|e| e.remove("s1"), cx));
        cx.run_until_parked();
        assert_eq!(after(cx), ["s2:", "s3:"]);
        canvas.read_with(cx, |c, _| {
            assert_eq!(c.selection(), Some(GraphItem::Node(1)))
        });

        // Both views draw the same plan, and undo reaches what either did.
        builder.update(cx, |b, cx| {
            assert_eq!(b.view(), BuilderView::Canvas);
            b.set_view(BuilderView::List, cx);
            b.update_plan(PlanEdit::undo, cx);
        });
        cx.run_until_parked();
        assert_eq!(after(cx), ["s1:", "s2:s1", "s3:s1"]);
    }
}
