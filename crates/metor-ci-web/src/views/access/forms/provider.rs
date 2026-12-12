//! The dialog for adding an identity provider.

use gpui::{
    App, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{CreateIdentityProvider, Ref};
use metor_ci_types::validate::validate_identity_provider_create;
use metor_ci_types::{IdentityProviderId, ProviderKind};
use metor_gpui::{DialogButton, Modal, StateTone, theme};

use super::FormEvent;
use crate::session::{Session, session};
use crate::views::common::{error_message, heading, selector};
use crate::views::input::Input;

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
    /// Set when `create` succeeded but `set_secret` failed, so a retry only sets the secret.
    created: Option<(IdentityProviderId, String)>,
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
            created: None,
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
        if self.saving {
            return;
        }
        let secret = self.secret.read(cx).text().trim().to_string();
        let created = self.created.clone();
        let body = if created.is_none() {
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
            Some(body)
        } else {
            None
        };
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        self.saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let api = client.identity_providers();
            let created = match created {
                Some(pair) => Ok(pair),
                None => api
                    .create(&body.expect("validated body"))
                    .await
                    .map(|p| (p.id, p.name)),
            };
            let outcome = match created {
                Ok((id, name)) if !secret.is_empty() => match api.set_secret(Ref::Id(id), &secret).await {
                    Ok(p) => Ok(p.name),
                    Err(e) => Err((Some((id, name)), e)),
                },
                Ok((_, name)) => Ok(name),
                Err(e) => Err((None, e)),
            };
            this.update(cx, |this, cx| {
                this.saving = false;
                match outcome {
                    Ok(name) => cx.emit(FormEvent::Saved(name)),
                    Err((partial, e)) => {
                        if let Some(pair) = partial {
                            this.created = Some(pair);
                            if !Session::expire(&e, cx) {
                                this.error = Some(
                                    format!(
                                        "Provider was created, but setting the client secret failed: {e}. \
                                         Save again to retry setting the secret."
                                    )
                                    .into(),
                                );
                            }
                        } else if !Session::expire(&e, cx) {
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let location = match self.kind {
            Kind::Oidc => "Issuer URL",
            Kind::Entra => "Tenant id",
            Kind::Github => "API URL (GitHub Enterprise only)",
        };
        let body =
            div()
                .w(crate::views::common::dialog_width(480.0, window))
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
