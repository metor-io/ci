//! The project the GUI works in (plan 17 §7, D166): one project, whose pages filter every list
//! by it, or all of them, for Home and Jobs.
//!
//! The root resolves the project a URL names before it builds a page, so pages read
//! [`here`] synchronously when they open their stores.

use gpui::{App, Entity, Global};
use metor_ci_client::ProjectApi;
use metor_ci_types::api::ProjectFilter;
use metor_ci_types::{Metadata, Object, Project, ProjectId};

use crate::session::session;
use crate::store::{Scope, Store, Stores};

/// The projects the open pages show.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Here {
    /// None yet: signed out, or the project is loading.
    #[default]
    Nowhere,
    Project(Object<Project>),
    All,
}

impl Global for Here {}

impl Here {
    /// The project's id, for list and watch filters; `None` for every project.
    pub fn id(&self) -> Option<ProjectId> {
        match self {
            Self::Project(p) => Some(p.id),
            Self::Nowhere | Self::All => None,
        }
    }

    /// The project's name.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Project(p) => Some(&p.name),
            Self::Nowhere | Self::All => None,
        }
    }

    /// The project's metadata, the last link in the nearest-repo chain (D151).
    pub fn metadata(&self) -> Option<&Metadata> {
        match self {
            Self::Project(p) => Some(&p.spec.metadata),
            Self::Nowhere | Self::All => None,
        }
    }

    /// The project's collections on the nested routes, for calls that name objects.
    pub fn api(&self, cx: &App) -> Option<ProjectApi> {
        Some(session(cx).client()?.project(self.name()?))
    }
}

/// The projects the open pages show.
pub fn here(cx: &App) -> &Here {
    static NOWHERE: Here = Here::Nowhere;
    cx.try_global::<Here>().unwrap_or(&NOWHERE)
}

/// Every project, kept live, for the selector and the project badges of the All view.
pub struct Projects(pub Entity<Store<Project>>);

impl Global for Projects {}

impl Projects {
    /// Opens the store unless it is open already.
    pub fn open<V: 'static>(cx: &mut gpui::Context<V>) {
        if cx.has_global::<Self>() {
            return;
        }
        let store = Stores::open(Scope::All(ProjectFilter::default()), cx);
        cx.set_global(Self(store));
    }

    /// Forgets the store, when signing out.
    pub fn close(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.remove_global::<Self>();
        }
    }

    /// Every project, oldest first.
    pub fn list(cx: &App) -> Vec<Object<Project>> {
        cx.try_global::<Self>()
            .map(|p| p.0.read(cx).items.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The name of project `id`, once the store has it.
    pub fn name(id: ProjectId, cx: &App) -> Option<String> {
        let store = cx.try_global::<Self>()?.0.read(cx);
        store
            .items
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
    }

    /// Project `id`'s metadata, once the store has it.
    pub fn metadata(id: ProjectId, cx: &App) -> Option<Metadata> {
        let store = cx.try_global::<Self>()?.0.read(cx);
        store
            .items
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.spec.metadata.clone())
    }
}

/// Sets the projects the pages show; observers hear of it only when it changes.
pub fn set(here: Here, cx: &mut App) {
    if cx.try_global::<Here>() != Some(&here) {
        cx.set_global(here);
    }
}

/// The projects store, for views that observe it.
pub fn store(cx: &App) -> Option<Entity<Store<Project>>> {
    cx.try_global::<Projects>().map(|p| p.0.clone())
}
