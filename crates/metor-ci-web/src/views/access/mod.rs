//! The Access section (plan 10 §7): identity providers, role bindings and sessions, and one
//! provider's page with its bindings and recent sign-ins. Everyone can look; admins change
//! things.

mod forms;

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_client::Mutate;
use metor_ci_types::api::{
    IdentityProviderFilter, LoginAttempt, LoginOutcome, PageParams, Ref, RoleBindingFilter,
    Session as SignInSession, SessionFilter,
};
use metor_ci_types::{
    Code, Grant, IdentityProvider, Object, ProviderKind, RoleBinding,
    SessionId, Subject,
};
use metor_gpui::{Modal, SelectableText, StateTone, theme};

pub use self::forms::{BindingForm, FormEvent, ProviderChoice, ProviderForm, SecretForm};
use crate::app::navigate;
use crate::route::{AccessTab, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, error_message, field, heading, link, message, muted, primary_button,
    tone_pill,
};

/// A grant in one line: `user + update queue "bench-*"`.
pub fn grant_summary(g: &Grant) -> String {
    let mut parts: Vec<String> = g.role.iter().map(|r| r.as_str().to_string()).collect();
    parts.extend(g.rights.iter().map(ToString::to_string));
    if parts.is_empty() {
        return "nothing".into();
    }
    parts.join(" + ")
}

fn subject_label(s: &Subject) -> String {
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

fn kind_label(k: &ProviderKind) -> &'static str {
    match k {
        ProviderKind::Oidc { .. } => "OIDC",
        ProviderKind::Entra { .. } => "Entra ID",
        ProviderKind::Github { .. } => "GitHub",
    }
}

fn status_pill(p: &Object<IdentityProvider>, cx: &App) -> Div {
    match (p.spec.enabled, p.spec.secret_set_at.is_some()) {
        (false, _) => tone_pill(StateTone::Idle, "disabled", cx),
        (true, false) => tone_pill(StateTone::Failure, "no secret", cx),
        (true, true) => tone_pill(StateTone::Success, "enabled", cx),
    }
}

fn provider_names(store: &Store<IdentityProvider>) -> Vec<ProviderChoice> {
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
enum Dialog {
    Binding(Entity<BindingForm>),
    Provider(Entity<ProviderForm>),
    Secret(Entity<SecretForm>),
    /// Confirms deleting the binding.
    DeleteBinding(Object<RoleBinding>),
    /// Confirms deleting the provider.
    DeleteProvider(Object<IdentityProvider>),
}

/// A row of the role bindings list.
fn binding_rows(
    id: &'static str,
    bindings: &[&Object<RoleBinding>],
    providers: &[ProviderChoice],
    admin: bool,
    cx: &mut Context<impl BindingActions>,
) -> Div {
    let theme = theme(cx);
    if bindings.is_empty() {
        return div().text_color(muted(cx)).child("No role bindings yet");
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

/// What both Access pages do with binding rows and forms.
trait BindingActions: Sized + 'static {
    fn edit_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>);
    fn delete_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>);
}

/// `/access`, `/access/bindings` and `/access/sessions`.
pub struct AccessPage {
    tab: AccessTab,
    providers: Entity<Store<IdentityProvider>>,
    bindings: Entity<Store<RoleBinding>>,
    /// The sessions list, loaded when its tab opens.
    sessions: Option<Vec<SignInSession>>,
    dialog: Option<Dialog>,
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
        self._subscriptions
            .push(cx.subscribe(&form, |this, _, _: &FormEvent, cx| {
                this.dialog = None;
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
        self._subscriptions
            .push(cx.subscribe(&form, |this, _, event: &FormEvent, cx| {
                this.dialog = None;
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

/// A form that opens as one kind of [`Dialog`] and says when it is done.
trait DialogForm: gpui::EventEmitter<FormEvent> + Sized + 'static {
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

impl BindingActions for AccessPage {
    fn edit_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        let providers = provider_names(self.providers.read(cx));
        let form = cx.new(|cx| BindingForm::edit(b, providers, cx));
        self.open_form(form, cx);
    }

    fn delete_binding(&mut self, b: Object<RoleBinding>, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::DeleteBinding(b));
        cx.notify();
    }
}

/// The dialog over a page, as an element. `confirm` runs the confirmed deletion; `cancel`
/// closes the dialog.
fn dialog_element<T: 'static>(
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
            "People signed in through it keep their access until their session ends.",
            "Delete binding",
            StateTone::Failure,
            cx.listener(move |this, _, _, cx| confirm(this, cx)),
            cx.listener(move |this, _, _, cx| cancel(this, cx)),
        )
        .into_any_element(),
        Dialog::DeleteProvider(p) => Modal::confirm(
            format!("Delete identity provider {}?", p.name),
            "Its secret and sign-in history go with it, and everyone signed in through it is \
             signed out now.",
            "Delete provider",
            StateTone::Failure,
            cx.listener(move |this, _, _, cx| confirm(this, cx)),
            cx.listener(move |this, _, _, cx| cancel(this, cx)),
        )
        .into_any_element(),
    })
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
                cx.notify();
            },
            cx,
        );
        div().relative().size_full().child(content).children(dialog)
    }
}

