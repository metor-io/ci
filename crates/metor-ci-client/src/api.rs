//! [`Api`]: typed CRUD, paging and conflict retries on one resource collection.

use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt, TryStreamExt, pin_mut};
use metor_ci_types::api::{
    CreateRunner, ListResponse, Order, PageParams, Put, Ref, Resource, headers, list, routes,
};
use metor_ci_types::{Code, Job, JobId, JobState, Object, Runner};
use reqwest::Method;
use serde_json::Value;

use crate::backoff::Backoff;
use crate::{Client, Result};

const RETRY_ATTEMPTS: u32 = 20;
const RETRY_BASE: Duration = Duration::from_millis(5);
const RETRY_CAP: Duration = Duration::from_millis(500);

/// What a [`Api::retry_on_conflict`] closure wants done with the object it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mutate {
    /// PUT the mutated object.
    Write,
    /// Leave the object alone and return it as is.
    Skip,
}

/// Typed access to one resource collection, such as `/jobs`.
pub struct Api<R: Resource> {
    pub(crate) client: Client,
    _r: PhantomData<fn() -> R>,
}

impl<R: Resource> Clone for Api<R> {
    fn clone(&self) -> Self {
        Self::new(self.client.clone())
    }
}

impl<R: Resource> std::fmt::Debug for Api<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api").field("path", &R::PATH).finish()
    }
}

impl<R: Resource> Api<R> {
    pub(crate) fn new(client: Client) -> Self {
        Self {
            client,
            _r: PhantomData,
        }
    }

    /// One page of the collection.
    pub async fn list(
        &self,
        filter: &R::Filter,
        page: &PageParams,
    ) -> Result<ListResponse<Object<R>>> {
        let req = self
            .client
            .request(Method::GET, &routes::collection::<R>())
            .query(page)
            .query(filter);
        self.client.send(req).await
    }

    /// Every page of the collection in `order`, largest pages first to last.
    fn pages(
        &self,
        filter: R::Filter,
        order: Order,
    ) -> impl Stream<Item = Result<ListResponse<Object<R>>>> + Send + 'static {
        let api = self.clone();
        async_stream::try_stream! {
            let mut page = PageParams { limit: Some(list::MAX_LIMIT), after: None, order: Some(order) };
            loop {
                let resp = api.list(&filter, &page).await?;
                let next = resp.next_after;
                yield resp;
                match next {
                    Some(after) => page.after = Some(after),
                    None => break,
                }
            }
        }
    }

    /// Every object matching `filter`, following `next_after` across pages.
    pub fn list_all(
        &self,
        filter: R::Filter,
        order: Order,
    ) -> impl Stream<Item = Result<Object<R>>> + Send + 'static {
        self.pages(filter, order).flat_map(|page| {
            let items: Vec<Result<Object<R>>> = match page {
                Ok(p) => p.items.into_iter().map(Ok).collect(),
                Err(e) => vec![Err(e)],
            };
            futures_util::stream::iter(items)
        })
    }

    /// Every object matching `filter`, oldest first, with the event high-water mark (`as_of`) of
    /// the first page: a gap-free starting point for [`Self::watch`].
    pub async fn snapshot(&self, filter: R::Filter) -> Result<(Vec<Object<R>>, i64)> {
        let pages = self.pages(filter, Order::Asc);
        pin_mut!(pages);
        let mut items = Vec::new();
        let mut as_of = None;
        while let Some(page) = pages.try_next().await? {
            as_of.get_or_insert(page.as_of);
            items.extend(page.items);
        }
        Ok((items, as_of.unwrap_or_default()))
    }

    /// `GET /{type}/{ref}`.
    pub async fn get(&self, r: impl Into<Ref<R>>) -> Result<Object<R>> {
        let req = self
            .client
            .request(Method::GET, &routes::item_path(&r.into()));
        self.client.send(req).await
    }

    /// `POST /{type}`.
    pub async fn create(&self, body: &R::Create) -> Result<Object<R>> {
        let req = self
            .client
            .request(Method::POST, &routes::collection::<R>())
            .json(body);
        self.client.send(req).await
    }

    /// `PUT /{type}/{id}` with the body `version` and a matching `If-Match` (D33).
    pub async fn update(&self, obj: &Object<R>) -> Result<Object<R>> {
        let req = self
            .client
            .request(Method::PUT, &routes::item_path::<R>(&Ref::Id(obj.id)))
            .header(reqwest::header::IF_MATCH, headers::etag(obj.version))
            .json(&Put::from(obj));
        self.client.send(req).await
    }

    /// `DELETE /{type}/{ref}` without a version check.
    pub async fn delete(&self, r: impl Into<Ref<R>>) -> Result<()> {
        let req = self
            .client
            .request(Method::DELETE, &routes::item_path(&r.into()));
        self.client.send_empty(req).await
    }

    /// `DELETE /{type}/{id}?version=N`: fails with `version_conflict` if `obj` is stale.
    pub async fn delete_if(&self, obj: &Object<R>) -> Result<()> {
        let req = self
            .client
            .request(Method::DELETE, &routes::item_path::<R>(&Ref::Id(obj.id)))
            .query(&[("version", obj.version)]);
        self.client.send_empty(req).await
    }

    /// GETs the object, then runs [`Self::retry_on_conflict_from`].
    pub async fn retry_on_conflict<F>(&self, r: impl Into<Ref<R>>, f: F) -> Result<Object<R>>
    where
        F: FnMut(&mut Object<R>) -> Result<Mutate>,
    {
        let current = self.get(r).await?;
        self.retry_on_conflict_from(current, f).await
    }

    /// Applies `f` and PUTs the result; on `version_conflict` re-applies `f` to the server's
    /// current object and tries again.
    ///
    /// The first conflict is retried at once with the object from `details.current`. Later ones
    /// mean real contention: the loop backs off (full jitter, 5 ms base, 500 ms cap) and
    /// re-reads, since anything held across the sleep is likely stale again. After 20 failed
    /// attempts the last conflict is returned.
    ///
    /// `f` must be a pure function of its input; it may return [`Error::Aborted`](crate::Error::Aborted)
    /// to stop.
    pub async fn retry_on_conflict_from<F>(&self, current: Object<R>, mut f: F) -> Result<Object<R>>
    where
        F: FnMut(&mut Object<R>) -> Result<Mutate>,
    {
        let mut obj = current;
        let mut backoff = Backoff::new(RETRY_BASE, RETRY_CAP);
        let mut attempt = 1;
        loop {
            if f(&mut obj)? == Mutate::Skip {
                return Ok(obj);
            }
            let conflict = match self.update(&obj).await {
                Err(e) if e.is_conflict() && attempt < RETRY_ATTEMPTS => e,
                res => return res,
            };
            obj = match conflict.conflict_current() {
                Some(cur) if attempt == 1 => cur,
                _ => {
                    backoff.sleep().await;
                    self.get(Ref::Id(obj.id)).await?
                }
            };
            tracing::debug!(id = %obj.id, version = obj.version, attempt, "version conflict; retrying");
            attempt += 1;
        }
    }
}

