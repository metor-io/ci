//! `/access`, `/access/bindings`, and `/access/sessions`.

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::{
    IdentityProviderFilter, PageParams, RoleBindingFilter, Session as SignInSession, SessionFilter,
};
use metor_ci_types::{IdentityProvider, Object, RoleBinding, SessionId};
use metor_gpui::theme;

use super::{
    BindingActions, BindingForm, Dialog, DialogForm, FormEvent, ProviderForm, binding_rows,
    dialog_element, grant_summary, kind_label, provider_names, status_pill,
};
use crate::app::navigate;
use crate::route::{AccessTab, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, error_message, heading, link, message, muted, primary_button,
};

/// `/access`, `/access/bindings` and `/access/sessions`.
pub struct AccessPage {
    tab: AccessTab,
    providers: Entity<Store<IdentityProvider>>,
    bindings: Entity<Store<RoleBinding>>,
    /// The sessions list, loaded when its tab opens.
    sessions: Option<Vec<SignInSession>>,
    dialog: Option<Dialog>,
    dialog_sub: Option<Subscription>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl AccessPage {
    pub fn new(tab: AccessTab, cx: &mut Context<Self>) -> Self {
        let providers = Stores::open(Scope::All(IdentityProviderFilter::default()), cx);
        let bindings = Stores::open(Scope::All(RoleBindingFilter::default()), cx);
        let subscriptions = vec![
            cx.observe(&providers, |_, _, cx| cx.notify()),
            cx.observe(&bindings, |_, _, cx| cx.notify()),
        ];
        let mut page = Self {
            tab,
            providers,
            bindings,
            sessions: None,
            dialog: None,
            dialog_sub: None,
            error: None,
            _subscriptions: subscriptions,
        };
        page.set_tab(tab, cx);
        page
    }

    pub fn set_tab(&mut self, tab: AccessTab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == AccessTab::Sessions {
            self.load_sessions(cx);
        }
        cx.notify();
    }

    fn load_sessions(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client
                .sessions(&SessionFilter::default(), &PageParams::default())
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => this.sessions = Some(list.items),
                    Err(e) => this.fail(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn revoke(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.revoke_session(id).await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.load_sessions(cx),
                Err(e) => this.fail(e, cx),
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

    fn open_form<T: DialogForm>(&mut self, form: Entity<T>, cx: &mut Context<Self>) {
        self.dialog_sub = Some(cx.subscribe(&form, |this, _, _: &FormEvent, cx| {
            this.dialog = None;
            this.dialog_sub = None;
            cx.notify();
        }));
        self.dialog = Some(T::dialog(form));
        cx.notify();
    }

    pub(crate) fn new_binding(&mut self, cx: &mut Context<Self>) {
        let providers = provider_names(self.providers.read(cx));
        let form = cx.new(|cx| BindingForm::new(providers, None, None, cx));
        self.open_form(form, cx);
    }

    fn new_provider(&mut self, cx: &mut Context<Self>) {
        let form = cx.new(ProviderForm::new);
        self.dialog_sub = Some(cx.subscribe(&form, |this, _, event: &FormEvent, cx| {
            this.dialog = None;
            this.dialog_sub = None;
            if let FormEvent::Saved(name) = event {
                navigate(Route::Provider(name.clone()), cx);
            }
            cx.notify();
        }));
        self.dialog = Some(Dialog::Provider(form));
        cx.notify();
    }

    fn confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::DeleteBinding(b)) = self.dialog.take() else {
            return;
        };
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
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
        cx.notify();
    }

    /// The open binding form, if any.
    pub fn binding_form(&self) -> Option<Entity<BindingForm>> {
        match &self.dialog {
            Some(Dialog::Binding(f)) => Some(f.clone()),
            _ => None,
        }
    }

    /// The bindings listed, by name.
    pub fn binding_names(&self, cx: &App) -> Vec<String> {
        self.bindings
            .read(cx)
            .items
            .iter()
            .map(|b| b.name.clone())
            .collect()
    }

    /// How many providers the page knows.
    pub fn provider_count(&self, cx: &App) -> usize {
        self.providers.read(cx).items.iter().count()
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

    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        let tab = |id, label, t: AccessTab, cx: &mut Context<Self>| {
            let b = if self.tab == t {
                primary_button(id, label, cx)
            } else {
                button(id, label, cx)
            };
            b.on_click(move |_, _, cx| navigate(Route::Access(t), cx))
        };
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .child(tab(
                "access-providers",
                "Identity providers",
                AccessTab::Providers,
                cx,
            ))
            .child(tab(
                "access-bindings",
                "Role bindings",
                AccessTab::Bindings,
                cx,
            ))
            .child(tab("access-sessions", "Sessions", AccessTab::Sessions, cx))
    }

    fn providers_tab(&self, admin: bool, cx: &mut Context<Self>) -> Div {
        let store = self.providers.read(cx);
        let theme = theme(cx);
        let list = match &store.status {
            Status::Loading => message("Loading…", cx),
            Status::Failed(e) => error_message(format!("Couldn't load providers: {e}"), cx),
            _ if store.items.is_empty() => div().text_color(muted(cx)).child(
                "No identity providers yet. Add one to let people sign in with GitHub, Entra ID \
                 or any OIDC provider.",
            ),
            _ => store.items.iter().enumerate().fold(
                div().flex().flex_col().gap(px(2.0)),
                |list, (i, p)| {
                    list.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .h(px(30.0))
                            .px(px(8.0))
                            .child(div().w(px(160.0)).child(link(
                                ("provider", i),
                                p.name.clone(),
                                Route::Provider(p.name.clone()),
                                cx,
                            )))
                            .child(
                                div()
                                    .w(px(90.0))
                                    .text_color(muted(cx))
                                    .child(kind_label(&p.spec.kind)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_color(theme.text_primary)
                                    .child(p.spec.display_name.clone()),
                            )
                            .child(status_pill(p, cx)),
                    )
                },
            ),
        };
        card(cx)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().child(heading("Identity providers", cx)))
                    .when(admin, |row| {
                        row.child(
                            button("access-new-provider", "Add provider", cx)
                                .on_click(cx.listener(|this, _, _, cx| this.new_provider(cx))),
                        )
                    }),
            )
            .child(list)
    }

