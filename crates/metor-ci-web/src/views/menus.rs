//! Row menus (D181): the right-click and `⋯` menu of every row that stands for a job or a spec
//! run, on Home, the jobs list and table, the run and spec pages, the job page's job list and
//! the family graph's box headers.
//!
//! One menu is open at a time, held in the [`RowMenu`] global and drawn by the root view, which
//! also draws the cancel confirmation, so pages only say which row was clicked and where.
//! A failed action shows as a toast.
//!
//! The same global holds copy menus: text that can't be selected by touch, such as a log line,
//! offers its copies on a secondary click, which a long press makes on touch screens.

use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, ClipboardItem, Global, IntoElement, MouseButton, MouseDownEvent,
    Pixels, Point, SharedString, Window, div, prelude::*, px,
};
use metor_ci_types::spec::SpecRunRef;
use metor_ci_types::{Job, JobId, JobSpecId, JobStateKind, Object, ProjectId};
use metor_gpui::menu::{floating, menu_card, menu_item, menu_separator};
use metor_gpui::{Icon, Modal, StateTone, theme};

use crate::actions;
use crate::app::navigate;
use crate::platform;
use crate::route::{JobRoute, Route, Within};

/// What a row stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Job {
        id: JobId,
        state: JobStateKind,
        run: Option<SpecRunRef>,
        /// The job's project, for its link.
        project: Option<ProjectId>,
    },
    Run {
        spec: JobSpecId,
        /// The spec's name once known; the run page also takes its id.
        name: Option<String>,
        number: u64,
        /// Whether any of its jobs is unfinished, so Cancel has something to do.
        active: bool,
        project: Option<ProjectId>,
    },
}

impl Target {
    /// The target for `job`.
    pub fn job(job: &Object<Job>) -> Self {
        Self::Job {
            id: job.id,
            state: job.spec.state.kind(),
            run: job.spec.spec_run,
            project: job.project,
        }
    }

    /// The page the row opens.
    fn route(&self) -> Route {
        match self {
            Self::Job { id, .. } => Route::Job(JobRoute::new(*id)),
            Self::Run {
                spec, name, number, ..
            } => Route::SpecRun(name.clone().unwrap_or_else(|| spec.to_string()), *number),
        }
    }

    /// The target's full URL, in its project when known.
    fn link(&self, cx: &App) -> String {
        let project = match self {
            Self::Job { project, .. } | Self::Run { project, .. } => *project,
        };
        let within = project
            .and_then(|p| crate::project::Projects::name(p, cx))
            .map(Within::Project)
            .or_else(|| crate::app::current(cx).map(|(_, within)| within))
            .unwrap_or(Within::All);
        format!("{}{}{}", platform::origin(), within.prefix(), self.route())
    }

    /// The id people type: `42` for a job, `release #3` for a run.
    fn id_text(&self) -> String {
        match self {
            Self::Job { id, .. } => id.to_string(),
            Self::Run {
                spec, name, number, ..
            } => format!(
                "{} #{number}",
                name.clone().unwrap_or_else(|| spec.to_string())
            ),
        }
    }

    /// Whether Cancel has something to do.
    /// Whether it is still going: a job not yet finished, or a run with such a job. Only
    /// finished targets offer Re-run (D221).
    fn active(&self) -> bool {
        match self {
            Self::Job { state, .. } => !state.is_terminal(),
            Self::Run { active, .. } => *active,
        }
    }

    fn cancellable(&self) -> bool {
        match self {
            Self::Job { state, .. } => actions::can_cancel_kind(*state),
            Self::Run { active, .. } => *active,
        }
    }

    /// The spec run a re-run with latest re-evaluates, if any.
    fn run(&self) -> Option<(JobSpecId, u64)> {
        match self {
            Self::Job { run, .. } => run.map(|r| (r.spec, r.number)),
            Self::Run { spec, number, .. } => Some((*spec, *number)),
        }
    }
}

