//! The login page: sign in through an identity provider, or paste a token, checked
//! with `GET /info`.
//!
//! A provider sign-in leaves the app and comes back with the outcome in the URL fragment:
//! `#token=…` signs in, `#error=MCI-…&message=…` shows why it didn't. The fragment is cleared at
//! once, so the token never stays in the address bar or the history.

use gpui::{
    App, Context, Div, Entity, Focusable, IntoElement, Render, SharedString, Stateful,
    Subscription, Window, div, prelude::*, px,
};
use metor_ci_client::Client;
use metor_ci_types::api::ProviderButton;
use metor_gpui::theme;

use crate::platform;
use crate::session::{Session, is_unauthorized, session};
use crate::views::common::{H2, card, error_message, glyph_button, heading, muted, primary_button};
use crate::views::input::{Input, InputEvent};

/// The sign-in page. Signing in updates the [`Session`], and the app then opens the page the
/// URL asked for.
///
/// When the server offers providers, their buttons are the page, and the token and server fields
/// wait behind "Use a token or another server". Without providers the token form is the page.
pub struct LoginPage {
    token: Entity<Input>,
    api_url: Entity<Input>,
    error: Option<SharedString>,
    checking: bool,
    /// The server's sign-in buttons, once `/auth/providers` answers (empty if it fails).
    providers: Option<Vec<ProviderButton>>,
    /// Whether the token and server fields show next to the provider buttons' page.
    advanced: bool,
    _subscriptions: Vec<Subscription>,
}

/// What a provider sign-in brought back in the URL fragment.
#[derive(Debug, PartialEq, Eq)]
pub enum Handoff {
    Token(String),
    Error { code: String, message: String },
}

impl Handoff {
    /// The outcome in `location`'s fragment, and the location without it.
    pub fn take(location: &str) -> Option<(Self, String)> {
        let (rest, fragment) = location.split_once('#')?;
        let pairs: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(fragment.as_bytes())
                .into_owned()
                .collect();
        let handoff = match (pairs.get("token"), pairs.get("error")) {
            (Some(t), _) => Self::Token(t.clone()),
            (None, Some(code)) => Self::Error {
                code: code.clone(),
                message: pairs.get("message").cloned().unwrap_or_default(),
            },
            (None, None) => return None,
        };
        Some((handoff, rest.to_string()))
    }
}

/// A provider kind's logo in the bundled Nerd Font: GitHub's mark, Microsoft's logo for Entra
/// ID, and a key for any other OIDC provider.
fn provider_glyph(kind: &str) -> &'static str {
    match kind {
        "github" => "\u{f408}",
        "entra" => "\u{f0372}",
        _ => "\u{f084}",
    }
}

/// Why a provider sign-in was refused, in words for the person who tried.
fn refusal(code: &str, message: &str) -> String {
    match code {
        "MCI-2015" => "You are signed in, but no role binding grants you access. Contact an \
                       administrator."
            .into(),
        "MCI-2012" => {
            "Your role bindings exceed the maximum role this server can issue. Contact an \
             administrator."
                .into()
        }
        _ if message.is_empty() => format!("Sign-in failed ({code})."),
        _ => format!("Sign-in failed: {message}"),
    }
}