/// `/access/providers/{name}`: one provider, its bindings, and its recent sign-ins.
pub struct ProviderPage {
    name: String,
    providers: Entity<Store<IdentityProvider>>,
    bindings: Entity<Store<RoleBinding>>,
    attempts: Option<Vec<LoginAttempt>>,
    dialog: Option<Dialog>,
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
        self._subscriptions
            .push(cx.subscribe(&form, |this, _, _: &FormEvent, cx| {
                this.dialog = None;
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
                                "Role bindings still use this provider. Delete them first.".into(),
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
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }

    fn header(&self, p: &Object<IdentityProvider>, admin: bool, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let enabled = p.spec.enabled;
        let has_secret = p.spec.secret_set_at.is_some();
        let (id, delete) = (p.id, p.clone());
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("provider-name", p.name.clone())),
            )
            .child(div().text_color(muted(cx)).child(kind_label(&p.spec.kind)))
            .child(status_pill(p, cx))
            .child(div().flex_1())
            .when(admin, |row| {
                row.child(
                    button(
                        "provider-enable",
                        if enabled { "Disable" } else { "Enable" },
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_enabled(!enabled, cx))),
                )
                .child(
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
                .child(
                    button("provider-delete", "Delete", cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.dialog = Some(Dialog::DeleteProvider(delete.clone()));
                            cx.notify();
                        },
                    )),
                )
            })
    }

    fn details(&self, p: &Object<IdentityProvider>, cx: &mut Context<Self>) -> Div {
        let time = TimeStyle::from_settings(cx);
        let public_url = session(cx).info.as_ref().and_then(|i| i.public_url.clone());
        let callback = match public_url {
            Some(u) => SelectableText::new(
                "provider-callback",
                format!("{u}{}", IdentityProvider::callback_path(&p.name)),
            )
            .into_any_element(),
            None => div()
                .text_color(muted(cx))
                .child("set [server] public_url to sign in")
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
                SelectableText::new("provider-place", place.1),
                cx,
            ))
            .child(field(
                "Client id",
                SelectableText::new("provider-client", p.spec.client_id.clone()),
                cx,
            ))
            .child(field("Callback URL", callback, cx))
            .child(field(
                "Client secret",
                p.spec.secret_set_at.map_or("not set".to_string(), |t| {
                    format!("set {}", time.absolute(t))
                }),
                cx,
            ))
            .child(field(
                "Everyone gets",
                p.spec
                    .default_grant
                    .as_ref()
                    .map_or("nothing by default".into(), grant_summary),
                cx,
            ))
    }

    fn attempts_card(&self, cx: &mut Context<Self>) -> Div {
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let list = match &self.attempts {
            None => return div(),
            Some(a) if a.is_empty() => div().text_color(muted(cx)).child("No sign-ins yet"),
            Some(a) => {
                a.iter()
                    .enumerate()
                    .fold(div().flex().flex_col().gap(px(2.0)), |rows, (i, at)| {
                        let (tone, label) = match &at.outcome {
                            LoginOutcome::SignedIn => (StateTone::Success, "signed in".to_string()),
                            LoginOutcome::Pending => (StateTone::Idle, "pending".into()),
                            LoginOutcome::NoAccess => (StateTone::Failure, "no access".into()),
                            LoginOutcome::ExceedsDelegation => {
                                (StateTone::Failure, "above the cap".into())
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
        cx.notify();
    }
}

impl Render for ProviderPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(p) = self.provider(cx).cloned() else {
            let status = self.providers.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading…", cx),
                _ => error_message(
                    format!("No identity provider is named {:?}.", self.name),
                    cx,
                ),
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
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(header)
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
                cx.notify();
            },
            cx,
        );
        div().relative().size_full().child(content).children(dialog)
    }
}
