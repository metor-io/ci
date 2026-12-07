//! Projects in the GUI (plan 17 §7, D166): the selector at the top of the sidebar, the New
//! project dialog, and a project's settings page.

use gpui::{
    Anchor, Context, Entity, EventEmitter, IntoElement, MouseDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::api::{CreateProject, Put};
use metor_gpui::menu::{floating, menu_card, menu_heading, menu_item, menu_separator};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Icon, Modal, StateTone, theme};

use crate::app::{current, navigate, navigate_in};
use crate::project::{Here, Projects, here};
use crate::route::{Route, Within};
use crate::session::{Session, session};
use crate::settings::settings;
use crate::views::common::{button, card, error_message, field, heading, muted, primary_button};
use crate::views::input::{Input, InputEvent};
use crate::views::metadata;

/// The project selector: the current project, opening a menu of every project, All projects,
/// and, for admins, New project….
pub struct ProjectPicker {
    /// How many times the menu has opened, while it is open, keying its entrance.
    menu: Option<usize>,
    openings: usize,
    dialog: Option<Entity<NewProject>>,
    watching: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectPicker {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            menu: None,
            openings: 0,
            dialog: None,
            watching: None,
            _subscriptions: vec![cx.observe_global::<Here>(|_, cx| cx.notify())],
        }
    }

    /// The New project dialog, while it is open; the root draws it over the whole window.
    pub fn dialog(&self) -> Option<Entity<NewProject>> {
        self.dialog.clone()
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.menu = match self.menu {
            Some(_) => None,
            None => {
                self.openings += 1;
                Some(self.openings)
            }
        };
        cx.notify();
    }

    /// Opens `within`, keeping the kind of page shown now.
    fn switch(&mut self, within: Within, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
        let route = current(cx).map_or(Route::Home, |(route, _)| route);
        let route = if route.in_project() {
            route.after_switch(&within)
        } else {
            route
        };
        navigate_in(within, route, cx);
    }

    fn open_dialog(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let dialog = cx.new(NewProject::new);
        let sub = cx.subscribe(&dialog, |this, _, event: &NewProjectEvent, cx| {
            this.dialog = None;
            if let NewProjectEvent::Created(name) = event {
                navigate_in(Within::Project(name.clone()), Route::Home, cx);
            }
            cx.notify();
        });
        self._subscriptions.push(sub);
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let opening = self.menu?;
        let here = here(cx).clone();
        let projects = Projects::list(cx);
        let mut card = menu_card(cx).child(menu_heading("Projects", cx));
        for (ix, p) in projects.iter().enumerate() {
            let name = p.name.clone();
            card = card.child(
                menu_item(ix, p.name.clone(), here.name() == Some(&p.name), cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.switch(Within::Project(name.clone()), cx)
                    }),
                ),
            );
        }
        let n = projects.len();
        card = card.child(menu_separator(cx)).child(
            menu_item(n, "All projects", here == Here::All, cx)
                .on_click(cx.listener(|this, _, _, cx| this.switch(Within::All, cx))),
        );
        if here.name().is_some() {
            card = card.child(menu_item(n + 1, "Project settings", false, cx).on_click(
                cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    navigate(Route::ProjectSettings, cx);
                }),
            ));
        }
        if session(cx).is_admin() {
            card = card.child(menu_separator(cx)).child(
                menu_item(n + 2, "New project…", false, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.open_dialog(cx))),
            );
        }
        let card = card.on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.menu = None;
            cx.notify();
        }));
        Some(floating(
            ("project-menu", opening),
            None,
            Anchor::TopLeft,
            card,
            cx,
        ))
    }
}

impl Render for ProjectPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.watching.is_none()
            && let Some(store) = crate::project::store(cx)
        {
            self.watching = Some(cx.observe(&store, |_, _, cx| cx.notify()));
        }
        let theme = theme(cx);
        let compact = match crate::views::sidebar::Layout::get(cx).sidebar {
            crate::views::sidebar::SidebarMode::Full => settings(cx).sidebar_collapsed,
            crate::views::sidebar::SidebarMode::Rail => true,
            crate::views::sidebar::SidebarMode::Drawer => false,
        };
        // Server pages belong to no project; the switcher keeps naming the last one, which
        // the project pages open in (D228).
        let label: SharedString = match here(cx) {
            Here::Project(p) => p.name.clone().into(),
            Here::All => "All projects".into(),
            Here::Nowhere => settings(cx)
                .last_project
                .clone()
                .map_or_else(|| "Projects".into(), Into::into),
        };
        let initial: SharedString = match here(cx) {
            Here::All => "*".into(),
            _ => label
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default()
                .into(),
        };
        let hover = theme.bg_elevated;
        let trigger = div()
            .id("project-picker")
            .h(px(CONTROL_HEIGHT - 2.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_color(theme.text_primary)
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
            .map(|t| {
                if compact {
                    t.w(px(CONTROL_HEIGHT - 2.0))
                        .justify_center()
                        .border_1()
                        .border_color(theme.border_primary)
                        .child(initial)
                } else {
                    t.w_full()
                        .px(px(6.0))
                        .text_size(px(13.0))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .child(Icon::ChevronDown.svg(10.0, theme.text_secondary))
                }
            });
        div()
            .relative()
            .child(trigger)
            .children(self.render_menu(cx))
    }
}

