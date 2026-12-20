//! The dialog for setting an identity provider's client secret.

use gpui::{
    Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window, div, prelude::*, px,
};
use metor_ci_types::IdentityProviderId;
use metor_ci_types::api::Ref;
use metor_gpui::{DialogButton, Modal, StateTone};

use super::FormEvent;
use crate::session::{Session, session};
use crate::views::common::{error_message, muted};
use crate::views::input::Input;

/// Sets a provider's client secret.
pub struct SecretForm {
    provider: IdentityProviderId,
    secret: Entity<Input>,
    error: Option<SharedString>,
    saving: bool,
}

impl EventEmitter<FormEvent> for SecretForm {}

impl SecretForm {
    pub fn new(provider: IdentityProviderId, cx: &mut Context<Self>) -> Self {
        Self {
            provider,
            secret: cx.new(|cx| Input::new("Client secret", cx)),
            error: None,
            saving: false,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let secret = self.secret.read(cx).text().trim().to_string();
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        if secret.is_empty() {
            return;
        }
        let id = self.provider;
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client
                .identity_providers()
                .set_secret(Ref::Id(id), &secret)
                .await;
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

impl Render for SecretForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.saving { "Saving" } else { "Save" };
        Modal::new("Set client secret")
            .child(
                div()
                    .w(crate::views::common::dialog_width(420.0, window))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(self.secret.clone())
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child("The secret is stored on the server and will not be shown again."),
                    )
                    .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0)))),
            )
            .action(
                DialogButton::new("secret-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed))),
            )
            .action(
                DialogButton::new("secret-save", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)))
    }
}
