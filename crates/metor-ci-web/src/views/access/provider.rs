//! `/access/providers/{name}`: one provider, its bindings, and its recent sign-ins.

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_client::Mutate;
use metor_ci_types::api::{
    IdentityProviderFilter, LoginAttempt, LoginOutcome, PageParams, Ref, RoleBindingFilter,
};
use metor_ci_types::{Code, IdentityProvider, Object, ProviderKind, RoleBinding, Subject};
use metor_gpui::{SelectableText, StateTone, theme};

use crate::views::menus::copyable;

use super::{
    BindingActions, BindingForm, Dialog, DialogForm, FormEvent, SecretForm, binding_rows,
    dialog_element, grant_summary, kind_label, provider_names, status_pill,
};
use crate::app::navigate;
use crate::route::{AccessTab, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, danger_button, error_message, field, heading, link, message, muted,
    tone_pill,
};

/// `/access/providers/{name}`: one provider, its bindings, and its recent sign-ins.
pub struct ProviderPage {
    name: String,
    providers: Entity<Store<IdentityProvider>>,
    bindings: Entity<Store<RoleBinding>>,
    attempts: Option<Vec<LoginAttempt>>,
    dialog: Option<Dialog>,
    dialog_sub: Option<Subscription>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ProviderPage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let providers = Stores::open(Scope::All(IdentityProviderFilter::default()), cx);
        let bindings = Stores::open(Scope::All(RoleBindingFilter::default()), cx);
        let subscriptions = vec![
            cx.observe(&providers, |this, _, cx| this.sync(cx)),
            cx.observe(&bindings, |_, _, cx| cx.notify()),
        ];
        let mut page = Self {
            name,
            providers,
            bindings,
            attempts: None,
            dialog: None,
            dialog_sub: None,
            error: None,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn provider<'a>(&self, cx: &'a App) -> Option<&'a Object<IdentityProvider>> {
        self.providers
            .read(cx)
            .items
            .iter()
            .find(|p| p.name == self.name || p.id.to_string() == self.name)
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.attempts.is_none() && session(cx).is_admin() && self.provider(cx).is_some() {
            self.attempts = Some(Vec::new());
            self.load_attempts(cx);
        }
        cx.notify();
    }

    fn load_attempts(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) = (
            session(cx).client().cloned(),
            self.provider(cx).map(|p| p.id),
        ) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client
                .identity_providers()
                .attempts(Ref::Id(id), &PageParams::default())
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => this.attempts = Some(list.items),
                    Err(e) => this.fail(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, e: metor_ci_client::Error, cx: &mut Context<Self>) {
        if !Session::expire(&e, cx) {
            self.error = Some(e.to_string().into());
        }
        cx.notify();
    }

    fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) = (
            session(cx).client().cloned(),
            self.provider(cx).map(|p| p.id),
        ) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client
                .identity_providers()
                .retry_on_conflict(id, |p| {
                    if p.spec.enabled == enabled {
                        return Ok(Mutate::Skip);
                    }
                    p.spec.enabled = enabled;
                    Ok(Mutate::Write)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.fail(e, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn open<T: DialogForm>(&mut self, form: Entity<T>, cx: &mut Context<Self>) {
        self.dialog_sub = Some(cx.subscribe(&form, |this, _, _: &FormEvent, cx| {
            this.dialog = None;
            this.dialog_sub = None;
            cx.notify();
        }));
        self.dialog = Some(T::dialog(form));
        cx.notify();
    }

    /// Opens a binding form for this provider, for `subject` when given.
    fn bind(&mut self, subject: Option<Subject>, cx: &mut Context<Self>) {
        let Some(id) = self.provider(cx).map(|p| p.id) else {
            return;
        };
        let providers = provider_names(self.providers.read(cx));
        let form = cx.new(|cx| BindingForm::new(providers, Some(id), subject, cx));
        self.open(form, cx);
    }

    fn confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        match self.dialog.take() {
            Some(Dialog::DeleteBinding(b)) => {
                cx.spawn(async move |this, cx| {
                    let result = client.role_bindings().delete_if(&b).await;
                    this.update(cx, |this, cx| {
                        if let Err(e) = result {
                            this.fail(e, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Some(Dialog::DeleteProvider(p)) => {
                cx.spawn(async move |this, cx| {
                    let result = client.identity_providers().delete_if(&p).await;
                    this.update(cx, |this, cx| match result {
                        Ok(()) => navigate(Route::Access(AccessTab::Providers), cx),
                        Err(e) if e.is(Code::ProviderInUse) => {
                            this.error = Some(
                                "Cannot delete this provider while role bindings still reference \
                                 it. Delete those bindings first."
                                    .into(),
                            );
                            cx.notify();
                        }
                        Err(e) => this.fail(e, cx),
                    })
                    .ok();
                })
                .detach();
            }
            other => self.dialog = other,
        }
        cx.notify();
    }

    /// Handles `escape`, which closes the dialog or the error.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && (self.dialog.is_some() || self.error.is_some()) {
            self.dialog = None;
            self.dialog_sub = None;
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }

    /// The page header: the provider's name, kind and status, and for admins enable, the
    /// secret and Delete.
    fn header(
        &self,
        p: &Object<IdentityProvider>,
        admin: bool,
        cx: &mut Context<Self>,
    ) -> metor_gpui::PageHeader {
        let theme = theme(cx);
        let enabled = p.spec.enabled;
        let has_secret = p.spec.secret_set_at.is_some();
        let (id, delete) = (p.id, p.clone());
        let crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(link(
                "crumb-access",
                "Access",
                Route::Access(AccessTab::Providers),
                cx,
            ))
            .child(div().text_color(muted(cx)).child("›"))
            .child(
                copyable(
                    div()
                        .text_color(theme.text_primary)
                        .child(SelectableText::new("provider-name", p.name.clone())),
                    "Copy name",
                    p.name.clone(),
                ),
            );
        let header = crate::views::common::page_header(crumbs, cx)
            .after_title(status_pill(p, cx))
            .after_title(div().text_color(muted(cx)).child(kind_label(&p.spec.kind)));
        if !admin {
            return header;
        }
        header
            .action(
                button(
                    "provider-enable",
                    if enabled { "Disable" } else { "Enable" },
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_enabled(!enabled, cx))),
            )
            .action(
                button(
                    "provider-secret",
                    if has_secret {
                        "Replace secret"
                    } else {
                        "Set secret"
                    },
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let form = cx.new(|cx| SecretForm::new(id, cx));
                    this.open(form, cx);
                })),
            )
            .action(
                danger_button("provider-delete", "Delete", cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.dialog = Some(Dialog::DeleteProvider(delete.clone()));
                        this.dialog_sub = None;
                        cx.notify();
                    },
                )),
            )
    }

    fn details(&self, p: &Object<IdentityProvider>, cx: &mut Context<Self>) -> Div {
        let time = TimeStyle::from_settings(cx);
        let public_url = session(cx).info.as_ref().and_then(|i| i.public_url.clone());
        let callback = match public_url {
            Some(u) => {
                let url = format!("{u}{}", IdentityProvider::callback_path(&p.name));
                copyable(
                    div().child(SelectableText::new("provider-callback", url.clone())),
                    "Copy URL",
                    url,
                )
                .into_any_element()
            }
            None => div()
                .text_color(muted(cx))
                .child("Set [server] public_url to enable sign-in")
                .into_any_element(),
        };
        let place = match &p.spec.kind {
            ProviderKind::Oidc { issuer, .. } => ("Issuer", issuer.clone()),
            ProviderKind::Entra { tenant, .. } => ("Tenant", tenant.clone()),
            ProviderKind::Github { api_url } => (
                "API",
                api_url.clone().unwrap_or_else(|| "github.com".into()),
            ),
        };
        card(cx)
            .child(field("Sign-in button", p.spec.display_name.clone(), cx))
            .child(field(
                place.0,
                copyable(
                    div().child(SelectableText::new("provider-place", place.1.clone())),
                    "Copy",
                    place.1,
                ),
                cx,
            ))
            .child(field(
                "Client ID",
                copyable(
                    div().child(SelectableText::new(
                        "provider-client",
                        p.spec.client_id.clone(),
                    )),
                    "Copy client ID",
                    p.spec.client_id.clone(),
                ),
                cx,
            ))
            .child(field("Callback URL", callback, cx))
            .child(field(
                "Client secret",
                p.spec.secret_set_at.map_or("Not set".to_string(), |t| {
                    format!("set {}", time.absolute(t))
                }),
                cx,
            ))
            .child(field(
                "Default grant",
                p.spec
                    .default_grant
                    .as_ref()
                    .map_or("None".into(), grant_summary),
                cx,
            ))
    }

    fn attempts_card(&self, cx: &mut Context<Self>) -> Div {
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let list = match &self.attempts {
            None => return div(),
            Some(a) if a.is_empty() => div().text_color(muted(cx)).child("No sign-in attempts."),
            Some(a) => {
                a.iter()
                    .enumerate()
                    .fold(div().flex().flex_col().gap(px(2.0)), |rows, (i, at)| {
                        let (tone, label) = match &at.outcome {
                            LoginOutcome::SignedIn => (StateTone::Success, "signed in".to_string()),
                            LoginOutcome::Pending => (StateTone::Idle, "pending".into()),
                            LoginOutcome::NoAccess => (StateTone::Failure, "no access".into()),
                            LoginOutcome::ExceedsDelegation => {
                                (StateTone::Failure, "exceeds limit".into())
                            }
                            LoginOutcome::Failed { code, .. } => {
                                (StateTone::Failure, format!("failed {code}"))
                            }
                        };
                        let subject = at.subject.clone();
                        let who = match (&at.name, &at.subject) {
                            (Some(n), Some(s)) => format!("{n} ({s})"),
                            (None, Some(s)) => s.clone(),
                            _ => "—".into(),
                        };
                        rows.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.0))
                                .h(px(30.0))
                                .px(px(8.0))
                                .child(
                                    div()
                                        .w(px(110.0))
                                        .text_color(muted(cx))
                                        .child(time.format(at.at, now)),
                                )
                                .child(tone_pill(tone, label, cx))
                                .child(div().w(px(240.0)).truncate().child(who))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_color(muted(cx))
                                        .child(at.groups.join(", ")),
                                )
                                .when(
                                    at.outcome == LoginOutcome::NoAccess && subject.is_some(),
                                    |row| {
                                        row.child(button(("attempt-bind", i), "Bind", cx).on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                let s = Subject::User {
                                                    id: subject.clone().unwrap_or_default(),
                                                    login: None,
                                                };
                                                this.bind(Some(s), cx)
                                            }),
                                        ))
                                    },
                                ),
                        )
                    })
            }
        };
        card(cx)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().child(heading("Recent sign-ins", cx)))
                    .child(
                        button("attempts-refresh", "Refresh", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_attempts(cx))),
                    ),
            )
            .child(list)
    }
}

