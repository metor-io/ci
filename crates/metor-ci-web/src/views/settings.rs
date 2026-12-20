//! The settings page: connection and token, server info, and appearance.

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use metor_ci_client::Client;
use metor_ci_types::api::CallerInfo;
use metor_gpui::{CONTROL_RADIUS, SelectableText, StateTone, theme, themes};

use crate::session::{Health, Session, session};
use crate::settings::{Density, Motion, Settings, settings};
use crate::views::common::{
    TimeStyle, button, card, error_message, field, format_duration, heading, muted, primary_button,
    selector,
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
    signing_out: bool,
    error: Option<SharedString>,
    /// How many times the theme menu has opened, keying its fade, while it is open.
    theme_menu: Option<usize>,
    theme_menus: usize,
    _subscriptions: Vec<Subscription>,
}

/// Four of a theme's colours, side by side: its background, text, accent and success.
fn swatch(palette: &metor_gpui::Theme) -> gpui::Div {
    [
        palette.bg_primary,
        palette.text_primary,
        palette.state_color(StateTone::Active),
        palette.state_color(StateTone::Success),
    ]
    .into_iter()
    .fold(
        div()
            .flex()
            .flex_row()
            .flex_none()
            .rounded(px(2.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette.border_primary),
        |row, color| row.child(div().size(px(10.0)).bg(color)),
    )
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
            signing_out: false,
            error: None,
            theme_menu: None,
            theme_menus: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Opens the theme menu, or closes it and puts back the saved theme.
    fn toggle_theme_menu(&mut self, cx: &mut Context<Self>) {
        if self.theme_menu.take().is_some() {
            Self::preview(None, cx);
        } else {
            self.theme_menus += 1;
            self.theme_menu = Some(self.theme_menus);
        }
        cx.notify();
    }

    /// Shows theme `name` without saving it, or the saved theme again with `None`.
    fn preview(name: Option<&str>, cx: &mut App) {
        let saved = settings(cx).theme.clone();
        let name = name.unwrap_or(&saved);
        if let Some(palette) = themes(cx).into_iter().find(|t| t.name.as_ref() == name) {
            metor_gpui::set_theme(cx, palette);
            cx.refresh_windows();
        }
    }

    /// The theme select (D225): the current theme and its swatch, opening a menu of every
    /// theme that previews each under the pointer.
    fn theme_select(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let saved = settings(cx).theme.clone();
        let current = themes(cx)
            .into_iter()
            .find(|t| t.name.as_ref() == saved)
            .unwrap_or_else(|| theme.clone());
        let trigger = button("theme-select", "", cx)
            .gap(px(8.0))
            .child(swatch(&current))
            .child(current.name.clone())
            .child(metor_gpui::Icon::ChevronDown.svg(10.0, theme.text_tertiary))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme_menu(cx)));
        let menu = self.theme_menu.map(|opened| {
            let items = themes(cx).into_iter().enumerate().map(|(ix, palette)| {
                let name = palette.name.to_string();
                let on = name == saved;
                let hovered = name.clone();
                // The saved theme's row stays filled, the way a selected row is, rather than
                // carrying a check mark beside its swatch.
                metor_gpui::row::row_base(ix, on, cx)
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if on {
                                theme.text_primary
                            } else {
                                theme.text_secondary
                            })
                            .child(palette.name.clone()),
                    )
                    .child(div().flex_none().child(swatch(&palette)))
                    .on_hover(move |inside, _, cx| {
                        if *inside {
                            Self::preview(Some(&hovered), cx);
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let name = name.clone();
                        Settings::update(cx, |s| s.theme = name);
                        this.theme_menu = None;
                        cx.notify();
                    }))
            });
            let card = metor_gpui::menu::menu_card(cx)
                .id("theme-menu")
                .occlude()
                .on_hover(|inside, _, cx| {
                    if !*inside {
                        Self::preview(None, cx);
                    }
                })
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if this.theme_menu.take().is_some() {
                        Self::preview(None, cx);
                        cx.notify();
                    }
                }))
                .children(items);
            metor_gpui::menu::floating(
                ("theme-menu-fade", opened),
                None,
                gpui::Anchor::TopLeft,
                card,
                cx,
            )
        });
        div().child(trigger).children(menu)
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
                    Err(e) => this.error = Some(format!("Failed to apply settings: {e}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Signs out. A provider session is ended on the server first, so the token stops working
    /// everywhere; a pasted token is only forgotten here, since it outlives any sign-out.
    fn sign_out(&mut self, cx: &mut Context<Self>) {
        if self.signing_out {
            return;
        }
        let forget = |cx: &mut App| {
            crate::store::Stores::clear(cx);
            cx.update_global::<Session, _>(|s, _| s.sign_out());
        };
        let s = session(cx);
        let generation = s.generation();
        let Some(client) = s.client().cloned().filter(|_| s.is_session()) else {
            forget(cx);
            return;
        };
        self.signing_out = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = client.sign_out().await;
            let _ = this.update(cx, |this, cx| {
                this.signing_out = false;
                cx.notify();
            });
            cx.update(|cx| {
                if session(cx).generation() != generation {
                    return;
                }
                // A 401 means the session had already ended, which is what was asked for. The
                // notice goes first: the sign-in page reads it when it opens.
                if let Err(e) = result
                    && !crate::session::is_unauthorized(&e)
                {
                    cx.update_global::<Session, _>(|s, _| {
                        s.notice = Some(format!(
                            "Signed out locally, but failed to revoke the server session: {e}"
                        ));
                    });
                }
                forget(cx);
            });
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
            CallerInfo::Session { provider, name, .. } => {
                format!("{name}, signed in with {provider}")
            }
        });
        let expiry = session
            .info
            .as_ref()
            .map(|info| match info.token_expires_at {
                Some(at) if at > now => {
                    format!("{} (in {})", time.absolute(at), format_duration(at - now))
                }
                Some(at) => format!("{} (expired)", time.absolute(at)),
                None => "Never".to_string(),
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
                        let input = cx.new(|cx| Input::new("Paste new token", cx));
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
                .child(if self.signing_out {
                    button("sign-out", "Signing out", cx)
                } else {
                    button("sign-out", "Sign out", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx)))
                }),
        };
        let label = if self.checking {
            "Applying"
        } else {
            "Apply"
        };
        card(cx)
            .child(heading("Connection & token", cx))
            .child(field(
                "Server URL",
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().w(px(360.0)).max_w_full().child(self.api_url.clone()))
                    .child(
                        primary_button("connection-apply", label, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
                cx,
            ))
            .child(field("Token", token_row, cx))
            .child(field(
                "Signed in as",
                caller.unwrap_or_else(|| "—".into()),
                cx,
            ))
            .child(field(
                "Token expires",
                expiry.unwrap_or_else(|| "—".into()),
                cx,
            ))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
    }

    fn minting(&self, cx: &App) -> impl IntoElement {
        let theme = theme(cx);
        let command = "metor-ci auth mint --role user --private-key <root.key> --ttl 30d";
        card(cx)
            .child(heading("Create a token", cx))
            .child(
                div()
                    .text_color(muted(cx))
                    .child("Create tokens with the CLI on a machine that has access to the root key:"),
            )
            .child(
                crate::views::menus::copyable(
                    div()
                        .id("mint-command-box")
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(CONTROL_RADIUS))
                        .bg(theme.bg_secondary)
                        .text_color(theme.text_primary)
                        .child(SelectableText::new("mint-command", command)),
                    "Copy command",
                    command.to_string(),
                ),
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
                    "Runner stale timeout",
                    format_duration(chrono::TimeDelta::seconds(
                        info.runner_stale_after_secs as i64,
                    )),
                ),
                (
                    "Event retention",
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
            None => vec![("Server", "Not connected".to_string())],
        };
        let health = match health {
            Some(h) if h.watch_stalled => format!("{} (live updates delayed)", h.status),
            Some(h) => format!("{} (live updates active)", h.status),
            None => "Unknown".to_string(),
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
        let settings = settings(cx).clone();
        card(cx)
            .child(heading("Appearance", cx))
            .child(field("Theme", self.theme_select(cx), cx))
            .child(field(
                "Density",
                selector(
                    "density",
                    &[
                        ("Compact", Density::Compact),
                        ("Comfortable", Density::Comfortable),
                    ],
                    settings.density,
                    |density, cx| Settings::update(cx, |s| s.density = density),
                    cx,
                ),
                cx,
            ))
            .child(field(
                "Timestamps",
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(selector(
                        "times-relative",
                        &[("Relative", true), ("Absolute", false)],
                        settings.relative_times,
                        |relative, cx| Settings::update(cx, |s| s.relative_times = relative),
                        cx,
                    ))
                    .child(selector(
                        "times-zone",
                        &[("Local", false), ("UTC", true)],
                        settings.utc,
                        |utc, cx| Settings::update(cx, |s| s.utc = utc),
                        cx,
                    )),
                cx,
            ))
            .child(field(
                "Motion",
                selector(
                    "motion",
                    &[
                        ("Full", Motion::Full),
                        ("Reduced", Motion::Reduced),
                        ("Off", Motion::Off),
                    ],
                    settings.motion,
                    |motion, cx| Settings::update(cx, |s| s.motion = motion),
                    cx,
                ),
                cx,
            ))
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(crate::views::common::page_header("Settings", cx))
            .child(
                div()
                    .id("settings")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .p(px(16.0))
                    .child(self.connection(cx))
                    .child(self.minting(cx))
                    .child(self.server(cx))
                    .child(self.appearance(cx)),
            )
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
