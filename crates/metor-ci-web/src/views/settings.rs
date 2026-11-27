//! The settings page (D77): connection and token, server info, and appearance.

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Stateful, Subscription, Window,
    div, prelude::*, px,
};
use metor_ci_client::Client;
use metor_ci_types::api::CallerInfo;
use metor_gpui::{StateTone, theme, themes};

use crate::session::{Health, Session, session};
use crate::settings::{Density, Motion, Settings, settings};
use crate::views::common::{
    TimeStyle, button, card, error_message, field, format_duration, heading, muted, primary_button,
};
use crate::views::input::{Input, InputEvent};

/// The token with its middle hidden.
pub fn mask(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "•".repeat(chars.len());
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// The settings page.
pub struct SettingsPage {
    api_url: Entity<Input>,
    /// The replacement token field, while replacing.
    token: Option<Entity<Input>>,
    checking: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let api_url = cx.new(|cx| Input::new("Server URL", cx));
        let url = session(cx).api_url.clone();
        api_url.update(cx, |input, cx| input.set_text(url, cx));
        let subscriptions = vec![cx.subscribe(&api_url, |this, _, event: &InputEvent, cx| {
            if *event == InputEvent::Submitted {
                this.apply(cx);
            }
        })];
        Health::check(cx);
        Self {
            api_url,
            token: None,
            checking: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    /// Checks the URL and token in the fields with `/info` and adopts them.
    fn apply(&mut self, cx: &mut Context<Self>) {
        let url = self
            .api_url
            .read(cx)
            .text()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let token = match &self.token {
            Some(input) => input.read(cx).text().trim().to_string(),
            None => session(cx).token().unwrap_or_default().to_string(),
        };
        if url.is_empty() || token.is_empty() || self.checking {
            return;
        }
        let client = match Client::new(&url, &token) {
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
                    Ok(info) => {
                        crate::store::Stores::clear(cx);
                        cx.update_global::<Session, _>(|s, _| s.sign_in(url, token, info));
                        this.token = None;
                        Health::check(cx);
                    }
                    Err(e) => this.error = Some(format!("Not applied: {e}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn connection(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = session(cx);
        let time = TimeStyle::from_settings(cx);
        let now = session.now();
        let token = session.token().map(mask).unwrap_or_default();
        let caller = session.info.as_ref().map(|info| match &info.caller {
            CallerInfo::Admin => "admin".to_string(),
            CallerInfo::User => "user".to_string(),
            CallerInfo::Runner {
                name, job_scope, ..
            } => match job_scope {
                Some(job) => format!("runner {name}, scoped to job #{job}"),
                None => format!("runner {name}"),
            },
        });
        let expiry = session
            .info
            .as_ref()
            .map(|info| match info.token_expires_at {
                Some(at) if at > now => {
                    format!("{} (in {})", time.absolute(at), format_duration(at - now))
                }
                Some(at) => format!("{} (expired)", time.absolute(at)),
                None => "never".to_string(),
            });
        let token_row = match &self.token {
            Some(input) => div()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .child(div().w(px(360.0)).child(input.clone()))
                .child(button("token-cancel", "Cancel", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.token = None;
                        cx.notify();
                    },
                ))),
            None => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(token)
                .child(button("token-replace", "Replace", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        let input = cx.new(|cx| Input::new("Paste the new token", cx));
                        let sub = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                            if *event == InputEvent::Submitted {
                                this.apply(cx);
                            }
                        });
                        this._subscriptions.push(sub);
                        this.token = Some(input);
                        cx.notify();
                    },
                )))
                .child(button("token-clear", "Clear", cx).on_click(|_, _, cx| {
                    crate::store::Stores::clear(cx);
                    cx.update_global::<Session, _>(|s, _| s.sign_out());
                })),
        };
        let label = if self.checking {
            "Checking…"
        } else {
            "Apply"
        };
        card(cx)
            .child(heading("Connection & token", cx))
            .child(field(
                "Server URL",
                div().w(px(360.0)).child(self.api_url.clone()),
                cx,
            ))
            .child(field("Token", token_row, cx))
            .child(field(
                "Signed in as",
                caller.unwrap_or_else(|| "…".into()),
                cx,
            ))
            .child(field(
                "Token expires",
                expiry.unwrap_or_else(|| "…".into()),
                cx,
            ))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
            .child(
                div().flex().child(
                    primary_button("connection-apply", label, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                ),
            )
    }

    fn minting(&self, cx: &App) -> impl IntoElement {
        let theme = theme(cx);
        let command = "metor-ci auth mint --role user --private-key <root.key> --ttl 30d";
        card(cx)
            .child(heading("New tokens", cx))
            .child(
                div()
                    .text_color(muted(cx))
                    .child("Tokens are minted with the CLI on a machine that holds the root key:"),
            )
            .child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(4.0))
                    .bg(theme.bg_primary)
                    .text_color(theme.text_primary)
                    .child(command),
            )
    }

    fn server(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = session(cx);
        let skew = session.clock_skew();
        let health = session.health.clone();
        let rows: Vec<(&str, String)> = match &session.info {
            Some(info) => vec![
                ("Server version", info.server_version.clone()),
                ("API version", info.api_version.to_string()),
                (
                    "Runners go stale after",
                    format_duration(chrono::TimeDelta::seconds(
                        info.runner_stale_after_secs as i64,
                    )),
                ),
                (
                    "Events kept for",
                    format!("{} h", info.event_retention_hours),
                ),
                (
                    "Clock skew",
                    format!(
                        "{}{} ms (server minus browser)",
                        if skew.num_milliseconds() >= 0 {
                            "+"
                        } else {
                            ""
                        },
                        skew.num_milliseconds()
                    ),
                ),
            ],
            None => vec![("Server", "not reached yet".to_string())],
        };
        let health = match health {
            Some(h) if h.watch_stalled => format!("{}; live updates stalled", h.status),
            Some(h) => format!("{}; live updates ok", h.status),
            None => "unknown".to_string(),
        };
        rows.into_iter()
            .fold(
                card(cx).child(heading("Server", cx)),
                |card, (label, value)| card.child(field(label, value, cx)),
            )
            .child(field("Health", health, cx))
            .child(div().flex().child(
                button("health-refresh", "Check health", cx).on_click(|_, _, cx| Health::check(cx)),
            ))
    }

    fn appearance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let settings = settings(cx).clone();
        let choice = |id: &'static str, label: &'static str, on: bool, cx: &App| -> Stateful<Div> {
            let b = button(id, label, cx);
            if on { b.bg(theme.selection_bg) } else { b }
        };
        let mut palettes = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for palette in themes(cx) {
            let name = palette.name.clone();
            let on = settings.theme == name.as_ref();
            palettes = palettes.child(
                div()
                    .id(SharedString::from(format!("theme-{name}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if on {
                        theme.text_tertiary
                    } else {
                        theme.border_primary
                    })
                    .bg(palette.bg_primary)
                    .text_color(palette.text_primary)
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(8.0))
                            .rounded_full()
                            .bg(palette.state_color(StateTone::Active)),
                    )
                    .child(name.clone())
                    .on_click(move |_, _, cx| {
                        let name = name.to_string();
                        Settings::update(cx, |s| s.theme = name);
                    }),
            );
        }
        let density = settings.density;
        let motion = settings.motion;
        card(cx)
            .child(heading("Appearance", cx))
            .child(field("Theme", palettes, cx))
            .child(field(
                "Density",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        choice(
                            "density-compact",
                            "Compact",
                            density == Density::Compact,
                            cx,
                        )
                        .on_click(|_, _, cx| {
                            Settings::update(cx, |s| s.density = Density::Compact)
                        }),
                    )
                    .child(
                        choice(
                            "density-comfortable",
                            "Comfortable",
                            density == Density::Comfortable,
                            cx,
                        )
                        .on_click(|_, _, cx| {
                            Settings::update(cx, |s| s.density = Density::Comfortable)
                        }),
                    ),
                cx,
            ))
            .child(field(
                "Timestamps",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        choice("times-relative", "Relative", settings.relative_times, cx)
                            .on_click(|_, _, cx| Settings::update(cx, |s| s.relative_times = true)),
                    )
                    .child(
                        choice("times-absolute", "Absolute", !settings.relative_times, cx)
                            .on_click(|_, _, cx| {
                                Settings::update(cx, |s| s.relative_times = false)
                            }),
                    )
                    .child(div().w(px(12.0)))
                    .child(
                        choice("times-local", "Local", !settings.utc, cx)
                            .on_click(|_, _, cx| Settings::update(cx, |s| s.utc = false)),
                    )
                    .child(
                        choice("times-utc", "UTC", settings.utc, cx)
                            .on_click(|_, _, cx| Settings::update(cx, |s| s.utc = true)),
                    ),
                cx,
            ))
            .child(field(
                "Motion",
                [
                    ("motion-full", "Full", Motion::Full),
                    ("motion-reduced", "Reduced", Motion::Reduced),
                    ("motion-off", "Off", Motion::Off),
                ]
                .into_iter()
                .fold(div().flex().gap(px(4.0)), |row, (id, label, value)| {
                    row.child(
                        choice(id, label, motion == value, cx)
                            .on_click(move |_, _, cx| Settings::update(cx, |s| s.motion = value)),
                    )
                }),
                cx,
            ))
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .text_color(theme.text_primary)
                    .child("Settings"),
            )
            .child(self.connection(cx))
            .child(self.minting(cx))
            .child(self.server(cx))
            .child(self.appearance(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_masked() {
        assert_eq!(mask("short"), "•••••");
        assert_eq!(mask("En0KEwoEdXNlchgDIgkKBwgKEgMYgAg"), "En0KEw…YgAg");
    }
}