impl BindingActions for ProviderPage {
    fn edit_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        let providers = provider_names(self.providers.read(cx));
        let form = cx.new(|cx| BindingForm::edit(b, providers, cx));
        self.open(form, cx);
    }

    fn delete_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::DeleteBinding(b));
        self.dialog_sub = None;
        cx.notify();
    }
}

impl Render for ProviderPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(p) = self.provider(cx).cloned() else {
            let status = self.providers.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading", cx),
                _ => error_message(format!("Identity provider {:?} not found.", self.name), cx),
            });
        };
        let admin = session(cx).is_admin();
        let providers = provider_names(self.providers.read(cx));
        let items: Vec<Object<RoleBinding>> = self
            .bindings
            .read(cx)
            .items
            .iter()
            .filter(|b| b.spec.provider == Ref::Id(p.id))
            .cloned()
            .collect();
        let refs: Vec<&Object<RoleBinding>> = items.iter().collect();
        let bindings = binding_rows("provider-binding", &refs, &providers, admin, cx);
        let header = self.header(&p, admin, cx);
        let details = self.details(&p, cx);
        let attempts = self.attempts_card(cx);
        let content = div()
            .id("provider-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
            .child(details)
            .child(
                card(cx)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .child(div().flex_1().child(heading("Role bindings", cx)))
                            .when(admin, |row| {
                                row.child(
                                    button("provider-new-binding", "Add binding", cx).on_click(
                                        cx.listener(|this, _, _, cx| this.bind(None, cx)),
                                    ),
                                )
                            }),
                    )
                    .child(bindings),
            )
            .child(attempts);
        let dialog = dialog_element(
            &self.dialog,
            |this: &mut Self, cx| this.confirmed(cx),
            |this: &mut Self, cx| {
                this.dialog = None;
                this.dialog_sub = None;
                cx.notify();
            },
            cx,
        );
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(content)
            .children(dialog)
    }
}
