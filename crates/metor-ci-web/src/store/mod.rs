//! Live API state: one store entity per open query, fed by a list and then a watch.
//!
//! [`Stores::open`] hands every view asking for the same query the same entity. The registry
//! only holds weak handles, so once the last view drops its handle the store is released, and
//! with it the task that feeds it, which closes the socket.

pub mod family;
pub mod logs;
pub mod reduce;

use std::collections::{HashMap, HashSet};

use futures_util::StreamExt;
use gpui::{
    AnyWeakEntity, App, AppContext, AsyncApp, BorrowAppContext, Context, Entity, EntityId, Global,
    SharedString, Task, WeakEntity,
};
use metor_ci_client::{Backoff, Client, Error, WatchUpdate};
use metor_ci_types::api::{Order, PageParams, Ref, Resource};
use metor_ci_types::{Event, Object};

use self::reduce::{Items, Matches};
use crate::session::{Health, Session, session};

/// Objects per page of a paged store.
pub const PAGE_SIZE: u32 = 50;

/// What a store holds: the matches of a filter, a page of them at a time, or one object.
#[derive(Clone, Debug)]
pub enum Scope<R: Resource> {
    /// Every match, oldest first.
    All(R::Filter),
    /// Matches newest first, one page at a time ("load more").
    Paged(R::Filter),
    /// One object by id.
    One(R::Id),
}

impl<R: Resource> Scope<R> {
    /// The registry key: the collection, the scope kind and the filter's query string.
    fn key(&self) -> String {
        // The pairs a filter carries outside serde, such as `meta.*`, tell stores apart too.
        let filter = |kind: &str, filter: &R::Filter| {
            format!(
                "{}:{kind}:{}:{:?}",
                R::TYPE.url_segment(),
                serde_json::to_string(filter).unwrap_or_default(),
                R::extra_query(filter)
            )
        };
        match self {
            Self::All(f) => filter("all", f),
            Self::Paged(f) => filter("paged", f),
            Self::One(id) => format!("{}:one:{id}", R::TYPE.url_segment()),
        }
    }

    fn order(&self) -> Order {
        match self {
            Self::Paged(_) => Order::Desc,
            Self::All(_) | Self::One(_) => Order::Asc,
        }
    }
}

/// Where a store's feed is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The first list is in flight.
    Loading,
    /// Listed and watching.
    Live,
    /// The socket dropped and is reconnecting; the items are as of the drop.
    Reconnecting,
    /// The feed stopped for good, such as a 404 or a filter the server rejects.
    Failed(SharedString),
}

/// The live result of one query.
pub struct Store<R: Resource> {
    pub items: Items<R>,
    pub status: Status,
    scope: Scope<R>,
    /// A "load more" or refresh request in flight.
    pub busy: bool,
    _feed: Task<()>,
}

/// The objects a store keeps: what its query matches.
fn keeps<R: Resource>(scope: &Scope<R>, object: &Object<R>) -> bool
where
    R::Filter: Matches<R>,
{
    match scope {
        Scope::All(filter) | Scope::Paged(filter) => filter.matches(object),
        Scope::One(id) => object.id == *id,
    }
}