    fn bindings_tab(&self, admin: bool, cx: &mut Context<Self>) -> Div {
        let providers = provider_names(self.providers.read(cx));
        let store = self.bindings.read(cx);
        let list = match &store.status {
            Status::Loading => message("Loading…", cx),
            Status::Failed(e) => error_message(format!("Couldn't load bindings: {e}"), cx),
            _ => {
                let items: Vec<Object<RoleBinding>> = store.items.iter().cloned().collect();
                let refs: Vec<&Object<RoleBinding>> = items.iter().collect();
                binding_rows("access-binding", &refs, &providers, admin, cx)
            }
        };
        card(cx)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().child(heading("Role bindings", cx)))
                    .when(admin && !providers.is_empty(), |row| {
                        row.child(
                            button("access-new-binding", "Add binding", cx)
                                .on_click(cx.listener(|this, _, _, cx| this.new_binding(cx))),
                        )
                    }),
            )
            .child(div().text_color(muted(cx)).child(
                "Changes apply when people next sign in; revoke a session to apply one now.",
            ))
            .child(list)
    }

    fn sessions_tab(&self, cx: &mut Context<Self>) -> Div {
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let mine = !session(cx).is_admin();
        let list = match &self.sessions {
            None => message("Loading…", cx),
            Some(list) if list.is_empty() => div().text_color(muted(cx)).child(if mine {
                "Only people who signed in through a provider have sessions."
            } else {
                "Nobody is signed in through a provider."
            }),
            Some(list) => list.iter().enumerate().fold(
                div().flex().flex_col().gap(px(2.0)),
                |rows, (i, s)| {
                    let id = s.id;
                    rows.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .h(px(30.0))
                            .px(px(8.0))
                            .child(div().w(px(160.0)).truncate().child(s.name.clone()))
                            .child(
                                div()
                                    .w(px(100.0))
                                    .text_color(muted(cx))
                                    .child(s.provider.clone()),
                            )
                            .child(div().flex_1().truncate().child(grant_summary(&s.grant)))
                            .child(
                                div()
                                    .text_color(muted(cx))
                                    .child(format!("signed in {}", time.format(s.created_at, now))),
                            )
                            .child(
                                div()
                                    .text_color(muted(cx))
                                    .child(format!("ends {}", time.format(s.expires_at, now))),
                            )
                            .child(
                                button(("session-revoke", i), "Revoke", cx).on_click(
                                    cx.listener(move |this, _, _, cx| this.revoke(id, cx)),
                                ),
                            ),
                    )
                },
            ),
        };
        card(cx).child(heading("Sessions", cx)).child(list)
    }
}

impl BindingActions for AccessPage {
    fn edit_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        let providers = provider_names(self.providers.read(cx));
        let form = cx.new(|cx| BindingForm::edit(b, providers, cx));
        self.open_form(form, cx);
    }

    fn delete_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::DeleteBinding(b));
        self.dialog_sub = None;
        cx.notify();
    }
}

impl Render for AccessPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = session(cx).is_admin();
        let body = match self.tab {
            AccessTab::Providers => self.providers_tab(admin, cx),
            AccessTab::Bindings => self.bindings_tab(admin, cx),
            AccessTab::Sessions => self.sessions_tab(cx),
        };
        let content = div()
            .id("access-page")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(self.tabs(cx))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
            .child(body);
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
        div().relative().size_full().child(content).children(dialog)
    }
}
