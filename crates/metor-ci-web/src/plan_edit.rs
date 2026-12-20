//! Editing a stage plan: every change the builder's views can make, with undo (plan 26 §7).
//!
//! It knows nothing of gpui, so the list and the canvas edit a plan the same way and tests need
//! no window.

use std::collections::BTreeSet;

use metor_ci_types::plan::{Plan, Stage};
use serde_json::{Map, Value};

/// How many edits can be undone.
const MAX_UNDO: usize = 100;

/// A plan being edited, with its selected stage and history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanEdit {
    plan: Plan,
    selected: Option<String>,
    undo: Vec<Plan>,
    redo: Vec<Plan>,
    /// The stage whose settings the last edit changed. Typing into one stage is one undo step.
    typing: Option<String>,
}

impl PlanEdit {
    /// Starts from `plan`, with nothing selected or to undo.
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            ..Self::default()
        }
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// The stage `id` names.
    pub fn stage(&self, id: &str) -> Option<&Stage> {
        self.plan.stages.iter().find(|s| s.id == id)
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Selects stage `id`, or nothing.
    pub fn select(&mut self, id: Option<&str>) {
        self.selected = id.filter(|id| self.stage(id).is_some()).map(str::to_owned);
        self.typing = None;
    }

    /// The stages with each after those it waits for. A plan with a cycle, which only a stored
    /// one can have, keeps its own order.
    pub fn ordered(&self) -> Vec<&Stage> {
        match self.plan.topo_order() {
            Ok(order) => order.into_iter().map(|i| &self.plan.stages[i]).collect(),
            Err(_) => self.plan.stages.iter().collect(),
        }
    }

    /// Records the plan before an edit, so it can be undone.
    fn record(&mut self) {
        self.undo.push(self.plan.clone());
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.typing = None;
    }

    /// The stages nothing waits for.
    fn ends(&self) -> Vec<String> {
        let waited: BTreeSet<&str> = self
            .plan
            .stages
            .iter()
            .flat_map(|s| s.after.iter().map(String::as_str))
            .collect();
        self.plan
            .stages
            .iter()
            .filter(|s| !waited.contains(s.id.as_str()))
            .map(|s| s.id.clone())
            .collect()
    }

    /// The first unused id of `s1`, `s2` and so on.
    pub fn next_id(&self) -> String {
        (1..)
            .map(|n| format!("s{n}"))
            .find(|id| self.stage(id).is_none())
            .unwrap_or_default()
    }

    /// Adds a stage running `block` with its default settings. See [`add_with`](Self::add_with).
    pub fn add(&mut self, block: &str) -> String {
        self.add_with(block, Map::new())
    }

    /// Adds a stage running `block` with settings `args` after the selected stage, or after every end stage with
    /// nothing selected (D283), and selects it. Returns its id.
    pub fn add_with(&mut self, block: &str, args: Map<String, Value>) -> String {
        let after = match &self.selected {
            Some(id) => vec![id.clone()],
            None => self.ends(),
        };
        self.record();
        let id = self.next_id();
        self.plan.stages.push(Stage {
            id: id.clone(),
            block: block.to_owned(),
            args,
            after,
        });
        self.selected = Some(id.clone());
        id
    }

    /// Removes stage `id`. The stages after it then wait for those it waited for.
    pub fn remove(&mut self, id: &str) {
        let Some(at) = self.plan.stages.iter().position(|s| s.id == id) else {
            return;
        };
        self.record();
        let removed = self.plan.stages.remove(at);
        for s in &mut self.plan.stages {
            let Some(at) = s.after.iter().position(|a| *a == removed.id) else {
                continue;
            };
            s.after.remove(at);
            for before in &removed.after {
                if !s.after.contains(before) {
                    s.after.push(before.clone());
                }
            }
        }
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
        }
    }

    /// Whether `to` can wait for `from`: both exist, it doesn't already, and no cycle follows.
    pub fn can_connect(&self, from: &str, to: &str) -> bool {
        let Some(stage) = self.stage(to) else {
            return false;
        };
        self.stage(from).is_some()
            && !stage.after.iter().any(|a| a == from)
            && !self.waits_for(from, to)
    }

    /// Whether stage `id` is `on` or waits for it, directly or through others.
    fn waits_for(&self, id: &str, on: &str) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            if at == on {
                return true;
            }
            if seen.insert(at)
                && let Some(s) = self.stage(at)
            {
                stack.extend(s.after.iter().map(String::as_str));
            }
        }
        false
    }

    /// Makes `to` wait for `from`. Returns whether it could.
    pub fn connect(&mut self, from: &str, to: &str) -> bool {
        if !self.can_connect(from, to) {
            return false;
        }
        self.record();
        if let Some(s) = self.plan.stages.iter_mut().find(|s| s.id == to) {
            s.after.push(from.to_owned());
        }
        true
    }

    /// Stops `to` waiting for `from`.
    pub fn disconnect(&mut self, from: &str, to: &str) {
        if !self
            .stage(to)
            .is_some_and(|s| s.after.iter().any(|a| a == from))
        {
            return;
        }
        self.record();
        if let Some(s) = self.plan.stages.iter_mut().find(|s| s.id == to) {
            s.after.retain(|a| a != from);
        }
    }

    /// Replaces stage `id`'s settings.
    pub fn set_args(&mut self, id: &str, args: Map<String, Value>) {
        if self.stage(id).is_none_or(|s| s.args == args) {
            return;
        }
        if self.typing.as_deref() != Some(id) {
            self.record();
            self.typing = Some(id.to_owned());
        }
        if let Some(s) = self.plan.stages.iter_mut().find(|s| s.id == id) {
            s.args = args;
        }
    }

    /// Replaces stage `id`'s settings without an undo step of its own, when they follow from an
    /// edit already made.
    pub fn amend_args(&mut self, id: &str, args: Map<String, Value>) {
        if let Some(s) = self.plan.stages.iter_mut().find(|s| s.id == id) {
            s.args = args;
        }
    }

    /// Replaces the whole plan, as picking a preset does.
    pub fn load(&mut self, plan: Plan) {
        if self.plan == plan {
            return;
        }
        self.record();
        self.plan = plan;
        self.selected = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Takes back the last edit.
    pub fn undo(&mut self) {
        if let Some(plan) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.plan, plan));
            self.after_history();
        }
    }

    /// Makes the last edit taken back again.
    pub fn redo(&mut self) {
        if let Some(plan) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.plan, plan));
            self.after_history();
        }
    }

    fn after_history(&mut self) {
        let selected = self.selected.take();
        self.select(selected.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Each stage as `id<after,after`.
    fn shape(e: &PlanEdit) -> Vec<String> {
        e.plan()
            .stages
            .iter()
            .map(|s| format!("{}<{}", s.id, s.after.join(",")))
            .collect()
    }

    #[test]
    fn blocks_added_in_a_row_make_a_sequence() {
        let mut e = PlanEdit::default();
        for _ in 0..3 {
            e.add("Flash");
        }
        assert_eq!(shape(&e), ["s1<", "s2<s1", "s3<s2"]);
        // After the selected stage, beside what already follows it.
        e.select(Some("s1"));
        e.add("Soak");
        assert_eq!(shape(&e)[3], "s4<s1");
        // With nothing selected, after every end.
        e.select(None);
        e.add("Report");
        assert_eq!(shape(&e)[4], "s5<s3,s4");
        assert_eq!(e.selected(), Some("s5"));
    }

    #[test]
    fn removing_a_stage_joins_its_neighbours() {
        let mut e = PlanEdit::default();
        for _ in 0..3 {
            e.add("Flash");
        }
        e.remove("s2");
        assert_eq!(shape(&e), ["s1<", "s3<s1"]);
        e.remove("s1");
        assert_eq!(shape(&e), ["s3<"]);
        assert_eq!(e.add("Flash"), "s1", "a freed id is used again");
        e.remove("nope");
        e.undo();
        e.undo();
        assert_eq!(shape(&e), ["s1<", "s3<s1"]);
    }

    #[test]
    fn cycles_and_duplicates_are_refused() {
        let mut e = PlanEdit::default();
        for _ in 0..3 {
            e.add("Flash");
        }
        assert!(!e.connect("s3", "s1"));
        assert!(!e.connect("s1", "s1"));
        assert!(!e.connect("s1", "s2"), "already connected");
        assert!(e.connect("s1", "s3"));
        e.disconnect("s2", "s3");
        assert_eq!(shape(&e), ["s1<", "s2<s1", "s3<s1"]);
        assert!(e.plan().topo_order().is_ok());
    }

    #[test]
    fn typing_is_one_undo_step() {
        let mut e = PlanEdit::default();
        e.add("Soak");
        let args = |h: i64| json!({"hours": h}).as_object().cloned().unwrap();
        for h in [1, 12, 120] {
            e.set_args("s1", args(h));
        }
        e.undo();
        assert!(e.stage("s1").unwrap().args.is_empty());
        e.redo();
        assert_eq!(e.stage("s1").unwrap().args, args(120));
        e.load(Plan::default());
        assert!(e.plan().stages.is_empty() && e.selected().is_none());
        e.undo();
        assert_eq!(shape(&e), ["s1<"]);
        e.select(Some("s1"));
        e.undo();
        e.undo();
        assert_eq!((e.selected(), e.can_undo()), (None, false));
        assert!(e.can_redo());
    }

    #[test]
    fn a_stored_cycle_still_lists_every_stage() {
        let stage = |id: &str, after: &str| Stage {
            id: id.into(),
            block: "Flash".into(),
            args: Map::new(),
            after: vec![after.into()],
        };
        let mut e = PlanEdit::new(Plan {
            stages: vec![stage("a", "b"), stage("b", "a")],
        });
        assert_eq!(e.ordered().len(), 2);
        e.disconnect("b", "a");
        assert!(e.plan().topo_order().is_ok());
    }
}