impl<R: Resource> Store<R>
where
    R::Filter: Matches<R>,
{
    fn new(scope: Scope<R>, cx: &mut Context<Self>) -> Self {
        let client = session(cx).client().cloned();
        let feed = match client {
            Some(client) => {
                let scope = scope.clone();
                cx.spawn(async move |this, cx| feed(this, client, scope, cx).await)
            }
            None => Task::ready(()),
        };
        let id = cx.entity_id();
        cx.on_release(move |_, cx| Links::forget(id, cx)).detach();
        Self {
            items: Items::new(scope.order()),
            status: Status::Loading,
            scope,
            busy: false,
            _feed: feed,
        }
    }

    pub fn scope(&self) -> &Scope<R> {
        &self.scope
    }

    /// The one object of a [`Scope::One`] store, once loaded.
    pub fn object(&self) -> Option<&Object<R>> {
        self.items.iter().next()
    }

    /// Whether a paged store has more pages.
    pub fn has_more(&self) -> bool {
        self.items.edge().is_some()
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        if self.status == status {
            return;
        }
        let id = cx.entity_id();
        cx.update_global::<Links, _>(|links, _| {
            if status == Status::Reconnecting {
                links.reconnecting.insert(id);
            } else {
                links.reconnecting.remove(&id);
            }
        });
        self.status = status;
        cx.notify();
    }

    /// Loads the next page of a paged store.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        let (Scope::Paged(filter), Some(after)) = (&self.scope, self.items.edge()) else {
            return;
        };
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let filter = filter.clone();
        let page = PageParams {
            limit: Some(PAGE_SIZE),
            after: Some(after.into()),
            order: Some(Order::Desc),
        };
        cx.spawn(async move |this, cx| {
            let result = client.api::<R>().list(&filter, &page).await;
            this.update(cx, |store, cx| {
                store.busy = false;
                match result {
                    Ok(page) => store.items.extend_page(page.items, page.next_after),
                    Err(e) => fail(store, &e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Lists an [`Scope::All`] store again, for changes that emit no event: runner heartbeats
    ///  only restamp `last_seen`.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Scope::All(filter) = &self.scope else {
            return;
        };
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let filter = filter.clone();
        cx.spawn(async move |this, cx| {
            let Ok((items, _)) = client.api::<R>().snapshot(filter).await else {
                return;
            };
            this.update(cx, |store, cx| {
                let ctx = session(cx).derive_ctx();
                store.items.refresh(items);
                store
                    .items
                    .for_each_mut(|o| o.derived = o.spec.derive(&ctx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Ends a store's feed on `error`: a 401 signs out, anything else shows as failed.
fn fail<R: Resource>(store: &mut Store<R>, error: &Error, cx: &mut Context<Store<R>>)
where
    R::Filter: Matches<R>,
{
    if Session::expire(error, cx) {
        return;
    }
    let message = if error.is_not_found() {
        "not found".to_string()
    } else {
        error.to_string()
    };
    store.set_status(Status::Failed(message.into()), cx);
}

/// The first list of a scope: the objects, the next page's cursor and the watch cursor.
// The client's `Error` is large by design; boxing it here alone would buy nothing.
#[allow(clippy::result_large_err)]
async fn first_list<R: Resource>(
    client: &Client,
    scope: &Scope<R>,
) -> Result<(Vec<Object<R>>, Option<i64>, i64), Error> {
    let api = client.api::<R>();
    match scope {
        Scope::All(filter) => {
            let (items, as_of) = api.snapshot(filter.clone()).await?;
            Ok((items, None, as_of))
        }
        Scope::Paged(filter) => {
            let page = PageParams {
                limit: Some(PAGE_SIZE),
                after: None,
                order: Some(Order::Desc),
            };
            let page = api.list(filter, &page).await?;
            Ok((page.items, page.next_after, page.as_of))
        }
        Scope::One(id) => {
            let object = api.get(Ref::Id(*id)).await?;
            let version = object.version;
            Ok((vec![object], None, version))
        }
    }
}

/// The task behind a store: list, then watch from the list's `as_of`; list again after a
/// resync.
async fn feed<R: Resource>(
    this: WeakEntity<Store<R>>,
    client: Client,
    scope: Scope<R>,
    cx: &mut AsyncApp,
) where
    R::Filter: Matches<R>,
{
    let api = client.api::<R>();
    let mut backoff = Backoff::default();
    loop {
        let (items, next, mut as_of) = match first_list(&client, &scope).await {
            Ok(list) => list,
            Err(e) if e.is_transient() => {
                let alive = this.update(cx, |store, cx| store.set_status(Status::Reconnecting, cx));
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(backoff.next_delay()).await;
                continue;
            }
            Err(e) => {
                this.update(cx, |store, cx| fail(store, &e, cx)).ok();
                return;
            }
        };
        let alive = this.update(cx, |store, cx| {
            store.items.reset(items, next);
            store.set_status(Status::Live, cx);
            cx.notify();
        });
        if alive.is_err() {
            return;
        }
        let mut resync = false;
        let mut saw_event = false;
        // Whether the watch dropped since the list, so a resync may hide a missed event.
        let mut dropped = false;
        'watch: loop {
            let watch = match &scope {
                Scope::All(filter) | Scope::Paged(filter) => api.watch(filter.clone(), Some(as_of)),
                Scope::One(id) => api.watch_one(Ref::Id(*id), Some(as_of)),
            };
            let mut watch = Box::pin(watch.with_status());
            while let Some(update) = watch.next().await {
                if let Err(Error::ResyncRequired { oldest_seq, .. }) = update {
                    // An object's version is the seq of its last event, which falls below the
                    // watermark once that event is pruned. Its events after the fetch all come
                    // after the watermark, so watching from there misses nothing.
                    let pruned_through = oldest_seq - 1;
                    if matches!(scope, Scope::One(_))
                        && !saw_event
                        && !dropped
                        && pruned_through > as_of
                    {
                        as_of = pruned_through;
                        continue 'watch;
                    }
                    resync = true;
                    break 'watch;
                }
                match update {
                    Ok(WatchUpdate::Event(event)) => {
                        saw_event = true;
                        backoff.reset();
                        let alive = this.update(cx, |store, cx| apply(store, event, cx));
                        if alive.is_err() {
                            return;
                        }
                    }
                    Ok(WatchUpdate::Lost(_)) => {
                        dropped = true;
                        let alive = this.update(cx, |store, cx| {
                            store.set_status(Status::Reconnecting, cx);
                            Health::check(cx);
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    Ok(WatchUpdate::Restored) => {
                        backoff.reset();
                        let alive = this.update(cx, |store, cx| store.set_status(Status::Live, cx));
                        if alive.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        this.update(cx, |store, cx| fail(store, &e, cx)).ok();
                        return;
                    }
                }
            }
            break;
        }
        if !resync || !saw_event {
            let alive = this.update(cx, |store, cx| store.set_status(Status::Reconnecting, cx));
            if alive.is_err() {
                return;
            }
            cx.background_executor().timer(backoff.next_delay()).await;
        }
    }
}

fn apply<R: Resource>(store: &mut Store<R>, event: Event<R>, cx: &mut Context<Store<R>>)
where
    R::Filter: Matches<R>,
{
    let scope = &store.scope;
    store.items.apply(event, |object| keeps(scope, object));
    cx.notify();
}

/// The open stores, by query.
#[derive(Default)]
pub struct Stores {
    open: HashMap<String, AnyWeakEntity>,
}

impl Global for Stores {}

impl Stores {
    /// The store for `scope`, shared with every other view that has it open.
    pub fn open<R: Resource>(scope: Scope<R>, cx: &mut App) -> Entity<Store<R>>
    where
        R::Filter: Matches<R>,
    {
        let key = scope.key();
        let existing = cx
            .default_global::<Stores>()
            .open
            .get(&key)
            .and_then(AnyWeakEntity::upgrade)
            .and_then(|entity| entity.downcast::<Store<R>>().ok());
        if let Some(store) = existing {
            return store;
        }
        let store = cx.new(|cx| Store::new(scope, cx));
        let stores = cx.global_mut::<Stores>();
        stores.open.retain(|_, weak| weak.upgrade().is_some());
        stores.open.insert(key, store.downgrade().into());
        store
    }

    /// Drops every store, for sign-out: their feeds hold the old token.
    pub fn clear(cx: &mut App) {
        cx.default_global::<Stores>().open.clear();
    }
}

/// Which stores are reconnecting, for the banner.
#[derive(Default)]
pub struct Links {
    reconnecting: HashSet<EntityId>,
}

impl Global for Links {}

impl Links {
    /// Whether any open store's socket is reconnecting.
    pub fn any_reconnecting(cx: &App) -> bool {
        cx.try_global::<Links>()
            .is_some_and(|links| !links.reconnecting.is_empty())
    }

    fn forget(id: EntityId, cx: &mut App) {
        if let Some(links) = cx.try_global::<Links>()
            && links.reconnecting.contains(&id)
        {
            cx.global_mut::<Links>().reconnecting.remove(&id);
        }
    }
}