/// A copy menu's entries: each label, and the text it copies.
pub type CopyEntries = Vec<(&'static str, String)>;

/// What an open menu is for.
#[derive(Clone)]
enum Menu {
    Row(Target),
    Copy(CopyEntries),
}

/// The open menu and the cancel waiting for confirmation.
#[derive(Default)]
pub struct RowMenu {
    open: Option<(Menu, Point<Pixels>)>,
    /// How many menus have opened, keying each one's entrance.
    opened: usize,
    confirm: Option<Target>,
}

impl Global for RowMenu {}

impl RowMenu {
    fn update(cx: &mut App, f: impl FnOnce(&mut Self)) {
        f(cx.default_global::<Self>());
        cx.refresh_windows();
    }
}

/// Opens `target`'s menu at `position`, in window coordinates.
pub fn open(target: Target, position: Point<Pixels>, cx: &mut App) {
    RowMenu::update(cx, |m| {
        m.opened += 1;
        m.open = Some((Menu::Row(target), position));
    });
}

/// Opens a copy menu at `position`: "Copy selection" while text is selected, then `entries`.
pub fn open_copy(mut entries: CopyEntries, position: Point<Pixels>, cx: &mut App) {
    if let Some(selected) = metor_gpui::selection::selected_text(cx) {
        entries.insert(0, ("Copy selection", selected));
    }
    if entries.is_empty() {
        return;
    }
    RowMenu::update(cx, |m| {
        m.opened += 1;
        m.open = Some((Menu::Copy(entries), position));
    });
}

/// Makes `element` open a copy menu for `text` under `label` on a secondary click.
pub fn copyable<E: InteractiveElement>(element: E, label: &'static str, text: String) -> E {
    element.on_mouse_down(MouseButton::Right, move |event, _, cx| {
        cx.stop_propagation();
        open_copy(vec![(label, text.clone())], event.position, cx);
    })
}

/// A copy menu's entries as menu items.
fn copy_items(entries: &CopyEntries, done: Rc<dyn Fn(&mut App)>, cx: &App) -> Vec<AnyElement> {
    entries
        .iter()
        .enumerate()
        .map(|(ix, (label, text))| {
            let (done, text) = (done.clone(), text.clone());
            menu_item(ix, *label, false, cx)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    metor_gpui::Toasts::push(StateTone::Success, "Copied", cx);
                    done(cx);
                })
                .into_any_element()
        })
        .collect()
}

/// A `⋯` button that opens `target`'s menu where it was clicked.
pub fn more_button(id: impl Into<gpui::ElementId>, target: Target, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let hover = theme.selection_bg;
    div()
        .id(id)
        .flex_none()
        .size(px(22.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(metor_gpui::CONTROL_RADIUS))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_color(theme.text_secondary)
        .child("⋯")
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            open(target.clone(), event.position, cx);
        })
        .on_click(|_, _, cx| cx.stop_propagation())
        .into_any_element()
}

/// A Re-run icon button for a row's hover actions: a replay, which stays on the page.
pub fn rerun_button(id: impl Into<gpui::ElementId>, target: Target, cx: &App) -> AnyElement {
    let theme = theme(cx);
    metor_gpui::button::pressable(
        metor_gpui::button::icon_button(
            id,
            Icon::Rerun,
            theme.text_secondary,
            gpui::transparent_black(),
            "Re-run",
            22.0,
        ),
        &theme,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        rerun(&target, false, cx);
    })
    .into_any_element()
}

/// A Cancel icon button for a row's hover actions, which asks before cancelling.
fn cancel_button(id: impl Into<gpui::ElementId>, target: Target, cx: &App) -> AnyElement {
    let theme = theme(cx);
    metor_gpui::button::pressable(
        metor_gpui::button::icon_button(
            id,
            Icon::Cancel,
            theme.text_secondary,
            gpui::transparent_black(),
            "Cancel",
            22.0,
        ),
        &theme,
    )
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        let target = target.clone();
        RowMenu::update(cx, |m| m.confirm = Some(target));
    })
    .into_any_element()
}

