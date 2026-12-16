//! Per-browser preferences: appearance, layout choices and log viewer toggles, kept in
//! `localStorage` as one JSON value.

use gpui::{App, Global};
use metor_gpui::{MotionPreference, ThemeRegistry, UiSettings};
use serde::{Deserialize, Serialize};

use crate::platform;

const KEY: &str = "metor-ci.settings";

/// The sidebar's width range in pixels.
pub const SIDEBAR_WIDTH: std::ops::RangeInclusive<f32> = 160.0..=400.0;

/// The job page's job list width range in pixels (D174).
pub const JOB_LIST_WIDTH: std::ops::RangeInclusive<f32> = 180.0..=480.0;

/// Preferences, held as a [`Global`]. Change them with [`Settings::update`], which saves and
/// applies them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// A metor-gpui palette name; unknown names fall back to Dark.
    pub theme: String,
    pub density: Density,
    /// Show "3m ago" instead of the date and time.
    pub relative_times: bool,
    /// Show times in UTC instead of the browser's zone.
    pub utc: bool,
    pub motion: Motion,
    pub sidebar_width: f32,
    /// Show the sidebar as a rail of icons.
    pub sidebar_collapsed: bool,
    /// Each list page's view, by page; pages not in it show the list.
    pub views: std::collections::BTreeMap<String, ListView>,
    /// The log viewer's per-chunk timestamp column.
    pub log_timestamps: bool,
    /// Wrap long log lines.
    pub log_wrap: bool,
    /// The project last worked in, which `/` opens (D166).
    pub last_project: Option<String>,
    /// The job page's job list width (D174).
    pub job_list_width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "Dark".to_string(),
            density: Density::Comfortable,
            relative_times: true,
            utc: false,
            motion: Motion::Full,
            sidebar_width: 220.0,
            sidebar_collapsed: false,
            views: std::collections::BTreeMap::new(),
            log_timestamps: false,
            log_wrap: false,
            last_project: None,
            job_list_width: 240.0,
        }
    }
}

impl Global for Settings {}

/// Row height of tables and lists.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    Compact,
    Comfortable,
}

impl Density {
    pub fn row_height(self) -> f32 {
        match self {
            Self::Compact => 24.0,
            Self::Comfortable => 30.0,
        }
    }
}

/// How much the UI animates. metor-gpui knows full and reduced motion; `Off` maps to reduced,
/// which already shows every state immediately.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    Full,
    Reduced,
    Off,
}

impl From<Motion> for MotionPreference {
    fn from(motion: Motion) -> Self {
        match motion {
            Motion::Full => Self::Full,
            Motion::Reduced | Motion::Off => Self::Reduced,
        }
    }
}

/// How a list page shows its objects.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ListView {
    /// Two-line row cards.
    #[default]
    #[serde(alias = "cards")]
    List,
    Table,
}

impl Settings {
    /// The view `page` shows.
    pub fn view(&self, page: &str) -> ListView {
        self.views.get(page).copied().unwrap_or_default()
    }

    /// The saved settings, or the defaults when there are none or they don't parse.
    pub fn load() -> Self {
        platform::load(KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// Installs these settings as the global and applies the theme and motion preference.
    pub fn install(self, cx: &mut App) {
        cx.set_global(UiSettings {
            motion: self.motion.into(),
            ..UiSettings::default()
        });
        let registry = cx.default_global::<ThemeRegistry>();
        let theme = registry.startup_theme(Some(&self.theme));
        metor_gpui::set_theme(cx, theme);
        cx.set_global(self);
    }

    /// Changes the settings, saves them and redraws. Unchanged settings aren't written.
    pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let mut settings = cx.global::<Settings>().clone();
        change(&mut settings);
        settings.sidebar_width = settings
            .sidebar_width
            .clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end());
        settings.job_list_width = settings
            .job_list_width
            .clamp(*JOB_LIST_WIDTH.start(), *JOB_LIST_WIDTH.end());
        if settings == *cx.global::<Settings>() {
            return;
        }
        if let Ok(json) = serde_json::to_string(&settings) {
            platform::save(KEY, &json);
        }
        settings.install(cx);
        cx.refresh_windows();
    }
}

/// The settings global.
pub fn settings(cx: &App) -> &Settings {
    cx.global::<Settings>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_or_broken_json_falls_back_to_defaults() {
        let partial: Settings = serde_json::from_str(r#"{"utc": true}"#).unwrap();
        assert!(partial.utc);
        assert_eq!(partial.theme, "Dark");
        assert!(serde_json::from_str::<Settings>("not json").is_err());
        assert_eq!(Settings::load(), Settings::default());
    }
}
