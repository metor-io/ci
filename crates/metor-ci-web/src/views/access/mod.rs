//! The Access section: identity providers, role bindings and sessions, and one
//! provider's page with its bindings and recent sign-ins. Everyone can look; admins change
//! things.

mod forms;
mod page;
mod provider;

use gpui::{App, Context, Div, Entity, IntoElement, div, prelude::*, px};
use metor_ci_types::api::Ref;
use metor_ci_types::{Grant, IdentityProvider, Object, ProviderKind, RoleBinding, Subject};
use metor_gpui::{Modal, StateTone, theme};

pub use self::forms::{BindingForm, FormEvent, ProviderChoice, ProviderForm, SecretForm};
pub use self::page::AccessPage;
pub use self::provider::ProviderPage;
use crate::store::Store;
use crate::views::common::{button, muted, tone_pill};

/// A grant in one line: `user + update queue "bench-*"`.
pub fn grant_summary(g: &Grant) -> String {
    let mut parts: Vec<String> = g.role.iter().map(|r| r.as_str().to_string()).collect();
    parts.extend(g.rights.iter().map(ToString::to_string));
    if parts.is_empty() {
        return "nothing".into();
    }
    parts.join(" + ")
}

pub(super) fn subject_label(s: &Subject) -> String {
    match s {
        Subject::User {
            id,
            login: Some(login),
        } => format!("user {login} ({id})"),
        Subject::User { id, .. } => format!("user {id}"),
        Subject::Email { email } => format!("email {email}"),
        Subject::Group { id } => format!("group {id}"),
    }
}

pub(super) fn kind_label(k: &ProviderKind) -> &'static str {
    match k {
        ProviderKind::Oidc { .. } => "OIDC",
        ProviderKind::Entra { .. } => "Entra ID",
        ProviderKind::Github { .. } => "GitHub",
    }
}

pub(super) fn status_pill(p: &Object<IdentityProvider>, cx: &App) -> Div {
    match (p.spec.enabled, p.spec.secret_set_at.is_some()) {
        (false, _) => tone_pill(StateTone::Idle, "disabled", cx),
        (true, false) => tone_pill(StateTone::Failure, "no secret", cx),
        (true, true) => tone_pill(StateTone::Success, "enabled", cx),
    }
}

pub(super) fn provider_names(store: &Store<IdentityProvider>) -> Vec<ProviderChoice> {
    store.items.iter().map(ProviderChoice::from).collect()
}

fn provider_of(providers: &[ProviderChoice], b: &RoleBinding) -> String {
    match &b.provider {
        Ref::Id(id) => providers
            .iter()
            .find(|p| p.id == *id)
            .map_or_else(|| format!("#{id}"), |p| p.name.clone()),
        Ref::Name(n) => n.clone(),
    }
}

/// A dialog open over an Access page.
pub(super) enum Dialog {
    Binding(Entity<BindingForm>),
    Provider(Entity<ProviderForm>),
    Secret(Entity<SecretForm>),
    /// Confirms deleting the binding.
    DeleteBinding(Object<RoleBinding>),
    /// Confirms deleting the provider.
    DeleteProvider(Object<IdentityProvider>),
}

/// A form that opens as one kind of [`Dialog`] and says when it is done.
pub(super) trait DialogForm: gpui::EventEmitter<FormEvent> + Sized + 'static {
    fn dialog(form: Entity<Self>) -> Dialog;
}

impl DialogForm for BindingForm {
    fn dialog(form: Entity<Self>) -> Dialog {
        Dialog::Binding(form)
    }
}

impl DialogForm for SecretForm {
    fn dialog(form: Entity<Self>) -> Dialog {
        Dialog::Secret(form)
    }
}

/// What both Access pages do with binding rows and forms.
pub(super) trait BindingActions: Sized + 'static {
    fn edit_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>);
    fn delete_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>);
}

/// A row of the role bindings list.
pub(super) fn binding_rows(
    id: &'static str,
    bindings: &[&Object<RoleBinding>],
    providers: &[ProviderChoice],
    admin: bool,
    cx: &mut Context<impl BindingActions>,
) -> Div {
    let theme = theme(cx);
    if bindings.is_empty() {
        return div()
            .text_color(muted(cx))
            .child("No role bindings configured.");
    }
    bindings
        .iter()
        .enumerate()
        .fold(div().flex().flex_col().gap(px(2.0)), |list, (i, b)| {
            let (edit, delete) = ((*b).clone(), (*b).clone());
            list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .min_h(px(30.0))
                    .px(px(8.0))
                    .child(
                        div()
                            .w(px(160.0))
                            .truncate()
                            .text_color(theme.text_primary)
                            .child(b.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(110.0))
                            .truncate()
                            .text_color(muted(cx))
                            .child(provider_of(providers, &b.spec)),
                    )
                    .child(
                        div()
                            .w(px(220.0))
                            .truncate()
                            .child(subject_label(&b.spec.subject)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(grant_summary(&b.spec.grant)),
                    )
                    .children(b.spec.when.clone().map(|w| {
                        div()
                            .text_color(muted(cx))
                            .truncate()
                            .child(format!("when {w}"))
                    }))
                    .when(admin, |row| {
                        row.child(button((id, i * 2), "Edit", cx).on_click(
                            cx.listener(move |this, _, _, cx| this.edit_binding(edit.clone(), cx)),
                        ))
                        .child(
                            button((id, i * 2 + 1), "Delete", cx).on_click(cx.listener(
                                move |this, _, _, cx| this.delete_binding(delete.clone(), cx),
                            )),
                        )
                    }),
            )
        })
}

/// The dialog over a page, as an element. `confirm` runs the confirmed deletion; `cancel`
/// closes the dialog.
pub(super) fn dialog_element<T: 'static>(
    dialog: &Option<Dialog>,
    confirm: impl Fn(&mut T, &mut Context<T>) + Copy + 'static,
    cancel: impl Fn(&mut T, &mut Context<T>) + Copy + 'static,
    cx: &mut Context<T>,
) -> Option<gpui::AnyElement> {
    Some(match dialog.as_ref()? {
        Dialog::Binding(f) => f.clone().into_any_element(),
        Dialog::Provider(f) => f.clone().into_any_element(),
        Dialog::Secret(f) => f.clone().into_any_element(),
        Dialog::DeleteBinding(b) => Modal::confirm(
            format!("Delete role binding {}?", b.name),
            "Existing sessions will keep their access until they expire or are revoked.",
            "Delete binding",
            StateTone::Failure,
            cx.listener(move |this, _, _, cx| confirm(this, cx)),
            cx.listener(move |this, _, _, cx| cancel(this, cx)),
        )
        .into_any_element(),
        Dialog::DeleteProvider(p) => Modal::confirm(
            format!("Delete identity provider {}?", p.name),
            "This deletes the client secret and sign-in history, and immediately revokes all \
             active sessions for this provider.",
            "Delete provider",
            StateTone::Failure,
            cx.listener(move |this, _, _, cx| confirm(this, cx)),
            cx.listener(move |this, _, _, cx| cancel(this, cx)),
        )
        .into_any_element(),
    })
}