/// The hover actions of a row for `target`: Cancel while it runs or Re-run once it has
/// finished (D221), then `⋯`.
pub fn row_actions(key: &str, target: Target, cx: &App) -> AnyElement {
    let key = SharedString::from(key.to_owned());
    let id = gpui::ElementId::from((key.clone(), 0usize));
    let first = match (target.active(), target.cancellable()) {
        (false, _) => Some(rerun_button(id, target.clone(), cx)),
        (true, true) => Some(cancel_button(id, target.clone(), cx)),
        (true, false) => None,
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .children(first)
        .child(more_button(
            gpui::ElementId::from((key, 1usize)),
            target,
            cx,
        ))
        .into_any_element()
}

/// Starts a re-run of `target`: a job's copy, or its run's replay, or with `latest` the run
/// re-evaluated. It stays on the page; the new job or run appears in the live lists.
fn rerun(target: &Target, latest: bool, cx: &mut App) {
    let task = match (target, target.run()) {
        (_, Some((spec, number))) => actions::rerun_spec(spec, number, latest, false, cx),
        (Target::Job { id, .. }, None) => actions::rerun(*id, false, cx),
        (Target::Run { .. }, None) => return,
    };
    report(task, "Couldn't re-run", cx);
}

/// Shows a failed action's error as a toast.
fn report(task: gpui::Task<Result<(), SharedString>>, what: &'static str, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            cx.update(|cx| {
                metor_gpui::Toasts::push(StateTone::Failure, format!("{what}: {e}"), cx)
            });
        }
    })
    .detach();
}

fn cancel(target: &Target, cx: &mut App) {
    let task = match target {
        Target::Job { id, .. } => actions::cancel(*id, cx),
        Target::Run { spec, number, .. } => actions::cancel_run(*spec, *number, cx),
    };
    report(task, "Couldn't cancel", cx);
}

/// The menu's entries for `target`. Each acts, then calls `done`, which closes the menu that
/// holds them.
pub fn items(target: &Target, done: Rc<dyn Fn(&mut App)>, cx: &App) -> Vec<AnyElement> {
    let mut items: Vec<AnyElement> = Vec::new();
    let mut ix = 0;
    let mut item = |label: &'static str, act: Rc<dyn Fn(&mut App)>| {
        let done = done.clone();
        ix += 1;
        menu_item(ix, label, false, cx)
            .on_click(move |_, _, cx| {
                act(cx);
                done(cx);
            })
            .into_any_element()
    };
    let t = target.clone();
    items.push(item("Open", Rc::new(move |cx| navigate(t.route(), cx))));
    if !target.active() {
        let t = target.clone();
        items.push(item("Re-run", Rc::new(move |cx| rerun(&t, false, cx))));
    }
    if !target.active() && target.run().is_some() {
        let t = target.clone();
        items.push(item(
            "Re-run with latest",
            Rc::new(move |cx| rerun(&t, true, cx)),
        ));
    }
    if target.cancellable() {
        let t = target.clone();
        items.push(item(
            "Cancel…",
            Rc::new(move |cx| RowMenu::update(cx, |m| m.confirm = Some(t.clone()))),
        ));
    }
    items.push(menu_separator(cx).into_any_element());
    let t = target.clone();
    items.push(item(
        "Copy link",
        Rc::new(move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(t.link(cx)));
            metor_gpui::Toasts::push(StateTone::Success, "Copied link", cx);
        }),
    ));
    let t = target.clone();
    items.push(item(
        "Copy id",
        Rc::new(move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(t.id_text()));
            metor_gpui::Toasts::push(StateTone::Success, "Copied id", cx);
        }),
    ));
    items
}

