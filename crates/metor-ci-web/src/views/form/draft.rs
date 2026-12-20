//! A stage being added: its settings are asked for in a dialog when any has to be filled in, and
//! the plan only gets the stage once they are.

use gpui::{Anchor, AnyElement, Context, Entity, SharedString, Subscription, Window, anchored};
use gpui::{deferred, div, point, prelude::*, px};
use metor_ci_types::plan::Plan;
use metor_ci_types::spec::Input;
use metor_gpui::{DialogButton, Modal, StateTone};
use serde_json::Map;

use super::stages::StageBuilder;
use super::{FormEvent, InputForm};
use crate::views::common::{dialog_width, error_message};

/// The stage being added.
pub(super) struct Draft {
    block: String,
    /// The id it will have.
    pub(super) id: String,
    form: Entity<InputForm>,
    /// Whether the dialog shows. A dynamic block's settings aren't known until the server says,
    /// and a stage that needs nothing filled in is added without a dialog.
    shown: bool,
    /// Whether the server has yet to say which settings there are.
    waiting: bool,
    /// Whether to add it once the server has said so.
    adding: bool,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl StageBuilder {
    /// Adds a stage running `block`, asking for its settings first if any is required.
    pub fn add_block(&mut self, block: &str, cx: &mut Context<Self>) {
        let Some(b) = self.blocks.iter().find(|b| b.name == block) else {
            return;
        };
        let (inputs, dynamic) = (b.inputs.clone(), b.dynamic);
        if !dynamic && !inputs.iter().any(Input::required) {
            self.update_plan(|e| drop(e.add(block)), cx);
            return;
        }
        let form = cx.new(|cx| InputForm::new(&inputs, &Map::new(), cx));
        let subscription = cx.subscribe(&form, move |this, _, event: &FormEvent, cx| {
            if *event == FormEvent::Submitted {
                this.add_draft(cx);
                return;
            }
            let Some(draft) = &mut this.draft else {
                return;
            };
            draft.adding = false;
            if dynamic {
                draft.waiting = true;
                cx.emit(*event);
            }
            cx.notify();
        });
        self.draft = Some(Draft {
            block: block.to_owned(),
            id: self.edit.next_id(),
            form,
            shown: !dynamic,
            waiting: dynamic,
            adding: false,
            error: None,
            _subscription: subscription,
        });
        if dynamic {
            // The owner asks the server about `asked_plan`.
            cx.emit(FormEvent::Changed);
        }
        cx.notify();
    }

    /// The settings form of the stage being added, while its dialog shows.
    pub fn draft(&self) -> Option<&Entity<InputForm>> {
        self.draft.as_ref().filter(|d| d.shown).map(|d| &d.form)
    }

    /// The plan to ask the server about: with the stage being added, if there is one.
    pub(super) fn asked_plan(&self, cx: &gpui::App) -> Plan {
        let Some(draft) = &self.draft else {
            return self.edit.plan().clone();
        };
        let mut edit = self.edit.clone();
        edit.add_with(&draft.block, draft.form.read(cx).chosen(cx));
        edit.plan().clone()
    }

    /// Takes the settings the server asks for, then adds the stage if it needs nothing more.
    pub(super) fn set_draft_settings(&mut self, inputs: &[Input], cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        let changed = draft.form.update(cx, |f, cx| f.set_inputs(inputs, cx));
        draft.waiting = false;
        draft.error = None;
        // Settings that nobody has seen yet are for them to look at first.
        let add = std::mem::take(&mut draft.adding) && !changed;
        if draft.shown && !add {
            return;
        }
        if draft.shown || !inputs.iter().any(Input::required) {
            self.add_draft(cx);
        } else {
            draft.shown = true;
        }
    }

    /// Says why the server couldn't be asked, when a stage is being added.
    pub(super) fn draft_failed(&mut self, why: SharedString, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.draft {
            (draft.waiting, draft.adding, draft.shown) = (false, false, true);
            draft.error = Some(why);
            cx.notify();
        }
    }

    /// Adds the stage to the plan if its settings pass, or marks what is wrong with them.
    pub fn add_draft(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        cx.notify();
        if draft.waiting {
            draft.adding = true;
            return;
        }
        let Some(values) = draft.form.update(cx, |f, cx| f.submit(cx)) else {
            return;
        };
        let dynamic = self
            .blocks
            .iter()
            .any(|b| b.name == draft.block && b.dynamic);
        // A dynamic stage's other defaults may follow from what was chosen.
        let args = match dynamic {
            true => draft.form.read(cx).chosen(cx),
            false => values,
        };
        let block = draft.block.clone();
        self.draft = None;
        self.refocus = true;
        self.update_plan(|e| drop(e.add_with(&block, args)), cx);
    }

    /// Gives up adding a stage.
    pub fn cancel_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.draft.take() {
            self.settings.remove(&draft.id);
            self.refocus = true;
            cx.notify();
        }
    }

    /// The dialog that asks for the settings, over the whole window.
    pub(super) fn render_draft(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let draft = self.draft.as_ref().filter(|d| d.shown)?;
        let label = if draft.adding { "Adding…" } else { "Add" };
        let room = window.viewport_size();
        let body = div()
            .id("draft-settings")
            .w(dialog_width(420.0, window))
            .max_h(room.height - px(180.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(draft.form.clone())
            .children(draft.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let modal = Modal::new(format!("Add {}", draft.block))
            .child(body)
            .action(
                DialogButton::new("draft-cancel", "Cancel", None)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_draft(cx))),
            )
            .action(
                DialogButton::new("draft-add", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.add_draft(cx))),
            )
            .on_dismiss(cx.listener(|this, _, _, cx| this.cancel_draft(cx)));
        let cover = div().relative().w(room.width).h(room.height).child(modal);
        // Over the page and any dialog this builder is in, but under the dropdowns of the form.
        Some(
            deferred(
                anchored()
                    .position(point(px(0.0), px(0.0)))
                    .anchor(Anchor::TopLeft)
                    .child(cover),
            )
            .into_any_element(),
        )
    }
}
