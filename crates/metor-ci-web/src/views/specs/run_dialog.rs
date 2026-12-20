//! The Run dialog: the form of a spec, over the page.

use gpui::{
    Context, Entity, EventEmitter, IntoElement, Render, Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::Object;
use metor_ci_types::spec::JobSpec;
use metor_gpui::{DialogButton, Modal, StateTone};

use crate::views::run_form::{Ran, RunForm};

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// It ran, and the app went to what it made.
    Ran,
    Closed,
}

/// Runs one spec with arguments picked from its inputs.
pub struct RunDialog {
    title: String,
    run: Entity<RunForm>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunEvent> for RunDialog {}

impl RunDialog {
    pub fn new(spec: Object<JobSpec>, cx: &mut Context<Self>) -> Self {
        let title = format!("Run {}", spec.name);
        let run = cx.new(|cx| RunForm::for_spec(spec, cx));
        let subscriptions = vec![
            cx.observe(&run, |_, _, cx| cx.notify()),
            cx.subscribe(&run, |_, _, _: &Ran, cx| cx.emit(RunEvent::Ran)),
        ];
        Self {
            title,
            run,
            _subscriptions: subscriptions,
        }
    }

    /// The form it shows.
    pub fn run_form(&self) -> &Entity<RunForm> {
        &self.run
    }
}

impl Render for RunDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (wide, label) = {
            let run = self.run.read(cx);
            (run.form().read(cx).has_stages(), run.label(cx))
        };
        let (fields, errors) = self
            .run
            .update(cx, |run, cx| (run.body(cx), run.errors(cx)));
        // The stage builder takes what room there is.
        let (width, height) = if wide {
            (1000.0, f32::from(window.viewport_size().height) - 180.0)
        } else {
            (460.0, 520.0)
        };
        let body = div()
            .id("run-dialog")
            .w(crate::views::common::dialog_width(width, window))
            .map(|b| match wide {
                true => b.h(px(height.max(240.0))),
                false => b.max_h(px(height)),
            })
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap(px(14.0))
            .child(fields.when(wide, |b| b.flex_grow(1.0)).flex_shrink_0())
            .child(errors);
        let run = self.run.clone();
        Modal::new(self.title.clone())
            .max_width(width + 34.0)
            .child(body)
            .action(
                DialogButton::new("run-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RunEvent::Closed))),
            )
            .action(
                DialogButton::new("run-go", label, Some(StateTone::Active))
                    .on_click(move |_, _, cx| run.update(cx, |run, cx| run.run(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(RunEvent::Closed)))
    }
}
