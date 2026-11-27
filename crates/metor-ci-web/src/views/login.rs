//! The login page: paste a token, checked with `GET /info` (D67).

use gpui::{
    Context, Entity, Focusable, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_client::Client;
use metor_gpui::theme;

use crate::session::{Session, is_unauthorized, session};
use crate::views::common::{card, error_message, heading, primary_button};
use crate::views::input::{Input, InputEvent};

/// The token form. Signing in updates the [`Session`], and the app then opens the page the
/// URL asked for.
pub struct LoginPage {
    token: Entity<Input>,
    api_url: Entity<Input>,
    error: Option<SharedString>,
    checking: bool,
    _subscriptions: Vec<Subscription>,
}

impl LoginPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let token = cx.new(|cx| Input::new("Paste a user or admin token", cx));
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
        Self {
            token,
            api_url,
            error: None,
            checking: false,
            _subscriptions: subscriptions,
        }
    }

    /// Focuses the token field.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.token.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let token = self.token.read(cx).text().trim().to_string();
        let api_url = self
            .api_url
            .read(cx)
            .text()
            .trim()
            .trim_end_matches('/')
            .to_string();
        if token.is_empty() || self.checking {
            return;
        }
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
                        this.error = Some("the server rejected this token".into());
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let label = if self.checking {
            "Checking…"
        } else {
            "Sign in"
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_primary)
            .child(
                card(cx)
                    .w(px(440.0))
                    .gap(px(12.0))
                    .p(px(20.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .text_color(theme.text_primary)
                            .child("metor-ci"),
                    )
                    .child(heading("Token", cx))
                    .child(self.token.clone())
                    .child(heading("Server", cx))
                    .child(self.api_url.clone())
                    .child(
                        div()
                            .text_color(theme.text_tertiary)
                            .child("Mint a token with `metor-ci auth mint --role user`."),
                    )
                    .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
                    .child(
                        div().flex().justify_end().child(
                            primary_button("login-submit", label, cx)
                                .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                        ),
                    ),
            )
    }
}