impl Api<Job> {
    /// Cancels a job using the right form for its state (D51), retrying on conflict.
    ///
    /// `blocked`/`pending` become `cancelled`; `claimed`/`running` become `cancelling` with the
    /// current runner. Cancelling or terminal jobs are returned unchanged. The timestamps sent
    /// are placeholders; the server stamps the transition.
    pub async fn cancel(&self, id: JobId) -> Result<Object<Job>> {
        self.retry_on_conflict(id, |job| {
            let next = match &job.spec.state {
                JobState::Blocked | JobState::Pending => JobState::Cancelled {
                    runner_id: None,
                    started_at: None,
                    finished_at: DateTime::<Utc>::default(),
                },
                JobState::Claimed { runner_id, .. } | JobState::Running { runner_id, .. } => {
                    JobState::Cancelling {
                        started_at: None,
                        runner_id: *runner_id,
                        requested_at: DateTime::<Utc>::default(),
                    }
                }
                _ => return Ok(Mutate::Skip),
            };
            job.spec.state = next;
            Ok(Mutate::Write)
        })
        .await
    }
}

impl Api<Runner> {
    /// Registers this runner (D34): creates it, or replaces the existing object's metadata.
    ///
    /// GET by name; on 404 POST, and if that races with another registration (409
    /// `already_exists`) GET again. An existing runner's `metadata` is replaced via
    /// [`Self::retry_on_conflict_from`].
    pub async fn register(
        &self,
        name: &str,
        metadata: BTreeMap<String, Value>,
    ) -> Result<Object<Runner>> {
        let current = match self.get(Ref::Name(name.into())).await {
            Ok(cur) => cur,
            Err(e) if e.is_not_found() => {
                let body = CreateRunner {
                    name: name.into(),
                    metadata: metadata.clone(),
                };
                match self.create(&body).await {
                    Ok(created) => return Ok(created),
                    Err(e) if e.is(Code::AlreadyExists) => self.get(Ref::Name(name.into())).await?,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        self.retry_on_conflict_from(current, |r| {
            r.spec.metadata.clone_from(&metadata);
            Ok(Mutate::Write)
        })
        .await
    }

    /// Heartbeat (D35): PUTs the cached object, which only restamps `last_seen` and keeps the
    /// version. On `version_conflict` it adopts the server's current object and retries once.
    pub async fn touch(&self, me: &Object<Runner>) -> Result<Object<Runner>> {
        match self.update(me).await {
            Err(e) if e.is_conflict() => {
                let current = match e.conflict_current() {
                    Some(cur) => cur,
                    None => self.get(Ref::Id(me.id)).await?,
                };
                self.update(&current).await
            }
            res => res,
        }
    }
}