impl LoginPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let token = cx.new(|cx| Input::new("Paste access token", cx));
        let api_url = cx.new(|cx| Input::new("Server URL", cx));
        let url = session(cx).api_url.clone();
        api_url.update(cx, |input, cx| input.set_text(url, cx));
        let submit =
            |this: &mut Self, _: Entity<Input>, event: &InputEvent, cx: &mut Context<Self>| {
                if *event == InputEvent::Submitted {
                    this.submit(cx);
                }
            };
        let subscriptions = vec![cx.subscribe(&token, submit), cx.subscribe(&api_url, submit)];
        let mut page = Self {
            token,
            api_url,
            error: session(cx).notice.clone().map(Into::into),
            checking: false,
            providers: None,
            advanced: false,
            _subscriptions: subscriptions,
        };
        if let Some((handoff, rest)) = Handoff::take(&platform::location()) {
            platform::replace(&rest);
            match handoff {
                Handoff::Token(token) => page.check(token, cx),
                Handoff::Error { code, message } => {
                    page.error = Some(refusal(&code, &message).into());
                }
            }
        }
        page.load_providers(cx);
        page
    }

    /// Whether the token and server fields show: with no providers, or once asked for.
    pub fn shows_token_form(&self) -> bool {
        self.advanced || self.providers.as_deref() == Some(&[])
    }

    /// Shows the token form next to the provider buttons, or goes back to the buttons alone.
    pub fn set_advanced(&mut self, advanced: bool, cx: &mut Context<Self>) {
        self.advanced = advanced;
        cx.notify();
    }

    /// Asks the server which providers people can sign in through.
    fn load_providers(&mut self, cx: &mut Context<Self>) {
        let url = self.api_url(cx);
        let Ok(client) = Client::builder(url.as_str()).build() else {
            self.providers = Some(Vec::new());
            return;
        };
        cx.spawn(async move |this, cx| {
            let offer = client.auth_providers().await;
            this.update(cx, |this, cx| {
                this.providers = Some(match offer {
                    Ok(o) if o.sign_in => o.providers,
                    _ => Vec::new(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The sign-in buttons' provider names.
    pub fn provider_names(&self) -> Vec<String> {
        self.providers
            .iter()
            .flatten()
            .map(|p| p.name.clone())
            .collect()
    }

    /// Leaves for `provider`'s sign-in, coming back to this page's location.
    pub fn sign_in_with(&mut self, provider: &str, cx: &mut Context<Self>) {
        let Ok(client) = Client::builder(self.api_url(cx).as_str()).build() else {
            return;
        };
        let here = platform::location();
        let here = here.split('#').next().unwrap_or("/");
        let return_to = if here.starts_with('/') && !here.starts_with("//") {
            here
        } else {
            "/"
        };
        platform::open(&client.login_url(provider, return_to));
    }

    fn api_url(&self, cx: &App) -> String {
        self.api_url
            .read(cx)
            .text()
            .trim()
            .trim_end_matches('/')
            .to_string()
    }

    /// Focuses the token field.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.token.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let token = self.token.read(cx).text().trim().to_string();
        if token.is_empty() || self.checking {
            return;
        }
        self.check(token, cx);
    }

    /// Signs in with `token` if `/info` accepts it.
    fn check(&mut self, token: String, cx: &mut Context<Self>) {
        let api_url = self.api_url(cx);
        let client = match Client::new(&api_url, &token) {
            Ok(client) => client,
            Err(e) => {
                self.error = Some(e.to_string().into());
                cx.notify();
                return;
            }
        };
        self.checking = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client.info().await;
            this.update(cx, |this, cx| {
                this.checking = false;
                match result {
                    Ok(info) => cx.update_global::<Session, _>(|session, _| {
                        session.sign_in(api_url, token, info);
                    }),
                    Err(e) if is_unauthorized(&e) => {
                        this.error = Some("Invalid or expired token.".into());
                    }
                    Err(e) => this.error = Some(e.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for LoginPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_secondary)
            .child(
                card(cx)
                    .w(crate::views::common::dialog_width(440.0, window))
                    .gap(px(12.0))
                    .p(px(20.0))
                    .child(
                        div()
                            .text_size(px(H2))
                            .text_color(theme.text_primary)
                            .child("metor-ci"),
                    )
                    .child(match self.providers.as_deref() {
                        // Until the server answers, so the token form doesn't flash first.
                        None => div().text_color(muted(cx)).child("Loading"),
                        Some([]) => self.token_form(cx),
                        Some(_) if self.advanced => div()
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(self.token_form(cx))
                            .child(link("login-basic", "Back to sign-in options", cx).on_click(
                                cx.listener(|this, _, _, cx| this.set_advanced(false, cx)),
                            )),
                        Some(providers) => self.provider_buttons(providers, cx),
                    })
                    .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0)))),
            )
    }
}

impl LoginPage {
    /// One button per provider, then the way to the token form.
    fn provider_buttons(&self, providers: &[ProviderButton], cx: &mut Context<Self>) -> Div {
        let buttons = providers.iter().enumerate().fold(
            div().flex().flex_col().gap(px(6.0)),
            |list, (i, p)| {
                let name = p.name.clone();
                list.child(
                    glyph_button(
                        ("login-provider", i),
                        provider_glyph(&p.kind),
                        p.display_name.clone(),
                        cx,
                    )
                    .justify_center()
                    .on_click(cx.listener(move |this, _, _, cx| this.sign_in_with(&name, cx))),
                )
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(heading("Sign in with", cx))
            .child(buttons)
            .child(
                link("login-advanced", "Use a token or custom server", cx).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.set_advanced(true, cx);
                        window.focus(&this.token.focus_handle(cx), cx);
                    },
                )),
            )
    }

    /// The token and server fields with their Sign in button.
    fn token_form(&self, cx: &mut Context<Self>) -> Div {
        let label = if self.checking {
            "Signing in"
        } else {
            "Sign in"
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(heading("Token", cx))
            .child(self.token.clone())
            .child(heading("Server", cx))
            .child(self.api_url.clone())
            .child(
                div()
                    .text_color(theme(cx).text_tertiary)
                    .child("Create a token with `metor-ci auth mint --role user`."),
            )
            .child(
                div().flex().justify_end().child(
                    primary_button("login-submit", label, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                ),
            )
    }
}

/// A quiet text button, for a way off the main path.
fn link(id: &'static str, label: &'static str, cx: &App) -> Stateful<Div> {
    let theme = theme(cx);
    let hover = theme.text_primary;
    div()
        .id(id)
        .self_center()
        .text_color(theme.text_tertiary)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .child(label)
}
