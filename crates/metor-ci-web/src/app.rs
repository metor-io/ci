//! The root view: the sidebar, the routed page and the status banner, plus navigation and the
//! app's keyboard shortcuts.

use std::time::Duration;

use futures_util::StreamExt;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Global, IntoElement, KeyDownEvent,
    MouseButton, MouseMoveEvent, Render, Subscription, Task, WeakEntity, Window, div, prelude::*,
    px,
};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::{
    Banner, Fade, SIDE_RAIL_WIDTH, StateTone, font_family, primary_modifier, selection, theme,
};

use crate::platform;
use crate::project::{Here, Projects, here};
use crate::route::{AccessTab, Route, Within};
use crate::session::{Health, Session, session};
use crate::settings::{SIDEBAR_WIDTH, Settings, settings};
use crate::store::{Links, Stores};
use crate::views::access::{AccessPage, ProviderPage};
use crate::views::common::{TEXT, link};
use crate::views::home::HomePage;
use crate::views::job::JobPage;
use crate::views::jobs::JobsPage;
use crate::views::login::LoginPage;
use crate::views::project::{ProjectPage, ProjectPicker};
use crate::views::queues::{QueuePage, QueuesPage};
use crate::views::runners::{RunnerPage, RunnersPage};
use crate::views::settings::SettingsPage;
use crate::views::sidebar::{Layout, NARROW_BELOW, SidebarMode, sidebar, toggle_sidebar};
use crate::views::specs::{SpecPage, SpecsPage};
use crate::views::webhooks::{WebhookPage, WebhooksPage};

/// How a navigation changes the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// A new entry, for moving to another page.
    Push,
    /// Replace the current entry, for refinements such as typing a filter.
    Replace,
}

/// Opens `route` as a new history entry, in the projects the current page shows.
pub fn navigate(route: Route, cx: &mut App) {
    navigate_with(route, History::Push, cx);
}

/// Opens `route`, changing the history as `history` says.
pub fn navigate_with(route: Route, history: History, cx: &mut App) {
    with_root(cx, move |root, cx| root.open(None, route, history, cx));
}

/// Opens `route` in `within`'s projects, such as after picking another project.
pub fn navigate_in(within: Within, route: Route, cx: &mut App) {
    with_root(cx, move |root, cx| {
        root.open(Some(within), route, History::Push, cx)
    });
}

/// Shows `route` in `within`'s projects in place of the current history entry, for a page that
/// turns out to belong to another project.
pub fn redirect_in(within: Within, route: Route, cx: &mut App) {
    with_root(cx, move |root, cx| {
        root.open(Some(within), route, History::Replace, cx)
    });
}

/// Opens the page at `location`, a path such as `/projects/ci/specs`, as a new history entry.
pub fn visit(location: String, cx: &mut App) {
    with_root(cx, move |root, cx| {
        if location != platform::location() {
            platform::push(&location);
        }
        root.show_location(&location, cx);
    });
}

/// The page showing now and the projects it shows.
pub fn current(cx: &App) -> Option<(Route, Within)> {
    let root = cx.try_global::<RootHandle>()?.0.upgrade()?;
    let root = root.read(cx);
    Some((root.route.clone(), root.within.clone()))
}

fn with_root(cx: &mut App, f: impl FnOnce(&mut Root, &mut Context<Root>) + 'static) {
    let Some(root) = cx.try_global::<RootHandle>().map(|r| r.0.clone()) else {
        return;
    };
    // Defer, since the caller is usually inside an update of the page this may replace.
    cx.defer(move |cx| {
        if let Some(root) = root.upgrade() {
            root.update(cx, f);
        }
    });
}

/// The root view, for [`navigate`].
struct RootHandle(WeakEntity<Root>);

impl Global for RootHandle {}

