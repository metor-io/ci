//! The dialogs that create and edit role bindings and identity providers, and set a provider's
//! client secret (plan 10 §7).
//!
//! Each is its own entity that renders as a [`Modal`] and tells its owner when it is done. The
//! owner renders it as the last child of a `relative()` root.

use gpui::{
    App, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{CreateIdentityProvider, CreateRoleBinding, Ref};
use metor_ci_types::validate::{validate_identity_provider_create, validate_role_binding_create};
use metor_ci_types::{
    Grant, GrantRole, IdentityProvider, IdentityProviderId, Object, Operation, ProviderKind,
    ResourceKind, Right, RoleBinding, Subject,
};
use metor_gpui::{DialogButton, Modal, StateTone, theme};

use crate::session::{Session, session};
use crate::views::common::{button, error_message, heading, muted, primary_button, selector};
use crate::views::input::Input;

/// An identity provider a binding can name.
#[derive(Clone, Debug)]
pub struct ProviderChoice {
    pub id: IdentityProviderId,
    pub name: String,
    /// GitHub providers take a login for a user subject.
    pub github: bool,
}

impl From<&Object<IdentityProvider>> for ProviderChoice {
    fn from(p: &Object<IdentityProvider>) -> Self {
        Self {
            id: p.id,
            name: p.name.clone(),
            github: matches!(p.spec.kind, ProviderKind::Github { .. }),
        }
    }
}

/// What a form tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// Saved; carries the object's name.
    Saved(String),
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubjectKind {
    Group,
    User,
    Email,
}

const SUBJECT_KINDS: &[(&str, SubjectKind)] = &[
    ("Group", SubjectKind::Group),
    ("User", SubjectKind::User),
    ("Email", SubjectKind::Email),
];
const ROLES: &[(&str, Option<GrantRole>)] = &[
    ("No role", None),
    ("User", Some(GrantRole::User)),
    ("Admin", Some(GrantRole::Admin)),
];
const OPS: &[(&str, Operation)] = &[
    ("read", Operation::Read),
    ("create", Operation::Create),
    ("update", Operation::Update),
    ("delete", Operation::Delete),
    ("watch", Operation::Watch),
    ("logs", Operation::LogsRead),
];
const RESOURCES: &[(&str, ResourceKind)] = &[
    ("job", ResourceKind::Job),
    ("runner", ResourceKind::Runner),
    ("queue", ResourceKind::Queue),
    ("webhook", ResourceKind::Webhook),
];

/// One right being edited.
struct RightRow {
    op: Operation,
    resource: ResourceKind,
    /// The name glob; empty means every object.
    name: Entity<Input>,
}

/// Creates or edits a role binding: who (a group, user id or email of one provider), an
/// optional `when`, and what it grants.
pub struct BindingForm {
    editing: Option<Object<RoleBinding>>,
    providers: Vec<ProviderChoice>,
    provider: Option<IdentityProviderId>,
    name: Entity<Input>,
    subject_kind: SubjectKind,
    subject: Entity<Input>,
    when: Entity<Input>,
    role: Option<GrantRole>,
    rights: Vec<RightRow>,
    description: Entity<Input>,
    error: Option<SharedString>,
    saving: bool,
}

impl EventEmitter<FormEvent> for BindingForm {}

impl BindingForm {
    /// A form for a new binding, optionally for one provider and subject (from a sign-in).
    pub fn new(
        providers: Vec<ProviderChoice>,
        provider: Option<IdentityProviderId>,
        subject: Option<Subject>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut form = Self {
            editing: None,
            provider: provider.or_else(|| providers.first().map(|p| p.id)),
            providers,
            name: cx.new(|cx| Input::new("name, such as platform-team", cx)),
            subject_kind: SubjectKind::Group,
            subject: cx.new(|cx| Input::new("group id, org/team, user, or email", cx)),
            when: cx.new(|cx| Input::new("optional, such as claims.tid == '…'", cx)),
            role: Some(GrantRole::User),
            rights: Vec::new(),
            description: cx.new(|cx| Input::new("optional", cx)),
            error: None,
            saving: false,
        };
        if let Some(s) = subject {
            form.set_subject(&s, cx);
        }
        form
    }

    /// A form editing `binding`. Its name and provider are fixed.
    pub fn edit(
        binding: Object<RoleBinding>,
        providers: Vec<ProviderChoice>,
        cx: &mut Context<Self>,
    ) -> Self {
        let provider = match binding.spec.provider {
            Ref::Id(id) => Some(id),
            Ref::Name(_) => None,
        };
        let mut form = Self::new(providers, provider, Some(binding.spec.subject.clone()), cx);
        form.name
            .update(cx, |i, cx| i.set_text(binding.name.clone(), cx));
        if let Some(w) = &binding.spec.when {
            form.when.update(cx, |i, cx| i.set_text(w.clone(), cx));
        }
        if let Some(d) = &binding.spec.description {
            form.description
                .update(cx, |i, cx| i.set_text(d.clone(), cx));
        }
        form.role = binding.spec.grant.role;
        for r in &binding.spec.grant.rights {
            form.add_right(Some(r), cx);
        }
        form.editing = Some(binding);
        form
    }

    fn set_subject(&mut self, s: &Subject, cx: &mut Context<Self>) {
        let (kind, value) = match s {
            Subject::Group { id } => (SubjectKind::Group, id),
            Subject::User {
                login: Some(login), ..
            } => (SubjectKind::User, login),
            Subject::User { id, .. } => (SubjectKind::User, id),
            Subject::Email { email } => (SubjectKind::Email, email),
        };
        self.subject_kind = kind;
        self.subject
            .update(cx, |i, cx| i.set_text(value.clone(), cx));
    }

    fn add_right(&mut self, from: Option<&Right>, cx: &mut Context<Self>) {
        let name = cx.new(|cx| Input::new("all, or a glob like bench-*", cx));
        if let Some(n) = from.and_then(|r| r.name.clone()) {
            name.update(cx, |i, cx| i.set_text(n, cx));
        }
        self.rights.push(RightRow {
            op: from.map_or(Operation::Read, |r| r.op),
            resource: from.map_or(ResourceKind::Job, |r| r.resource),
            name,
        });
        cx.notify();
    }

    /// Whether the chosen provider is a GitHub one.
    fn github(&self) -> bool {
        self.providers
            .iter()
            .any(|p| Some(p.id) == self.provider && p.github)
    }

    /// A user subject from what was typed. For GitHub, digits are a user id and anything else a
    /// login the server looks up, unless it is the login the binding already has.
    fn user_subject(&self, value: String) -> Subject {
        if !self.github() || value.bytes().all(|b| b.is_ascii_digit()) {
            return Subject::User {
                id: value,
                login: None,
            };
        }
        if let Some(Object {
            spec:
                RoleBinding {
                    subject:
                        Subject::User {
                            id,
                            login: Some(login),
                        },
                    ..
                },
            ..
        }) = &self.editing
            && *login == value
        {
            return Subject::User {
                id: id.clone(),
                login: Some(value),
            };
        }
        Subject::User {
            id: String::new(),
            login: Some(value),
        }
    }

    /// The binding the fields describe.
    fn spec(&self, cx: &App) -> Option<(String, RoleBinding)> {
        let text = |i: &Entity<Input>| i.read(cx).text().trim().to_string();
        let optional = |s: String| (!s.is_empty()).then_some(s);
        let value = text(&self.subject);
        let subject = match self.subject_kind {
            SubjectKind::Group => Subject::Group { id: value },
            SubjectKind::User => self.user_subject(value),
            SubjectKind::Email => Subject::Email { email: value },
        };
        let rights = self
            .rights
            .iter()
            .map(|r| Right {
                op: r.op,
                resource: r.resource,
                name: optional(text(&r.name)),
            })
            .collect();
        let spec = RoleBinding {
            provider: Ref::Id(self.provider?),
            subject,
            when: optional(text(&self.when)),
            grant: Grant {
                role: self.role,
                rights,
            },
            description: optional(text(&self.description)),
        };
        Some((text(&self.name), spec))
    }

    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        let Some((name, spec)) = self.spec(cx) else {
            self.error = Some("Pick an identity provider first.".into());
            cx.notify();
            return;
        };
        if let Err(e) = validate_role_binding_create(&name, &spec) {
            self.error = Some(
                e.violations
                    .iter()
                    .map(|v| v.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let editing = self.editing.clone();
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match editing {
                Some(current) => client
                    .role_bindings()
                    .retry_on_conflict_from(current, |b| {
                        b.spec = spec.clone();
                        Ok(metor_ci_client::Mutate::Write)
                    })
                    .await
                    .map(|b| b.name),
                None => {
                    let body = CreateRoleBinding {
                        name,
                        provider: spec.provider.clone(),
                        subject: spec.subject.clone(),
                        when: spec.when.clone(),
                        grant: spec.grant.clone(),
                        description: spec.description.clone(),
                    };
                    client.role_bindings().create(&body).await.map(|b| b.name)
                }
            };
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(name) => cx.emit(FormEvent::Saved(name)),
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

    /// Fills the name and a group subject, and adds one right, as a person would.
    #[cfg(test)]
    pub(crate) fn fill(&mut self, name: &str, group: &str, right: Right, cx: &mut Context<Self>) {
        self.name.update(cx, |i, cx| i.set_text(name, cx));
        self.subject_kind = SubjectKind::Group;
        self.subject.update(cx, |i, cx| i.set_text(group, cx));
        self.add_right(Some(&right), cx);
    }

    /// The error shown, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn rights_editor(&self, cx: &mut Context<Self>) -> gpui::Div {
        let this = cx.entity().downgrade();
        let list = self.rights.iter().enumerate().fold(
            div().flex().flex_col().gap(px(6.0)),
            |list, (i, r)| {
                let (pick_op, pick_res) = (this.clone(), this.clone());
                list.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(selector(
                            ("right-op", i),
                            OPS,
                            r.op,
                            move |op, cx| {
                                pick_op
                                    .update(cx, |f, cx| {
                                        f.rights[i].op = op;
                                        cx.notify();
                                    })
                                    .ok();
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .items_center()
                                .child(selector(
                                    ("right-resource", i),
                                    RESOURCES,
                                    r.resource,
                                    move |res, cx| {
                                        pick_res
                                            .update(cx, |f, cx| {
                                                f.rights[i].resource = res;
                                                cx.notify();
                                            })
                                            .ok();
                                    },
                                    cx,
                                ))
                                .child(div().flex_1().child(r.name.clone()))
                                .child(button(("right-remove", i), "Remove", cx).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.rights.remove(i);
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            },
        );
        list.child(
            div().child(
                button("right-add", "Add a right", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.add_right(None, cx))),
            ),
        )
    }
}

impl Render for BindingForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let (pick_kind, pick_role) = (this.clone(), this);
        let title = match &self.editing {
            Some(b) => format!("Edit role binding {}", b.name),
            None => "New role binding".into(),
        };
        let providers = self.providers.iter().fold(
            div().flex().flex_row().flex_wrap().gap(px(6.0)),
            |row, ProviderChoice { id, name, .. }| {
                let id = *id;
                let chosen = self.provider == Some(id);
                let b = if chosen {
                    primary_button(("binding-provider", id.0 as usize), name.clone(), cx)
                } else {
                    button(("binding-provider", id.0 as usize), name.clone(), cx)
                };
                row.child(b.when(self.editing.is_none(), |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        this.provider = Some(id);
                        cx.notify();
                    }))
                }))
            },
        );
        let body = div()
            .id("binding-form")
            .w(px(480.0))
            .max_h(px(560.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .when(self.editing.is_none(), |c| {
                c.child(heading("Name", cx)).child(self.name.clone())
            })
            .child(heading("Provider", cx))
            .child(providers)
            .child(heading("Who", cx))
            .child(selector(
                "binding-subject-kind",
                SUBJECT_KINDS,
                self.subject_kind,
                move |k, cx| {
                    pick_kind
                        .update(cx, |f, cx| {
                            f.subject_kind = k;
                            cx.notify();
                        })
                        .ok();
                },
                cx,
            ))
            .child(self.subject.clone())
            .when(
                self.subject_kind == SubjectKind::User && self.github(),
                |c| {
                    c.child(div().text_color(muted(cx)).child(
                        "A GitHub login or numeric user id. The binding keeps the id, so a renamed \
                     login can't be taken over.",
                    ))
                },
            )
            .child(heading("Only when", cx))
            .child(self.when.clone())
            .child(heading("Role", cx))
            .child(selector(
                "binding-role",
                ROLES,
                self.role,
                move |r, cx| {
                    pick_role
                        .update(cx, |f, cx| {
                            f.role = r;
                            cx.notify();
                        })
                        .ok();
                },
                cx,
            ))
            .child(heading("Rights", cx))
            .child(
                div()
                    .text_color(muted(cx))
                    .child("Rights add to the role, one operation on one kind of object."),
            )
            .child(self.rights_editor(cx))
            .child(heading("Description", cx))
            .child(self.description.clone())
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let label = if self.saving { "Saving…" } else { "Save" };
        Modal::new(title)
            .child(body)
            .action(
                DialogButton::new("binding-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed))),
            )
            .action(
                DialogButton::new("binding-save", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Oidc,
    Entra,
    Github,
}

const KINDS: &[(&str, Kind)] = &[
    ("OIDC", Kind::Oidc),
    ("Entra ID", Kind::Entra),
    ("GitHub", Kind::Github),
];

/// Adds an identity provider: its kind and URLs, the client registered with it, and optionally
/// its client secret.
pub struct ProviderForm {
    kind: Kind,
    name: Entity<Input>,
    display_name: Entity<Input>,
    client_id: Entity<Input>,
    /// The issuer (OIDC), tenant id (Entra) or API URL (GitHub Enterprise).
    location: Entity<Input>,
    groups_claim: Entity<Input>,
    secret: Entity<Input>,
    error: Option<SharedString>,
    saving: bool,
}

impl EventEmitter<FormEvent> for ProviderForm {}

impl ProviderForm {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            kind: Kind::Oidc,
            name: cx.new(|cx| Input::new("name, used in URLs: corp", cx)),
            display_name: cx.new(|cx| Input::new("the button: Corp SSO", cx)),
            client_id: cx.new(|cx| Input::new("client id", cx)),
            location: cx.new(|cx| Input::new("https://id.example.com", cx)),
            groups_claim: cx.new(|cx| Input::new("optional, such as groups", cx)),
            secret: cx.new(|cx| Input::new("client secret (can be set later)", cx)),
            error: None,
            saving: false,
        }
    }

    fn body(&self, cx: &App) -> CreateIdentityProvider {
        let text = |i: &Entity<Input>| i.read(cx).text().trim().to_string();
        let optional = |s: String| (!s.is_empty()).then_some(s);
        let kind = match self.kind {
            Kind::Oidc => ProviderKind::Oidc {
                issuer: text(&self.location),
                groups_claim: optional(text(&self.groups_claim)),
            },
            Kind::Entra => ProviderKind::Entra {
                tenant: text(&self.location),
                authority: None,
                graph_url: None,
            },
            Kind::Github => ProviderKind::Github {
                api_url: optional(text(&self.location)),
            },
        };
        CreateIdentityProvider {
            name: text(&self.name),
            kind,
            display_name: text(&self.display_name),
            client_id: text(&self.client_id),
            enabled: true,
            default_grant: None,
            extra_scopes: Vec::new(),
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let body = self.body(cx);
        let (name, spec) = body.clone().into_parts();
        if let Err(e) = validate_identity_provider_create(&name, &spec) {
            self.error = Some(
                e.violations
                    .iter()
                    .map(|v| format!("{}: {}", v.path.trim_start_matches('/'), v.message))
                    .collect::<Vec<_>>()
                    .join("; ")
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let secret = self.secret.read(cx).text().trim().to_string();
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let api = client.identity_providers();
            let mut result = api.create(&body).await;
            if let (Ok(p), false) = (&result, secret.is_empty()) {
                result = api.set_secret(Ref::Id(p.id), &secret).await;
            }
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(p) => cx.emit(FormEvent::Saved(p.name)),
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

impl Render for ProviderForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let location = match self.kind {
            Kind::Oidc => "Issuer URL",
            Kind::Entra => "Tenant id",
            Kind::Github => "API URL (GitHub Enterprise only)",
        };
        let body =
            div()
                .w(px(480.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(selector(
                    "provider-kind",
                    KINDS,
                    self.kind,
                    move |k, cx| {
                        this.update(cx, |f, cx| {
                            f.kind = k;
                            cx.notify();
                        })
                        .ok();
                    },
                    cx,
                ))
                .child(heading("Name", cx))
                .child(self.name.clone())
                .child(heading("Button label", cx))
                .child(self.display_name.clone())
                .child(heading(location, cx))
                .child(self.location.clone())
                .when(self.kind == Kind::Oidc, |c| {
                    c.child(heading("Groups claim", cx))
                        .child(self.groups_claim.clone())
                })
                .child(heading("Client id", cx))
                .child(self.client_id.clone())
                .child(heading("Client secret", cx))
                .child(self.secret.clone())
                .child(div().text_color(theme(cx).text_tertiary).child(
                    "Register the callback URL shown on the provider's page with the provider.",
                ))
                .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let label = if self.saving {
            "Adding…"
        } else {
            "Add provider"
        };
        Modal::new("New identity provider")
            .child(body)
            .action(
                DialogButton::new("provider-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed))),
            )
            .action(
                DialogButton::new("provider-save", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)))
    }
}

/// Sets a provider's client secret.
pub struct SecretForm {
    provider: IdentityProviderId,
    secret: Entity<Input>,
    error: Option<SharedString>,
}

impl EventEmitter<FormEvent> for SecretForm {}

impl SecretForm {
    pub fn new(provider: IdentityProviderId, cx: &mut Context<Self>) -> Self {
        Self {
            provider,
            secret: cx.new(|cx| Input::new("client secret", cx)),
            error: None,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let secret = self.secret.read(cx).text().trim().to_string();
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        if secret.is_empty() {
            return;
        }
        let id = self.provider;
        cx.spawn(async move |this, cx| {
            let result = client
                .identity_providers()
                .set_secret(Ref::Id(id), &secret)
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(p) => cx.emit(FormEvent::Saved(p.name)),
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

impl Render for SecretForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Modal::new("Set the client secret")
            .child(
                div()
                    .w(px(420.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(self.secret.clone())
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child("It is stored on the server and never shown again."),
                    )
                    .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0)))),
            )
            .action(
                DialogButton::new("secret-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed))),
            )
            .action(
                DialogButton::new("secret-save", "Save", Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)))
    }
}