/// What the New project dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewProjectEvent {
    /// Created the project with this name.
    Created(String),
    Closed,
}

/// Creates a project: a name and an optional description.
pub struct NewProject {
    name: Entity<Input>,
    description: Entity<Input>,
    error: Option<SharedString>,
    creating: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewProjectEvent> for NewProject {}

impl NewProject {
    fn new(cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| Input::new("name, such as flight-sw", cx));
        let description = cx.new(|cx| Input::new("description (optional)", cx));
        fn submit(
            this: &mut NewProject,
            _: Entity<Input>,
            e: &InputEvent,
            cx: &mut Context<NewProject>,
        ) {
            match e {
                InputEvent::Submitted => this.create(cx),
                InputEvent::Cancelled => cx.emit(NewProjectEvent::Closed),
                _ => {}
            }
        }
        Self {
            _subscriptions: vec![
                cx.subscribe(&name, submit),
                cx.subscribe(&description, submit),
            ],
            name,
            description,
            error: None,
            creating: false,
        }
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        if self.creating {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        let description = self.description.read(cx).text().trim().to_owned();
        let body = CreateProject {
            name: name.clone(),
            description: (!description.is_empty()).then_some(description),
            metadata: Default::default(),
            id_token_sub: None,
        };
        self.creating = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client.projects().create(&body).await;
            this.update(cx, |this, cx| {
                this.creating = false;
                match result {
                    Ok(_) => cx.emit(NewProjectEvent::Created(name)),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for NewProject {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div()
            .w(crate::views::common::dialog_width(380.0, window))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(heading("Name", cx))
            .child(self.name.clone())
            .child(heading("Description", cx))
            .child(self.description.clone())
            .child(div().text_color(muted(cx)).child(
                "Names are lowercase letters, digits, '.', '_' and '-'. They can't change later.",
            ))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let label = if self.creating {
            "Creating…"
        } else {
            "Create"
        };
        Modal::new("New project")
            .child(body)
            .action(
                DialogButton::new("project-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(NewProjectEvent::Closed))),
            )
            .action(
                DialogButton::new("project-create", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(NewProjectEvent::Closed)))
    }
}

/// `/projects/{p}/settings`: the project's description and metadata, the description editable
/// by admins.
pub struct ProjectPage {
    description: Entity<Input>,
    saving: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let text = match here(cx) {
            Here::Project(p) => p.spec.description.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let description = cx.new(|cx| {
            let mut input = Input::new("what the project is for", cx);
            input.set_text(text, cx);
            input
        });
        let sub = cx.subscribe(&description, |this, _, e: &InputEvent, cx| {
            if *e == InputEvent::Submitted {
                this.save(cx);
            }
        });
        Self {
            description,
            saving: false,
            error: None,
            _subscriptions: vec![sub, cx.observe_global::<Here>(|_, cx| cx.notify())],
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (Here::Project(project), Some(client)) =
            (here(cx).clone(), session(cx).client().cloned())
        else {
            return;
        };
        let text = self.description.read(cx).text().trim().to_owned();
        let mut put = Put::from(&project);
        put.spec.description = (!text.is_empty()).then_some(text);
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client
                .projects()
                .update(&metor_ci_types::Object {
                    spec: put.spec,
                    ..project
                })
                .await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(p) => crate::project::set(Here::Project(p), cx),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ProjectPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Here::Project(project) = here(cx).clone() else {
            return div();
        };
        let admin = session(cx).is_admin();
        let description = if admin {
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(div().flex_1().child(self.description.clone()))
                .child(if self.saving {
                    button("project-save", "Saving…", cx)
                } else {
                    primary_button("project-save", "Save", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                })
        } else {
            div().child(
                project
                    .spec
                    .description
                    .clone()
                    .unwrap_or_else(|| "—".to_owned()),
            )
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(
                card(cx)
                    .child(heading("Description", cx))
                    .child(description)
                    .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0)))),
            )
            .child(
                card(cx)
                    .child(field("Id", format!("#{}", project.id), cx))
                    .children(metadata::card(
                        "project-meta",
                        &[metadata::Level::own(&project.spec.metadata)],
                        &[],
                        cx,
                    ))
                    .when(project.spec.metadata.is_empty(), |c| {
                        c.child(div().text_color(muted(cx)).child(
                            "No metadata. Set it with `metor-ci project create -m KEY=VALUE`.",
                        ))
                    }),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(crate::views::common::page_header(project.name.clone(), cx))
            .child(body)
    }
}