/// The page being shown.
enum Page {
    Login(Entity<LoginPage>),
    Home(Entity<HomePage>),
    Jobs(Entity<JobsPage>),
    Job(Entity<JobPage>),
    Runners(Entity<RunnersPage>),
    Runner(Entity<RunnerPage>),
    Queues(Entity<QueuesPage>),
    Queue(Entity<QueuePage>),
    Specs(Entity<SpecsPage>),
    Spec(Entity<SpecPage>),
    Webhooks(Entity<WebhooksPage>),
    Webhook(Entity<WebhookPage>),
    Access(Entity<AccessPage>),
    Provider(Entity<ProviderPage>),
    Settings(Entity<SettingsPage>),
    Project(Entity<ProjectPage>),
    NotFound(String),
    /// The project the URL names is loading.
    Loading,
    /// Nothing, while the page is being replaced.
    Empty,
}

/// The window's root view.
pub struct Root {
    route: Route,
    /// The projects project pages show; kept while a server page is open.
    within: Within,
    /// The [`Here`] the current page was built for, so a switch rebuilds it.
    built_for: Here,
    page: Page,
    picker: Entity<ProjectPicker>,
    /// Loads the project a URL names.
    resolving: Option<Task<()>>,
    focus: FocusHandle,
    /// `g` was pressed and the next key picks a section.
    chord: bool,
    /// The sidebar width while its edge is dragged.
    resizing: Option<f32>,
    /// How far the sidebar is expanded from its icon rail, sliding when the setting changes.
    sidebar_open: Fade,
    /// The collapse setting `sidebar_open` last slid toward.
    sidebar_collapsed: bool,
    /// How far the drawer has slid in over the page, in [`SidebarMode::Drawer`].
    drawer: Fade,
    /// Whether `drawer` last slid toward open.
    drawer_shown: bool,
    _subscriptions: Vec<Subscription>,
    _pops: Task<()>,
    refresh_task: Option<Task<()>>,
}

