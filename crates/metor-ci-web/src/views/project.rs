//! Projects in the GUI (plan 17 §7, D166): the selector at the top of the sidebar, the New
//! project dialog, and a project's settings page, with its ID token subject (plan 23 §7).

use gpui::{
    Anchor, App, Context, Entity, EventEmitter, IntoElement, MouseDownEvent, Render, SharedString,
    Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::{CreateProject, Put};
use metor_ci_types::id_token::{
    IdTokenClaims, RUN_ARGS_PREFIX, RootTrigger, RunClaims, RunTriggerKind, RunnerScope,
    SUB_CLAIM_KEYS,
};
use metor_ci_types::validate::validate_sub_template;
use metor_ci_types::{JobId, JobSpecId, Object, Project, RunnerId};
use metor_gpui::menu::{floating, menu_card, menu_heading, menu_item, menu_separator, menu_switch};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Icon, Modal, StateTone, theme};

use crate::app::{current, navigate, navigate_in};
use crate::project::{Here, Projects, here};
use crate::route::{Route, Within};
use crate::session::{Session, session};
use crate::settings::settings;
use crate::views::common::{
    TEXT, button, card, error_message, field, heading, menu_button, muted, primary_button,
};
use crate::views::dropdown::OpenMenu;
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
        let compact = crate::views::sidebar::Layout::get(cx).sidebar_compact;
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
        let hover = theme.bg_primary;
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
                        .text_size(px(TEXT))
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

/// `/projects/{p}/settings`: the project's description, metadata and ID token subject, the
/// description and subject editable by admins.
pub struct ProjectPage {
    description: Entity<Input>,
    saving: bool,
    error: Option<SharedString>,
    /// The ID token subject template, as comma-separated claim keys.
    sub: Entity<Input>,
    /// The menu of claims to put in it.
    claims: OpenMenu<()>,
    sub_saving: bool,
    sub_error: Option<SharedString>,
    issuer: Issuer,
    _fetch_issuer: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Whether the server issues ID tokens, from its discovery document.
#[derive(Clone, Debug, PartialEq)]
enum Issuer {
    Loading,
    On(String),
    Off,
}

/// The claim keys in a template field: comma-separated, blanks dropped.
fn template_keys(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Claims for the subject preview: the project's own, and example values for a job of run #12
/// of spec `deploy`, started by webhook `push` with `branch = main`.
fn example_claims(project: &Object<Project>, issuer: &str) -> IdTokenClaims {
    IdTokenClaims {
        iss: issuer.to_owned(),
        sub: String::new(),
        aud: IdTokenClaims::default_audience(issuer, &project.name),
        iat: 0,
        nbf: 0,
        exp: 0,
        jti: String::new(),
        project: project.name.clone(),
        project_id: project.id,
        job_id: JobId(4411),
        job_name: "deploy".into(),
        parent_job_id: Some(JobId(4402)),
        root_job_id: JobId(4400),
        trigger: RootTrigger::Webhook,
        trigger_name: Some("push".into()),
        trigger_id: Some(7),
        created_by: Some("webhook:7".into()),
        run: Some(RunClaims {
            spec: "deploy".into(),
            spec_id: JobSpecId(340),
            spec_revision: 3,
            run_number: 12,
            run_trigger: RunTriggerKind::Webhook,
            run_args: [("branch".to_owned(), serde_json::json!("main"))]
                .into_iter()
                .collect(),
        }),
        runner_name: "runner-1".into(),
        runner_id: RunnerId(3),
        runner_scope: RunnerScope::Global,
    }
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
        let template = match here(cx) {
            Here::Project(p) => p.spec.id_token_sub.clone().unwrap_or_default().join(", "),
            _ => String::new(),
        };
        let sub_input = cx.new(|cx| {
            let mut input = Input::new("project, spec, trigger (the default)", cx);
            input.set_text(template, cx);
            input
        });
        let sub = cx.subscribe(&description, |this, _, e: &InputEvent, cx| {
            if *e == InputEvent::Submitted {
                this.save(cx);
            }
        });
        let template_sub = cx.subscribe(&sub_input, |this, _, e: &InputEvent, cx| match e {
            InputEvent::Submitted => this.save_sub(cx),
            InputEvent::Changed => cx.notify(),
            _ => {}
        });
        let fetch_issuer = match session(cx).client().cloned() {
            Some(client) => cx.spawn(async move |this, cx| {
                let issuer = match client.openid_configuration().await {
                    Ok(doc) => Issuer::On(doc.issuer),
                    Err(_) => Issuer::Off,
                };
                this.update(cx, |this, cx| {
                    this.issuer = issuer;
                    cx.notify();
                })
                .ok();
            }),
            None => Task::ready(()),
        };
        Self {
            description,
            saving: false,
            error: None,
            sub: sub_input,
            claims: OpenMenu::default(),
            sub_saving: false,
            sub_error: None,
            issuer: Issuer::Loading,
            _fetch_issuer: fetch_issuer,
            _subscriptions: vec![
                sub,
                template_sub,
                cx.observe_global::<Here>(|_, cx| cx.notify()),
            ],
        }
    }

    /// The subject the template field would give, against the preview's example values: `None`
    /// while the issuer loads, when the server issues no tokens, or when the template is invalid.
    pub fn subject_preview(&self, cx: &App) -> Option<String> {
        let (Issuer::On(issuer), Here::Project(project)) = (&self.issuer, here(cx)) else {
            return None;
        };
        let keys = template_keys(self.sub.read(cx).text());
        if !keys.is_empty() && !validate_sub_template(&keys).is_empty() {
            return None;
        }
        let claims = example_claims(project, issuer);
        Some(claims.subject((!keys.is_empty()).then_some(keys.as_slice())))
    }

    /// Whether the server answered that it issues no ID tokens.
    pub fn id_tokens_off(&self) -> bool {
        self.issuer == Issuer::Off
    }

    /// Adds `key` to the template, or removes it when it's there.
    pub fn toggle_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let mut keys = template_keys(self.sub.read(cx).text());
        match keys.iter().position(|k| k == key) {
            Some(ix) => {
                keys.remove(ix);
            }
            None => keys.push(key.to_owned()),
        }
        self.sub
            .update(cx, |input, cx| input.set_text(keys.join(", "), cx));
        cx.notify();
    }