/// What the root view draws over the page: the open menu and the cancel confirmation.
pub fn render(_window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
    let mut layers = Vec::new();
    let Some(menu) = cx.try_global::<RowMenu>() else {
        return layers;
    };
    let (open, opened, confirm) = (menu.open.clone(), menu.opened, menu.confirm.clone());
    if let Some((menu, at)) = open {
        let close: Rc<dyn Fn(&mut App)> = Rc::new(|cx| RowMenu::update(cx, |m| m.open = None));
        let entries = match &menu {
            Menu::Row(target) => items(target, close, cx),
            Menu::Copy(entries) => copy_items(entries, close, cx),
        };
        let card = menu_card(cx)
            .children(entries)
            .on_mouse_down_out(|_, _, cx| RowMenu::update(cx, |m| m.open = None));
        layers.push(floating(
            ("row-menu", opened),
            Some(at),
            Anchor::TopLeft,
            card,
            cx,
        ));
    }
    if let Some(target) = confirm {
        let (title, effect, action) = match &target {
            Target::Job { id, state, .. } => (
                format!("Cancel job #{id}?"),
                actions::cancel_effect(*state).to_string(),
                "Cancel job",
            ),
            Target::Run { .. } => (
                format!("Cancel {}?", target.id_text()),
                "Every unfinished job of the run is cancelled, with its child jobs, and its \
                 entries still waiting in queues are removed."
                    .to_string(),
                "Cancel run",
            ),
        };
        layers.push(
            Modal::confirm(
                title,
                effect,
                action,
                StateTone::Failure,
                move |_, _, cx| {
                    RowMenu::update(cx, |m| m.confirm = None);
                    cancel(&target, cx);
                },
                |_, _, cx| RowMenu::update(cx, |m| m.confirm = None),
            )
            .into_any_element(),
        );
    }
    layers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_name_their_page_id_and_cancel() {
        let job = Target::Job {
            id: JobId(42),
            state: JobStateKind::Running,
            run: None,
            project: None,
        };
        assert_eq!(job.route().to_string(), "/jobs/42");
        assert_eq!(job.id_text(), "42");
        assert!(job.cancellable() && job.run().is_none());
        let done = Target::Job {
            id: JobId(42),
            state: JobStateKind::Succeeded,
            run: Some(SpecRunRef {
                spec: JobSpecId(3),
                revision: 1,
                number: 7,
            }),
            project: None,
        };
        assert!(!done.cancellable());
        assert_eq!(
            done.run(),
            Some((JobSpecId(3), 7)),
            "re-run with latest re-evaluates its run"
        );
        let run = Target::Run {
            spec: JobSpecId(3),
            name: Some("release".into()),
            number: 7,
            active: false,
            project: None,
        };
        assert_eq!(run.route().to_string(), "/specs/release/runs/7");
        assert_eq!(run.id_text(), "release #7");
        assert!(!run.cancellable());
    }

    #[gpui::test]
    fn copy_menus_open_with_their_entries_and_never_empty(cx: &mut gpui::TestAppContext) {
        let open = |cx: &mut gpui::TestAppContext| {
            cx.update(
                |cx| match cx.try_global::<RowMenu>().and_then(|m| m.open.clone()) {
                    Some((Menu::Copy(entries), _)) => Some(entries),
                    _ => None,
                },
            )
        };
        cx.update(|cx| open_copy(Vec::new(), Point::default(), cx));
        assert_eq!(open(cx), None, "nothing to copy opens nothing");

        cx.update(|cx| {
            open_copy(
                vec![("Copy line", "cargo test".into())],
                Point::default(),
                cx,
            )
        });
        assert_eq!(
            open(cx),
            Some(vec![("Copy line", "cargo test".to_owned())]),
            "without a selection, only the entries"
        );
    }

    #[test]
    fn only_finished_targets_offer_a_rerun() {
        let job = |state| Target::Job {
            id: JobId(1),
            state,
            run: None,
            project: None,
        };
        for state in [
            JobStateKind::Pending,
            JobStateKind::AwaitingInput,
            JobStateKind::Claimed,
            JobStateKind::Running,
            JobStateKind::Waiting,
            JobStateKind::Cancelling,
        ] {
            assert!(job(state).active(), "{state:?} offers Cancel, not Re-run");
        }
        for state in [
            JobStateKind::Succeeded,
            JobStateKind::Failed,
            JobStateKind::Cancelled,
            JobStateKind::Skipped,
        ] {
            assert!(!job(state).active(), "{state:?} offers Re-run");
        }
    }
}
