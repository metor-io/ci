//! The stage builder's canvas (plan 26 §7): the plan as a graph, and the edits drawn on it.

use gpui::{Context, Entity, px};
use metor_gpui::StateTone;
use metor_gpui::graph::{GraphEvent, GraphItem, GraphModel, GraphView};

use super::stages::StageBuilder;
use crate::plan_edit::PlanEdit;
use crate::views::job::gate::{plan_model, settings_line};

/// Width of a stage's node, with room for its settings.
const NODE_WIDTH: f32 = 220.0;

impl StageBuilder {
    /// Draws the plan as it is now, with the selected stage selected.
    ///
    /// A node's id is its stage's index, so ids change as stages are removed.
    pub(super) fn sync_canvas(&mut self, cx: &mut Context<Self>) {
        let model = self.model();
        let selected = self.selected_item();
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

    /// The plan as a graph, each stage with its settings and whether something is wrong with it.
    /// A node's id is its stage's index.
    pub fn model(&self) -> GraphModel {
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
        model
    }

    /// The selected stage's node.
    pub fn selected_item(&self) -> Option<GraphItem> {
        self.item_of(self.edit.selected()?)
    }

    /// The id of the stage node `node` draws.
    pub(super) fn stage_of(&self, node: u64) -> Option<String> {
        let stage = self.edit.plan().stages.get(node as usize)?;
        Some(stage.id.clone())
    }

    /// The node that draws stage `id`.
    pub fn item_of(&self, id: &str) -> Option<GraphItem> {
        let ix = self.edit.plan().stages.iter().position(|s| s.id == id)?;
        Some(GraphItem::Node(ix as u64))
    }

    pub(super) fn on_canvas(
        &mut self,
        _: Entity<GraphView>,
        event: &GraphEvent,
        cx: &mut Context<Self>,
    ) {
        self.apply(event, cx);
    }

    /// Makes the edit the user drew, with ids as [`model`](Self::model) gives them.
    pub fn apply(&mut self, event: &GraphEvent, cx: &mut Context<Self>) {
        match *event {
            GraphEvent::Selected(item) => self.select(item, cx),
            GraphEvent::Connect { from, to } => {
                if let (Some(from), Some(to)) = (self.stage_of(from), self.stage_of(to)) {
                    let connect = |e: &mut PlanEdit| {
                        e.connect(&from, &to);
                    };
                    self.update_plan(connect, cx);
                }
            }
            GraphEvent::Delete(item) => self.delete(item, cx),
            GraphEvent::ItemMenu(item, at) => self.open_item_menu(item, at, cx),
            _ => {}
        }
    }

    /// Removes a stage or a connection.
    pub(super) fn delete(&mut self, item: GraphItem, cx: &mut Context<Self>) {
        self.refocus = true;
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
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use metor_ci_types::plan::{Block, Plan};
    use metor_gpui::MotionPreference;
    use serde_json::json;

    use super::super::BuilderView;
    use super::*;

    /// The sidebar takes room from the canvas only while a stage is selected.
    #[gpui::test]
    fn the_sidebar_shows_while_a_stage_is_selected(cx: &mut TestAppContext) {
        cx.update(metor_gpui::init);
        // Without motion it opens and closes at once.
        cx.update(|cx| metor_gpui::motion::set_preference(MotionPreference::Reduced, cx));
        let blocks: Vec<Block> = serde_json::from_value(json!([{"name": "Soak"}])).unwrap();
        let (builder, cx) =
            cx.add_window_view(|_, cx| StageBuilder::new(blocks, Vec::new(), Plan::default(), cx));
        let width = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let canvas = builder.read_with(cx, |b, _| b.canvas.clone());
            f32::from(canvas.read_with(cx, |c, _| c.bounds()).unwrap().size.width)
        };
        let full = width(cx);
        builder.update(cx, |b, cx| b.add_block("Soak", cx));
        assert_eq!(width(cx), full - 300.0, "a new stage is selected");
        builder.update(cx, |b, cx| b.select(None, cx));
        assert_eq!(width(cx), full);
        builder.update(cx, |b, cx| b.select(b.item_of("s1"), cx));
        assert_eq!(width(cx), full - 300.0);
        builder.update(cx, |b, cx| b.delete(GraphItem::Node(0), cx));
        assert_eq!(width(cx), full, "it goes with its stage");
    }

    /// A block with a required setting is asked for it before the plan gets the stage.
    #[gpui::test]
    fn required_settings_are_asked_for_first(cx: &mut TestAppContext) {
        cx.update(metor_gpui::init);
        let blocks: Vec<Block> = serde_json::from_value(json!([
            {"name": "Soak", "inputs": [{"name": "n", "kind": "integer", "default": 2}]},
            {"name": "Note", "inputs": [{"name": "to", "kind": "string"}]},
        ]))
        .unwrap();
        let (builder, cx) =
            cx.add_window_view(|_, cx| StageBuilder::new(blocks, Vec::new(), Plan::default(), cx));
        builder.update(cx, |b, cx| {
            b.add_block("Soak", cx);
            assert!(b.draft().is_none());
            assert_eq!(b.plan().stages.len(), 1);
            b.add_block("Note", cx);
            assert_eq!(b.plan().stages.len(), 1, "not until it is filled in");
        });
        cx.run_until_parked();
        builder.update(cx, |b, cx| {
            b.add_draft(cx);
            assert_eq!(b.draft().unwrap().read(cx).problems().len(), 1);
            b.cancel_draft(cx);
            assert_eq!(b.plan().stages.len(), 1);
            b.add_block("Note", cx);
            b.draft()
                .cloned()
                .unwrap()
                .update(cx, |f, cx| f.set_text("to", "everyone", cx));
            b.add_draft(cx);
            assert!(b.draft().is_none());
            let note = &b.plan().stages[1];
            assert_eq!(
                (note.args["to"].as_str(), note.after.len()),
                (Some("everyone"), 1)
            );
            b.update_plan(PlanEdit::undo, cx);
            assert_eq!(b.plan().stages.len(), 1, "adding it is one step");
        });
        cx.run_until_parked();
    }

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