    /// Saves the template; an empty field goes back to the default subject.
    pub fn save_sub(&mut self, cx: &mut Context<Self>) {
        let (Here::Project(project), Some(client)) =
            (here(cx).clone(), session(cx).client().cloned())
        else {
            return;
        };
        let keys = template_keys(self.sub.read(cx).text());
        if let Some(v) = validate_sub_template(&keys)
            .into_iter()
            .next()
            .filter(|_| !keys.is_empty())
        {
            self.sub_error = Some(v.message.into());
            cx.notify();
            return;
        }
        let mut put = Put::from(&project);
        put.spec.id_token_sub = (!keys.is_empty()).then_some(keys);
        self.sub_saving = true;
        self.sub_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client
                .projects()
                .update(&Object {
                    spec: put.spec,
                    ..project
                })
                .await;
            this.update(cx, |this, cx| {
                this.sub_saving = false;
                match result {
                    Ok(p) => crate::project::set(Here::Project(p), cx),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.sub_error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The ID tokens card: the issuer, the default audience, and the subject template with a
    /// live preview against example values.
    fn id_token_card(
        &self,
        project: &Object<Project>,
        admin: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let card = card(cx).child(heading("ID tokens", cx));
        let issuer = match &self.issuer {
            Issuer::Loading => return card.child(div().text_color(muted(cx)).child("Loading…")),
            Issuer::Off => {
                return card.child(div().text_color(muted(cx)).child(
                    "This server doesn't issue ID tokens. An admin configures [server.oidc] to let \
                     jobs trade them for cloud credentials.",
                ));
            }
            Issuer::On(issuer) => issuer.clone(),
        };
        let theme = theme(cx);
        let text = self.sub.read(cx).text().to_owned();
        let keys = template_keys(&text);
        let problem = (!keys.is_empty())
            .then(|| validate_sub_template(&keys).into_iter().next())
            .flatten();
        let claims = example_claims(project, &issuer);
        let preview = match &problem {
            Some(v) => div()
                .text_color(theme.state_color(StateTone::Failure))
                .child(v.message.clone()),
            None => div()
                .text_color(theme.text_primary)
                .child(claims.subject((!keys.is_empty()).then_some(keys.as_slice()))),
        };
        let saved = project.spec.id_token_sub.clone().unwrap_or_default();
        let editor = if admin {
            let claims = self.claims.dropdown(
                (),
                |page: &mut Self| &mut page.claims,
                menu_button("sub-claims", None, "Claims", cx),
                |cx| {
                    let row = |(ix, key): (usize, &&'static str)| {
                        let key = *key;
                        menu_switch(ix, key, keys.iter().any(|k| k == key), cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_key(key, cx)))
                            .into_any_element()
                    };
                    SUB_CLAIM_KEYS.iter().enumerate().map(row).collect()
                },
                cx,
            );
            let dirty = keys != saved;
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(div().flex_1().child(self.sub.clone()))
                        .child(claims)
                        .child(if self.sub_saving {
                            button("sub-save", "Saving…", cx)
                        } else if dirty && problem.is_none() {
                            primary_button("sub-save", "Save", cx)
                                .on_click(cx.listener(|this, _, _, cx| this.save_sub(cx)))
                        } else {
                            crate::views::common::disabled_button("sub-save", "Save", cx)
                        }),
                )
                .child(div().text_color(muted(cx)).child(format!(
                    "Pick claims to add them in order, or type {RUN_ARGS_PREFIX}<name> for a \
                     run argument. Leave it empty for the default."
                )))
        } else {
            div().child(if saved.is_empty() {
                "Default: project, spec and trigger".to_owned()
            } else {
                saved.join(", ")
            })
        };
        card.child(field("Issuer", issuer.clone(), cx))
            .child(field(
                "Default audience",
                IdTokenClaims::default_audience(&issuer, &project.name),
                cx,
            ))
            .child(heading("Subject", cx))
            .child(editor)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(div().text_color(muted(cx)).child(
                        "Preview, for a job of run #12 of spec deploy, started by webhook push \
                         with branch main:",
                    ))
                    .child(preview),
            )
            .children(
                self.sub_error
                    .clone()
                    .map(|e| error_message(e, cx).p(px(0.0))),
            )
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
            )
            .child(self.id_token_card(&project, admin, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(crate::views::common::page_header(project.name.clone(), cx))
            .child(body)
    }
}