impl Root {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(RootHandle(cx.entity().downgrade()));
        cx.default_global::<Links>();
        let mut pops = platform::pops();
        let pops = cx.spawn(async move |this, cx| {
            while let Some(location) = pops.next().await {
                let alive = this.update(cx, |root, cx| root.show_location(&location, cx));
                if alive.is_err() {
                    return;
                }
            }
        });
        let subscriptions = vec![
            cx.observe_global::<Session>(|root, cx| root.session_changed(cx)),
            cx.observe_global::<Links>(|_, cx| cx.notify()),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // A provider sign-in came back: drop any old token so the login page takes the new one.
        if crate::views::login::Handoff::take(&platform::location()).is_some() {
            cx.update_global::<Session, _>(|s, _| s.sign_out());
        }
        let collapsed = cx
            .try_global::<Settings>()
            .is_some_and(|s| s.sidebar_collapsed);
        let last = cx
            .try_global::<Settings>()
            .and_then(|s| s.last_project.clone())
            .unwrap_or_else(|| metor_ci_types::DEFAULT_PROJECT.to_owned());
        let mut root = Self {
            route: Route::Home,
            within: Within::Project(last),
            built_for: Here::Nowhere,
            page: Page::Empty,
            picker: cx.new(ProjectPicker::new),
            resolving: None,
            focus,
            chord: false,
            resizing: None,
            sidebar_open: Fade::settled(if collapsed { 0.0 } else { 1.0 }),
            sidebar_collapsed: collapsed,
            drawer: Fade::settled(0.0),
            drawer_shown: false,
            _subscriptions: subscriptions,
            _pops: pops,
            refresh_task: None,
        };
        root.show_location(&platform::location(), cx);
        root.refresh_info(cx);
        root
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    /// The location of the page showing now, with its projects' prefix.
    pub fn location(&self) -> String {
        self.location_of(&self.route)
    }

    /// Whether the page showing is the "nothing here" one.
    pub fn not_found(&self) -> bool {
        matches!(self.page, Page::NotFound(_))
    }

    /// Whether the login page is showing.
    pub fn on_login(&self) -> bool {
        matches!(self.page, Page::Login(_))
    }

    /// The jobs page, if it is showing.
    pub fn jobs_page(&self) -> Option<&Entity<JobsPage>> {
        match &self.page {
            Page::Jobs(page) => Some(page),
            _ => None,
        }
    }

    /// The job page, if it is showing.
    pub fn job_page(&self) -> Option<&Entity<JobPage>> {
        match &self.page {
            Page::Job(page) => Some(page),
            _ => None,
        }
    }

    /// The project settings page, if it is showing.
    pub fn project_page(&self) -> Option<&Entity<ProjectPage>> {
        match &self.page {
            Page::Project(page) => Some(page),
            _ => None,
        }
    }

    /// The runners page, if it is showing.
    pub fn runners_page(&self) -> Option<&Entity<RunnersPage>> {
        match &self.page {
            Page::Runners(page) => Some(page),
            _ => None,
        }
    }

    /// The queues page, if it is showing.
    pub fn queues_page(&self) -> Option<&Entity<QueuesPage>> {
        match &self.page {
            Page::Queues(page) => Some(page),
            _ => None,
        }
    }

    /// The home page, if it is showing.
    pub fn home_page(&self) -> Option<&Entity<HomePage>> {
        match &self.page {
            Page::Home(page) => Some(page),
            _ => None,
        }
    }

    /// The specs page, if it is showing.
    pub fn specs_page(&self) -> Option<&Entity<SpecsPage>> {
        match &self.page {
            Page::Specs(page) => Some(page),
            _ => None,
        }
    }

    pub fn spec_page(&self) -> Option<&Entity<SpecPage>> {
        match &self.page {
            Page::Spec(page) => Some(page),
            _ => None,
        }
    }

    pub fn queue_page(&self) -> Option<&Entity<QueuePage>> {
        match &self.page {
            Page::Queue(page) => Some(page),
            _ => None,
        }
    }

    /// The login page, if it is showing.
    pub fn login_page(&self) -> Option<&Entity<LoginPage>> {
        match &self.page {
            Page::Login(page) => Some(page),
            _ => None,
        }
    }

    /// The Access page, if it is showing.
    pub fn access_page(&self) -> Option<&Entity<AccessPage>> {
        match &self.page {
            Page::Access(page) => Some(page),
            _ => None,
        }
    }

    /// The webhooks page, if it is showing.
    pub fn webhooks_page(&self) -> Option<&Entity<WebhooksPage>> {
        match &self.page {
            Page::Webhooks(page) => Some(page),
            _ => None,
        }
    }

    /// The webhook page, if it is showing.
    pub fn webhook_page(&self) -> Option<&Entity<WebhookPage>> {
        match &self.page {
            Page::Webhook(page) => Some(page),
            _ => None,
        }
    }

    /// The location of `route`: under the projects' prefix for a project page (D166).
    fn location_of(&self, route: &Route) -> String {
        if !route.in_project() {
            return route.to_string();
        }
        let path = route.to_string();
        let prefix = self.within.prefix();
        match path.strip_prefix('/') {
            Some("") => prefix,
            _ => format!("{prefix}{path}"),
        }
    }

    /// Navigates to `route` in `within`, or in the current projects, updating the URL bar and
    /// history.
    fn open(
        &mut self,
        within: Option<Within>,
        route: Route,
        history: History,
        cx: &mut Context<Self>,
    ) {
        if let Some(w) = within {
            self.within = w;
        }
        Layout::set_drawer(false, cx);
        // The All view has Home and Jobs only; the rest open in the last project.
        if self.within == Within::All && route.in_project() && !route.in_all() {
            let last = settings(cx)
                .last_project
                .clone()
                .unwrap_or_else(|| metor_ci_types::DEFAULT_PROJECT.to_owned());
            self.within = Within::Project(last);
        }
        let location = self.location_of(&route);
        if location != platform::location() {
            match history {
                History::Push => platform::push(&location),
                History::Replace => platform::replace(&location),
            }
        }
        self.show(route, cx);
    }

    /// Shows the page at `location`, without touching the history unless the location is an
    /// old one that redirects.
    fn show_location(&mut self, location: &str, cx: &mut Context<Self>) {
        let (within, rest) = Within::split(location);
        match within {
            Some(w) => {
                self.within = w;
                self.show(Route::within(&rest), cx);
            }
            None => {
                let route = Route::from(location);
                // Before projects, Home and the jobs lead to the last project's; a job keeps
                // its id, so its page is the same page. Pages by name are gone.
                match route {
                    Route::Home | Route::Jobs(_) | Route::Job(_) => {
                        self.open(None, route, History::Replace, cx)
                    }
                    route if route.in_project() => {
                        self.show(Route::NotFound(location.to_owned()), cx)
                    }
                    route => self.show(route, cx),
                }
            }
        }
    }

    /// Re-shows the current page, such as after signing in.
    fn reshow(&mut self, cx: &mut Context<Self>) {
        self.show(self.route.clone(), cx);
    }

    /// Shows `route` in `self.within` without touching the history, loading the project first
    /// when it isn't loaded.
    fn show(&mut self, route: Route, cx: &mut Context<Self>) {
        platform::set_title(&route.title());
        self.route = route.clone();
        if !session(cx).is_signed_in() {
            if !matches!(self.page, Page::Login(_)) {
                self.page = Page::Login(cx.new(LoginPage::new));
            }
            cx.notify();
            return;
        }
        Projects::open(cx);
        if route.in_project() && !matches!(route, Route::NotFound(_)) {
            match &self.within {
                Within::All if !route.in_all() => {
                    self.page = Page::NotFound(self.location_of(&route));
                    cx.notify();
                    return;
                }
                Within::All => crate::project::set(Here::All, cx),
                Within::Project(name) if here(cx).name() == Some(name) => {}
                Within::Project(name) => {
                    self.resolve(name.clone(), cx);
                    return;
                }
            }
            if let Within::Project(name) = &self.within
                && settings(cx).last_project.as_ref() != Some(name)
            {
                let name = name.clone();
                Settings::update(cx, move |s| s.last_project = Some(name));
            }
        }
        // Pages built for another project start over.
        if *here(cx) != self.built_for {
            self.built_for = here(cx).clone();
            self.page = Page::Empty;
        }
        self.page = match (route, &self.page) {
            (Route::Home, Page::Home(page)) => Page::Home(page.clone()),
            (Route::Home, _) => Page::Home(cx.new(HomePage::new)),
            (Route::SpecRun(name, n), Page::Job(page)) if page.read(cx).holds_run(&name, n, cx) => {
                page.update(cx, |page, cx| page.show_run(cx));
                Page::Job(page.clone())
            }
            (Route::SpecRun(name, n), _) => Page::Job(cx.new(|cx| JobPage::for_run(name, n, cx))),
            (Route::Jobs(filter), Page::Jobs(page)) => {
                page.update(cx, |page, cx| page.set_filter(filter, cx));
                Page::Jobs(page.clone())
            }
            (Route::Jobs(filter), _) => Page::Jobs(cx.new(|cx| JobsPage::new(filter, cx))),
            (Route::Job(job), Page::Job(page)) if page.read(cx).holds(job.id, cx) => {
                page.update(cx, |page, cx| page.show(job, cx));
                Page::Job(page.clone())
            }
            (Route::Job(job), _) => Page::Job(cx.new(|cx| JobPage::new(job, cx))),
            (Route::Runners, Page::Runners(page)) => Page::Runners(page.clone()),
            (Route::Runners, _) => Page::Runners(cx.new(RunnersPage::new)),
            (Route::Runner(name), Page::Runner(page)) if page.read(cx).name() == name => {
                Page::Runner(page.clone())
            }
            (Route::Runner(name), _) => Page::Runner(cx.new(|cx| RunnerPage::new(name, cx))),
            (Route::Specs, Page::Specs(page)) => Page::Specs(page.clone()),
            (Route::Specs, _) => Page::Specs(cx.new(SpecsPage::new)),
            (Route::Spec(name), Page::Spec(page)) if page.read(cx).name() == name => {
                Page::Spec(page.clone())
            }
            (Route::Spec(name), _) => Page::Spec(cx.new(|cx| SpecPage::new(name, cx))),
            (Route::Queues, Page::Queues(page)) => Page::Queues(page.clone()),
            (Route::Queues, _) => Page::Queues(cx.new(QueuesPage::new)),
            (Route::Queue(name), Page::Queue(page)) if page.read(cx).name() == name => {
                Page::Queue(page.clone())
            }
            (Route::Queue(name), _) => Page::Queue(cx.new(|cx| QueuePage::new(name, cx))),
            (Route::Webhooks, Page::Webhooks(page)) => Page::Webhooks(page.clone()),
            (Route::Webhooks, _) => Page::Webhooks(cx.new(WebhooksPage::new)),
            (Route::Webhook(name), Page::Webhook(page)) if page.read(cx).name() == name => {
                Page::Webhook(page.clone())
            }
            (Route::Webhook(name), _) => Page::Webhook(cx.new(|cx| WebhookPage::new(name, cx))),
            (Route::Access(tab), Page::Access(page)) => {
                page.update(cx, |page, cx| page.set_tab(tab, cx));
                Page::Access(page.clone())
            }
            (Route::Access(tab), _) => Page::Access(cx.new(|cx| AccessPage::new(tab, cx))),
            (Route::Provider(name), Page::Provider(page)) if page.read(cx).name() == name => {
                Page::Provider(page.clone())
            }
            (Route::Provider(name), _) => Page::Provider(cx.new(|cx| ProviderPage::new(name, cx))),
            (Route::Settings, Page::Settings(page)) => Page::Settings(page.clone()),
            (Route::Settings, _) => Page::Settings(cx.new(SettingsPage::new)),
            (Route::ProjectSettings, Page::Project(page)) => Page::Project(page.clone()),
            (Route::ProjectSettings, _) => Page::Project(cx.new(ProjectPage::new)),
            (Route::NotFound(path), _) => Page::NotFound(path),
        };
        cx.notify();
    }

    /// Loads project `name`, then shows the current page in it.
    fn resolve(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        self.page = Page::Loading;
        cx.notify();
        self.resolving = Some(cx.spawn(async move |root, cx| {
            let result = client.projects().get(name.as_str()).await;
            root.update(cx, |root, cx| {
                root.resolving = None;
                if root.within.project() != Some(name.as_str()) {
                    return;
                }
                match result {
                    Ok(project) => {
                        crate::project::set(Here::Project(project), cx);
                        root.reshow(cx);
                    }
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            root.page = Page::NotFound(format!("project {name}"));
                            cx.notify();
                        }
                    }
                }
            })
            .ok();
        }));
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let signed_in = session(cx).is_signed_in();
        let on_login = matches!(self.page, Page::Login(_));
        if signed_in == on_login {
            if !signed_in {
                self.refresh_task = None;
                Projects::close(cx);
                crate::project::set(Here::Nowhere, cx);
                Stores::clear(cx);
            }
            // Login and the page swap; the route the user asked for is kept.
            self.page = Page::Empty;
            self.reshow(cx);
            if signed_in && session(cx).info.is_none() {
                self.refresh_info(cx);
            }
        }
        cx.notify();
    }

    /// Re-reads `/info` for a saved token, and `/healthz`. A rejected token signs out; an
    /// unreachable server is retried.
    fn refresh_info(&mut self, cx: &mut Context<Self>) {
        let s = session(cx);
        let generation = s.generation();
        let Some(client) = s.client().cloned() else {
            self.refresh_task = None;
            return;
        };
        Health::check(cx);
        self.refresh_task = Some(cx.spawn(async move |_, cx| {
            loop {
                match client.info().await {
                    Ok(info) => {
                        cx.update(|cx| {
                            cx.update_global::<Session, _>(|session, _| {
                                if session.generation() == generation {
                                    session.set_info(info);
                                }
                            });
                        });
                        return;
                    }
                    Err(e) if e.is_transient() => {
                        cx.background_executor().timer(Duration::from_secs(5)).await;
                    }
                    Err(e) => {
                        cx.update(|cx| {
                            if session(cx).generation() == generation {
                                Session::expire(&e, cx);
                            }
                        });
                        return;
                    }
                }
            }
        }));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = &event.keystroke.modifiers;
        if primary_modifier(mods) && event.keystroke.key == "c" && selection::copy(cx) {
            return;
        }
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        if std::mem::take(&mut self.chord) {
            let route = match key {
                "h" => Route::Home,
                "j" => Route::jobs(),
                "r" => Route::Runners,
                "q" => Route::Queues,
                "p" => Route::Specs,
                "w" => Route::Webhooks,
                "a" => Route::Access(AccessTab::Providers),
                "s" => Route::Settings,
                _ => return,
            };
            navigate(route, cx);
            return;
        }
        let handled = match &self.page {
            Page::Jobs(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Home(page) => page.update(cx, |page, cx| page.key(key, cx)),
            Page::Job(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Runner(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Queue(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Spec(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Specs(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Webhook(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Access(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            Page::Provider(page) => page.update(cx, |page, cx| page.key(key, window, cx)),
            _ => false,
        };
        if handled {
            return;
        }
        match key {
            "escape" if Layout::get(cx).drawer_open => Layout::set_drawer(false, cx),
            "g" if session(cx).is_signed_in() => self.chord = true,
            "[" => toggle_sidebar(cx),
            _ => {}
        }
    }

    fn page_element(&self, cx: &App) -> AnyElement {
        match &self.page {
            Page::Login(page) => page.clone().into_any_element(),
            Page::Jobs(page) => page.clone().into_any_element(),
            Page::Home(page) => page.clone().into_any_element(),
            Page::Job(page) => page.clone().into_any_element(),
            Page::Runners(page) => page.clone().into_any_element(),
            Page::Runner(page) => page.clone().into_any_element(),
            Page::Queues(page) => page.clone().into_any_element(),
            Page::Queue(page) => page.clone().into_any_element(),
            Page::Specs(page) => page.clone().into_any_element(),
            Page::Spec(page) => page.clone().into_any_element(),
            Page::Webhooks(page) => page.clone().into_any_element(),
            Page::Webhook(page) => page.clone().into_any_element(),
            Page::Access(page) => page.clone().into_any_element(),
            Page::Provider(page) => page.clone().into_any_element(),
            Page::Settings(page) => page.clone().into_any_element(),
            Page::Project(page) => page.clone().into_any_element(),
            Page::Empty => div().into_any_element(),
            Page::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child("Loading the project…")
                .into_any_element(),
            Page::NotFound(path) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(format!("Nothing at {path}"))
                .child(link("not-found-jobs", "Go to jobs", Route::jobs(), cx))
                .into_any_element(),
        }
    }

    fn banner(&self, cx: &App) -> Option<Banner> {
        let stalled = session(cx).health.as_ref().is_some_and(|h| h.watch_stalled);
        if Links::any_reconnecting(cx) {
            Some(Banner::new(
                StateTone::Queued,
                "Reconnecting to the server…",
            ))
        } else if stalled {
            Some(Banner::new(
                StateTone::Queued,
                "The server reports that live updates are stalled; the page may lag behind.",
            ))
        } else {
            None
        }
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let root = div()
            .id("root")
            .key_context("Root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            // After an input lets go of focus, a click anywhere brings the shortcuts back.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|root, _, window, cx| {
                    if window.focused(cx).is_none() {
                        window.focus(&root.focus, cx);
                    }
                }),
            )
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family(font_family(cx))
            // The base every surface sits on: headers, selections and list rows are raised to
            // `bg_primary` above it.
            .bg(theme.bg_secondary)
            .text_color(theme.text_secondary)
            .text_size(px(TEXT));
        if matches!(self.page, Page::Login(_)) {
            return root.child(self.page_element(cx));
        }
        let viewport = f32::from(window.viewport_size().width);
        let mode = SidebarMode::for_width(viewport);
        // Below the rail width the rail is forced, whatever the remembered choice (D214).
        let collapsed = settings(cx).sidebar_collapsed || mode != SidebarMode::Full;
        if collapsed != self.sidebar_collapsed {
            self.sidebar_collapsed = collapsed;
            if collapsed {
                self.sidebar_open.exit(SECTION_SLIDE);
            } else {
                self.sidebar_open.enter(SECTION_SLIDE);
            }
        }
        let open = self.sidebar_open.opacity(window, cx);
        let width = self.resizing.unwrap_or(settings(cx).sidebar_width);
        let shown = SIDE_RAIL_WIDTH + (width - SIDE_RAIL_WIDTH) * open;
        let compact = collapsed && open == 0.0;
        let layout = Layout {
            sidebar: mode,
            narrow: viewport < NARROW_BELOW,
            drawer_open: mode == SidebarMode::Drawer && Layout::get(cx).drawer_open,
            sidebar_compact: mode != SidebarMode::Drawer && compact,
        };
        cx.set_global(layout);
        if layout.drawer_open != self.drawer_shown {
            self.drawer_shown = layout.drawer_open;
            if layout.drawer_open {
                self.drawer.enter(SECTION_SLIDE);
            } else {
                self.drawer.exit(SECTION_SLIDE);
            }
        }
        // The drawer slides in from the left as the scrim darkens, and back out on close.
        let slid = self.drawer.opacity(window, cx);
        let section = self.route.section();
        let root = root
            .on_mouse_move(cx.listener(|root, event: &MouseMoveEvent, _, cx| {
                if root.resizing.is_some() {
                    let x = f32::from(event.position.x);
                    root.resizing = Some(x.clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end()));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|root, _, _, cx| {
                    if let Some(width) = root.resizing.take() {
                        Settings::update(cx, |s| s.sidebar_width = width);
                    }
                }),
            )
            .when(mode != SidebarMode::Drawer, |root| {
                root.child(
                    div()
                        .relative()
                        .flex_none()
                        .w(px(shown))
                        .h_full()
                        .child(
                            div()
                                .size_full()
                                .overflow_hidden()
                                .border_r_1()
                                .border_color(theme.border_primary)
                                // Drawn at full width and clipped while sliding, so labels don't
                                // wrap mid-animation.
                                .child(
                                    div()
                                        .h_full()
                                        .w(px(if compact { SIDE_RAIL_WIDTH } else { width } - 1.0))
                                        .child(sidebar(
                                            section,
                                            compact,
                                            mode == SidebarMode::Full,
                                            &self.picker,
                                            cx,
                                        )),
                                ),
                        )
                        .when(!collapsed, |column| {
                            column.child(
                                div()
                                    .id("sidebar-edge")
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right(px(-3.0))
                                    .w(px(6.0))
                                    .cursor_col_resize()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |root, _, _, cx| {
                                            root.resizing = Some(width);
                                            cx.stop_propagation();
                                        }),
                                    ),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .children(self.banner(cx))
                    .child(div().flex_1().min_h_0().child(self.page_element(cx))),
            );
        // The drawer: the full sidebar over a scrim that closes it on a click.
        let scrim = metor_gpui::Theme::dim(theme.bg_primary, 0.7 * slid);
        let drawer_width = width.min(viewport - 48.0);
        root.when(slid > 0.0, |root| {
            root.child(
                div()
                    .id("drawer-scrim")
                    .absolute()
                    .inset_0()
                    .bg(scrim)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        Layout::set_drawer(false, cx);
                        cx.stop_propagation();
                    }),
            )
            .child(
                div()
                    .id("drawer")
                    .absolute()
                    .top_0()
                    .left(px(-drawer_width * (1.0 - slid)))
                    .h_full()
                    .w(px(drawer_width))
                    .bg(theme.bg_secondary)
                    .border_r_1()
                    .border_color(theme.border_primary)
                    .shadow_lg()
                    .occlude()
                    .child(sidebar(section, false, false, &self.picker, cx)),
            )
        })
        .children(self.picker.read(cx).dialog())
        .children(crate::views::menus::render(window, cx))
        .children(metor_gpui::Toasts::render(window, cx))
    }
}
