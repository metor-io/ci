//! The dialog for creating and editing role bindings.

use gpui::{
    App, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{CreateRoleBinding, Ref};
use metor_ci_types::validate::validate_role_binding_create;
use metor_ci_types::{
    Grant, GrantRole, IdentityProviderId, Object, Operation, ResourceKind, Right, RoleBinding,
    Subject,
};
use metor_gpui::{DialogButton, Modal, StateTone};

use super::{FormEvent, ProviderChoice};
use crate::session::{Session, session};
use crate::views::common::{button, error_message, heading, muted, primary_button, selector};
use crate::views::input::Input;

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
    ("run", Operation::Run),
    ("submit", Operation::Submit),
];
const RESOURCES: &[(&str, ResourceKind)] = &[
    ("job", ResourceKind::Job),
    ("runner", ResourceKind::Runner),
    ("queue", ResourceKind::Queue),
    ("spec", ResourceKind::JobSpec),
    ("webhook", ResourceKind::Webhook),
    ("artifact", ResourceKind::Artifact),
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
            name: cx.new(|cx| Input::new("e.g. platform-team", cx)),
            subject_kind: SubjectKind::Group,
            subject: cx.new(|cx| Input::new("Group ID, org/team, username, or email", cx)),
            when: cx.new(|cx| Input::new("Optional Starlark expression", cx)),
            role: Some(GrantRole::User),
            rights: Vec::new(),
            description: cx.new(|cx| Input::new("Optional", cx)),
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
        let name = cx.new(|cx| Input::new("All, or glob (e.g. bench-*)", cx));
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
        if self.saving {
            return;
        }
        let Some((name, spec)) = self.spec(cx) else {
            self.error = Some("Select an identity provider.".into());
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
                button("right-add", "Add right", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.add_right(None, cx))),
            ),
        )
    }
}

impl Render for BindingForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .w(crate::views::common::dialog_width(480.0, window))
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
            .child(heading("Subject", cx))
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
                        "Enter a GitHub username or numeric user ID. The numeric ID is stored so \
                         username changes do not affect access.",
                    ))
                },
            )
            .child(heading("Condition", cx))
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
                    .child("Grant additional permissions for specific operations and resources."),
            )
            .child(self.rights_editor(cx))
            .child(heading("Description", cx))
            .child(self.description.clone())
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let label = if self.saving { "Saving" } else { "Save" };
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
