//! The metor-ci web GUI: a gpui app that runs in the browser through gpui_platform_web.
//!
//! It is plain gpui, built single-threaded for `wasm32-unknown-unknown`. Native builds
//! exist for tests: the browser seams in [`platform`] keep their state in memory there.
//!
//! The pieces: [`route`] maps URLs to pages, [`session`] holds the token and server info,
//! [`store`] keeps API state live from list and watch calls, and [`views`] draws it.

pub mod actions;
pub mod app;
pub mod log;
pub mod plan_edit;
pub mod platform;
pub mod project;
pub mod route;
pub mod session;
pub mod settings;
pub mod store;
pub mod tone;
pub mod topo;
pub mod views;

#[cfg(test)]
mod tests;

use gpui::App;

pub use app::Root;

/// Installs the app's globals: metor-gpui's theme and fonts, the saved settings and session.
pub fn init(cx: &mut App) {
    metor_gpui::init(cx);
    settings::Settings::load().install(cx);
    cx.set_global(session::Session::load());
    cx.set_global(store::Stores::default());
}

/// Starts the app in the browser: one window over the page's canvas.
#[cfg(target_family = "wasm")]
pub fn run() {
    use gpui::{AppContext, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size};

    gpui_platform::web_init();
    gpui_platform::application()
        .with_assets(metor_gpui::IconAssets)
        .run(|cx: &mut App| {
            init(cx);
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Root::new(window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
