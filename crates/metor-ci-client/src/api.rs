//! [`Api`]: typed CRUD, paging and conflict retries on one resource collection.

use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt, TryStreamExt, pin_mut};
use metor_ci_types::api::{
    CreateArtifact, CreateIdToken, CreateJob, CreateRunner, Delivery, DeliveryList, DownloadLink,
    Enqueued, Form, GateSubmitted, HookResponse, IdTokenList, IssuedIdToken, JobFamily, JobFilter,
    ListResponse, LoginAttemptList, Order, PageParams, Preview, Put, Ref, Resource, SetSecret,
    SubmitGate, UploadUrl, headers, list, routes,
};
use metor_ci_types::{
    Artifact, ArtifactId, Code, DeliveryId, Event, IdentityProvider, Job, JobId, JobState,
    Metadata, Object, Queue, QueueEntryId, QueueId, Runner, TaskKey, Webhook,
};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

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

/// One project's collections, from [`Client::project`]: every path is under
/// `/projects/{project}` (D165).
#[derive(Clone, Debug)]
pub struct ProjectApi {
    pub(crate) client: Client,
    pub(crate) prefix: String,
}

impl ProjectApi {
    /// The project's jobs.
    pub fn jobs(&self) -> Api<Job> {
        self.api()
    }

    /// The project's JobSpecs.
    pub fn job_specs(&self) -> Api<metor_ci_types::spec::JobSpec> {
        self.api()
    }

    /// The project's artifacts.
    pub fn artifacts(&self) -> Api<Artifact> {
        self.api()
    }

    /// The project's queues.
    pub fn queues(&self) -> Api<Queue> {
        self.api()
    }

    /// The project's webhooks.
    pub fn webhooks(&self) -> Api<Webhook> {
        self.api()
    }

    /// Any collection under the project's prefix.
    pub fn api<R: Resource>(&self) -> Api<R> {
        Api::new(self.client.clone(), self.prefix.clone())
    }
}

/// Typed access to one resource collection: a flat one such as `/jobs`, or one project's such
/// as `/projects/ci/jobs` (D165).
pub struct Api<R: Resource> {
    pub(crate) client: Client,
    /// Prepended to every path: empty for the flat routes, `/projects/{p}` for a project's.
    pub(crate) prefix: String,
    _r: PhantomData<fn() -> R>,
}

impl<R: Resource> Clone for Api<R> {
    fn clone(&self) -> Self {
        Self::new(self.client.clone(), self.prefix.clone())
    }
}

impl<R: Resource> std::fmt::Debug for Api<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("prefix", &self.prefix)
            .field("path", &R::TYPE.url_segment())
            .finish()
    }
}

impl<R: Resource> Api<R> {
    pub(crate) fn new(client: Client, prefix: String) -> Self {
        Self {
            client,
            prefix,
            _r: PhantomData,
        }
    }

    /// Returns `path` under this handle's prefix.
    pub(crate) fn path(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }

    fn req(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, &self.path(path))
    }

    /// One page of the collection.
    pub async fn list(
        &self,
        filter: &R::Filter,
        page: &PageParams,
    ) -> Result<ListResponse<Object<R>>> {
        let req = self
            .req(Method::GET, &routes::collection::<R>())
            .query(page)
            .query(filter)
            .query(&R::extra_query(filter));
        self.client.send(req).await
    }

    /// Every page of the collection in `order`, largest pages first to last.
    fn pages(
        &self,
        filter: R::Filter,
        order: Order,
    ) -> impl Stream<Item = Result<ListResponse<Object<R>>>> + 'static {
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
    ) -> impl Stream<Item = Result<Object<R>>> + 'static {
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
        let req = self.req(Method::GET, &routes::item_path(&r.into()));
        self.client.send(req).await
    }

    /// `POST /{type}`.
    pub async fn create(&self, body: &R::Create) -> Result<Object<R>> {
        let req = self
            .req(Method::POST, &routes::collection::<R>())
            .json(body);
        self.client.send(req).await
    }

    /// `PUT /{type}/{id}` with the body `version` and a matching `If-Match`.
    pub async fn update(&self, obj: &Object<R>) -> Result<Object<R>> {
        let req = self
            .req(Method::PUT, &routes::item_path::<R>(&Ref::Id(obj.id)))
            .header(reqwest::header::IF_MATCH, headers::etag(obj.version))
            .json(&Put::from(obj));
        self.client.send(req).await
    }

    /// `DELETE /{type}/{ref}` without a version check.
    pub async fn delete(&self, r: impl Into<Ref<R>>) -> Result<()> {
        let req = self.req(Method::DELETE, &routes::item_path(&r.into()));
        self.client.send_empty(req).await
    }

    /// `DELETE /{type}/{id}?version=N`: fails with `version_conflict` if `obj` is stale.
    pub async fn delete_if(&self, obj: &Object<R>) -> Result<()> {
        let req = self
            .req(Method::DELETE, &routes::item_path::<R>(&Ref::Id(obj.id)))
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

/// What a `POST /jobs` produced.
#[derive(Clone, Debug, PartialEq)]
pub enum CreateJobOutcome {
    /// 201: the job exists.
    Created(Box<Object<Job>>),
    /// 202: the job waits in its queue as an entry.
    Enqueued(Enqueued),
}

/// What became of a queue entry.
#[derive(Clone, Debug, PartialEq)]
pub enum EntryOutcome {
    /// The queue popped the entry into this job.
    Popped(Box<Object<Job>>),
    /// The entry was removed without becoming a job, or the queue was deleted.
    Removed,
}

impl Api<Job> {
    /// `PATCH /jobs/{id}/metadata`: merges `patch` into the job's metadata; `null` removes a
    /// key.
    pub async fn merge_metadata(&self, id: JobId, patch: &Metadata) -> Result<Object<Job>> {
        let path = format!("{}/metadata", routes::item_path(&Ref::<Job>::Id(id)));
        self.client
            .send(self.req(Method::PATCH, &path).json(patch))
            .await
    }

    /// `PATCH /jobs/{id}/tasks/{key}/metadata`: merges `patch` into one task's metadata.
    pub async fn merge_task_metadata(
        &self,
        id: JobId,
        task: &TaskKey,
        patch: &Metadata,
    ) -> Result<Object<Job>> {
        let path = format!(
            "{}/tasks/{}/metadata",
            routes::item_path(&Ref::<Job>::Id(id)),
            task.as_str()
        );
        self.client
            .send(self.req(Method::PATCH, &path).json(patch))
            .await
    }

    /// `POST /jobs/{id}/id_tokens`: an ID token for the job, with the job's own token (plan 23).
    pub async fn id_token(&self, id: JobId, req: &CreateIdToken) -> Result<IssuedIdToken> {
        let path = routes::id_tokens_path(id);
        self.client
            .send(self.req(Method::POST, &path).json(req))
            .await
    }

    /// `GET /jobs/{id}/id_tokens`: the ID tokens issued to the job, oldest first.
    pub async fn id_tokens(&self, id: JobId) -> Result<IdTokenList> {
        let path = routes::id_tokens_path(id);
        self.client.send(self.req(Method::GET, &path)).await
    }

    /// `GET /jobs/{id}/family`: the job's whole family, with the `as_of` to watch it
    /// from.
    pub async fn family(&self, id: JobId) -> Result<JobFamily> {
        let path = format!("{}/family", routes::item_path(&Ref::<Job>::Id(id)));
        self.client.send(self.req(Method::GET, &path)).await
    }

    /// `POST /jobs`, accepting both answers: the created job, or the queue entry it became.
    ///
    /// [`Api::create`] decodes only a created object, so it fails on a 202; use this for any job
    /// that may name a queue.
    pub async fn submit(&self, body: &CreateJob) -> Result<CreateJobOutcome> {
        let req = self
            .req(Method::POST, &routes::collection::<Job>())
            .json(body);
        let (status, bytes) = self.client.send_status(req).await?;
        Ok(if status == reqwest::StatusCode::ACCEPTED {
            CreateJobOutcome::Enqueued(serde_json::from_slice(&bytes)?)
        } else {
            CreateJobOutcome::Created(Box::new(serde_json::from_slice(&bytes)?))
        })
    }

    /// The job popped from `entry` of `queue`, if there is one.
    pub async fn find_popped(
        &self,
        queue: QueueId,
        entry: QueueEntryId,
    ) -> Result<Option<Object<Job>>> {
        let filter = JobFilter {
            queue: Some(queue),
            ..JobFilter::default()
        };
        let jobs = self.list_all(filter, Order::Desc);
        pin_mut!(jobs);
        while let Some(job) = jobs.try_next().await? {
            if job.spec.queue_entry == Some(entry) {
                return Ok(Some(job));
            }
        }
        Ok(None)
    }

    /// `POST /jobs/{id}/submit`: submits an open gate with `args`, creating the jobs its function
    /// returns. Only the first submission counts; a later one fails with `gate_not_open`.
    pub async fn submit_gate(&self, id: JobId, args: Map<String, Value>) -> Result<GateSubmitted> {
        self.gate_call(id, "submit", args).await
    }

    /// `POST /jobs/{id}/preview`: the jobs that submitting an open gate with `args` would create,
    /// and where each would stand in line.
    pub async fn preview(&self, id: JobId, args: Map<String, Value>) -> Result<Preview> {
        self.gate_call(id, "preview", args).await
    }

    /// `POST /jobs/{id}/form`: what an open gate asks for with `args` so far, which needn't
    /// pass.
    pub async fn form(&self, id: JobId, args: Map<String, Value>) -> Result<Form> {
        self.gate_call(id, "form", args).await
    }

    async fn gate_call<T: DeserializeOwned>(
        &self,
        id: JobId,
        verb: &str,
        args: Map<String, Value>,
    ) -> Result<T> {
        let path = format!("{}/{verb}", routes::item_path::<Job>(&Ref::Id(id)));
        let req = self.req(Method::POST, &path).json(&SubmitGate { args });
        self.client.send(req).await
    }

    /// `POST /jobs/{id}/rerun`: asks a finished or submitted gate's question again, in a new
    /// optional gate that opens on the old submission.
    pub async fn rerun(&self, id: JobId) -> Result<Object<Job>> {
        let path = format!("{}/rerun", routes::item_path::<Job>(&Ref::Id(id)));
        self.client.send(self.req(Method::POST, &path)).await
    }

    /// Cancels a job using the right form for its state, retrying on conflict.
    ///
    /// `blocked`, `pending`, `awaiting_input` and `waiting` become `cancelled`;
    /// `claimed`/`running` become `cancelling` with the current runner. Cancelling or terminal jobs are returned unchanged.
    /// The server cancels the job's child jobs too. The timestamps sent
    /// are placeholders; the server stamps the transition.
    pub async fn cancel(&self, id: JobId) -> Result<Object<Job>> {
        self.retry_on_conflict(id, |job| {
            let next = match &job.spec.state {
                JobState::Blocked
                | JobState::Pending
                | JobState::AwaitingInput { .. }
                | JobState::Waiting { .. } => JobState::Cancelled {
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

impl Api<Queue> {
    /// Removes waiting entries, retrying on conflict. Entries already gone are ignored.
    pub async fn remove_entries(
        &self,
        r: impl Into<Ref<Queue>>,
        entries: &[QueueEntryId],
    ) -> Result<Object<Queue>> {
        self.retry_on_conflict(r, |q| {
            let before = q.spec.entries.len();
            q.spec.entries.retain(|e| !entries.contains(&e.id));
            Ok(if q.spec.entries.len() == before {
                Mutate::Skip
            } else {
                Mutate::Write
            })
        })
        .await
    }

    /// Waits until `entry` leaves `queue` and says what became of it.
    ///
    /// A pop and the queue write that records it share a transaction, so once a queue event
    /// shows the entry gone, its job (if any) is visible too.
    pub async fn await_entry(&self, queue: QueueId, entry: QueueEntryId) -> Result<EntryOutcome> {
        let jobs = Api::<Job>::new(self.client.clone(), self.prefix.clone());
        loop {
            let current = match self.get(queue).await {
                Ok(q) => q,
                Err(e) if e.is_not_found() => return popped_or_removed(&jobs, queue, entry).await,
                Err(e) => return Err(e),
            };
            if current.spec.position(entry).is_none() {
                return popped_or_removed(&jobs, queue, entry).await;
            }
            let events = self.watch_one(queue, Some(current.version));
            pin_mut!(events);
            loop {
                match events.try_next().await {
                    Ok(Some(ev)) => {
                        let gone = match ev {
                            Event::Create { object, .. } | Event::Update { object, .. } => {
                                object.spec.position(entry).is_none()
                            }
                            Event::Delete { .. } => true,
                        };
                        if gone {
                            return popped_or_removed(&jobs, queue, entry).await;
                        }
                    }
                    Ok(None) => break,
                    Err(crate::Error::ResyncRequired { .. }) => break,
                    Err(e) if e.is_not_found() => {
                        return popped_or_removed(&jobs, queue, entry).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

async fn popped_or_removed(
    jobs: &Api<Job>,
    queue: QueueId,
    entry: QueueEntryId,
) -> Result<EntryOutcome> {
    Ok(match jobs.find_popped(queue, entry).await? {
        Some(job) => EntryOutcome::Popped(Box::new(job)),
        None => EntryOutcome::Removed,
    })
}

impl<R: Resource> Api<R> {
    async fn put_secret(&self, r: Ref<R>, secret: &str) -> Result<Object<R>> {
        let body = SetSecret {
            secret: secret.into(),
        };
        let req = self
            .req(Method::PUT, &format!("{}/secret", routes::item_path(&r)))
            .json(&body);
        self.client.send(req).await
    }

    async fn delete_secret(&self, r: Ref<R>) -> Result<Object<R>> {
        let req = self.req(Method::DELETE, &format!("{}/secret", routes::item_path(&r)));
        self.client.send(req).await
    }
}

/// How long one upload or download through a presigned URL may take: an upload URL's default
/// lifetime.
const BLOB_TIMEOUT: Duration = Duration::from_secs(3600);

impl Api<Artifact> {
    /// `POST /artifacts/{id}/upload`: where to `PUT` an uploading artifact's bytes.
    pub async fn upload_url(&self, id: ArtifactId) -> Result<UploadUrl> {
        let path = format!("{}/upload", routes::item_path::<Artifact>(&Ref::Id(id)));
        self.client.send(self.req(Method::POST, &path)).await
    }

    /// `POST /artifacts/{id}/complete`: marks the artifact ready once its bytes are stored.
    pub async fn complete(&self, id: ArtifactId) -> Result<Object<Artifact>> {
        let path = format!("{}/complete", routes::item_path::<Artifact>(&Ref::Id(id)));
        self.client.send(self.req(Method::POST, &path)).await
    }

    /// `POST /artifacts/{id}/link`: a presigned URL for a ready artifact's bytes (D191).
    pub async fn link(&self, id: ArtifactId) -> Result<DownloadLink> {
        let path = format!("{}/link", routes::item_path::<Artifact>(&Ref::Id(id)));
        self.client.send(self.req(Method::POST, &path)).await
    }

    /// `PUT`s `body` to a presigned upload URL, with the headers its signature covers and no
    /// bearer token.
    pub async fn put_blob(&self, url: &UploadUrl, body: impl Into<reqwest::Body>) -> Result<()> {
        let mut req = self
            .client
            .unauthenticated(Method::PUT, &url.url)
            .timeout(BLOB_TIMEOUT);
        // Every header, the length included: the signature covers it, and a streamed body
        // would otherwise go chunked.
        for (k, v) in &url.headers {
            req = req.header(k, v);
        }
        let resp = req.body(body).send().await?;
        store_ok(resp).await.map(drop)
    }

    /// Creates a file or test report, uploads `body`, whose size and digest `req` declares,
    /// and completes it.
    pub async fn upload(
        &self,
        req: &CreateArtifact,
        body: impl Into<reqwest::Body>,
    ) -> Result<Object<Artifact>> {
        let created = self.create(req).await?;
        let url = self.upload_url(created.id).await?;
        self.put_blob(&url, body).await?;
        self.complete(created.id).await
    }

    /// GETs a ready artifact's bytes through a fresh download link. The response streams.
    pub async fn download(&self, id: ArtifactId) -> Result<reqwest::Response> {
        let link = self.link(id).await?;
        let resp = self
            .client
            .unauthenticated(Method::GET, &link.url)
            .timeout(BLOB_TIMEOUT)
            .send()
            .await?;
        store_ok(resp).await
    }
}

/// The response, or [`Error::Store`](crate::Error::Store) with the store's own error body.
async fn store_ok(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(crate::Error::Store {
        status: status.as_u16(),
        body,
    })
}

impl Api<Webhook> {
    /// `PUT /webhooks/{ref}/secret`: sets or rotates the secret. Answers with the webhook,
    /// whose `secret_set_at` moves; the secret itself is never readable.
    pub async fn set_secret(
        &self,
        r: impl Into<Ref<Webhook>>,
        secret: &str,
    ) -> Result<Object<Webhook>> {
        self.put_secret(r.into(), secret).await
    }

    /// `DELETE /webhooks/{ref}/secret`.
    pub async fn clear_secret(&self, r: impl Into<Ref<Webhook>>) -> Result<Object<Webhook>> {
        self.delete_secret(r.into()).await
    }

    /// One page of the webhook's deliveries, newest first, without bodies.
    pub async fn deliveries(
        &self,
        r: impl Into<Ref<Webhook>>,
        page: &PageParams,
    ) -> Result<DeliveryList> {
        let req = self
            .req(
                Method::GET,
                &format!("{}/deliveries", routes::item_path(&r.into())),
            )
            .query(page);
        self.client.send(req).await
    }

    /// One delivery, with its body.
    pub async fn delivery(&self, r: impl Into<Ref<Webhook>>, id: DeliveryId) -> Result<Delivery> {
        let req = self.req(
            Method::GET,
            &format!("{}/deliveries/{id}", routes::item_path(&r.into())),
        );
        self.client.send(req).await
    }

    /// POSTs a delivery to `/hooks/{project}/{name}` as an outside service would: no bearer
    /// token, only the given headers.
    pub async fn deliver(
        &self,
        project: &str,
        name: &str,
        query: &[(String, String)],
        body: Vec<u8>,
        headers: &[(String, String)],
    ) -> Result<HookResponse> {
        let mut req = self
            .client
            .unauthenticated(Method::POST, &self.client.hook_url(project, name))
            .query(query);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        self.client.send(req.body(body)).await
    }
}

impl Api<IdentityProvider> {
    /// `PUT /identity_providers/{ref}/secret`: sets the OAuth client secret. Answers with the
    /// provider; the secret is never readable.
    pub async fn set_secret(
        &self,
        r: impl Into<Ref<IdentityProvider>>,
        secret: &str,
    ) -> Result<Object<IdentityProvider>> {
        self.put_secret(r.into(), secret).await
    }

    /// `DELETE /identity_providers/{ref}/secret`.
    pub async fn clear_secret(
        &self,
        r: impl Into<Ref<IdentityProvider>>,
    ) -> Result<Object<IdentityProvider>> {
        self.delete_secret(r.into()).await
    }

    /// One page of the provider's sign-in attempts, newest first. Admins only.
    pub async fn attempts(
        &self,
        r: impl Into<Ref<IdentityProvider>>,
        page: &PageParams,
    ) -> Result<LoginAttemptList> {
        let req = self
            .req(
                Method::GET,
                &format!("{}/attempts", routes::item_path(&r.into())),
            )
            .query(page);
        self.client.send(req).await
    }
}

impl Api<Runner> {
    /// Registers this runner: creates it, or replaces the existing object's metadata.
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

    /// Heartbeat: PUTs the cached object, which only restamps `last_seen` and keeps the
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

impl Api<metor_ci_types::spec::JobSpec> {
    fn spec_path(r: &Ref<metor_ci_types::spec::JobSpec>, rest: &str) -> String {
        format!("{}{rest}", routes::item_path(r))
    }

    /// `POST /job_specs/{ref}/runs`: runs the spec with `args`, creating its jobs.
    pub async fn run(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        args: serde_json::Map<String, Value>,
    ) -> Result<metor_ci_types::api::RunCreated> {
        let path = Self::spec_path(&r.into(), "/runs");
        let body = metor_ci_types::api::RunSpec { args };
        self.client
            .send(self.req(Method::POST, &path).json(&body))
            .await
    }

    /// `POST /job_specs/{ref}/preview`: the jobs a run with `args` would create, and where each
    /// would stand in line.
    pub async fn preview(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        args: serde_json::Map<String, Value>,
    ) -> Result<Preview> {
        let path = Self::spec_path(&r.into(), "/preview");
        let body = metor_ci_types::api::RunSpec { args };
        self.client
            .send(self.req(Method::POST, &path).json(&body))
            .await
    }

    /// `POST /job_specs/{ref}/form`: what the spec asks for with `args` so far, which needn't
    /// pass.
    pub async fn form(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        args: serde_json::Map<String, Value>,
    ) -> Result<Form> {
        let path = Self::spec_path(&r.into(), "/form");
        let body = metor_ci_types::api::RunSpec { args };
        self.client
            .send(self.req(Method::POST, &path).json(&body))
            .await
    }

    /// `POST /job_specs/{ref}/runs/{n}/rerun`: replays run `n`, or with `latest` evaluates the
    /// newest revision with its arguments.
    pub async fn rerun(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        number: u64,
        latest: bool,
    ) -> Result<metor_ci_types::api::RunCreated> {
        let path = Self::spec_path(&r.into(), &format!("/runs/{number}/rerun"));
        let req = self
            .req(Method::POST, &path)
            .query(&metor_ci_types::api::RerunParams { latest });
        self.client.send(req).await
    }

    /// `POST /job_specs/{ref}/runs/{n}/cancel`: cancels the run's unfinished jobs and removes
    /// its entries waiting in queues (D179).
    pub async fn cancel_run(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        number: u64,
    ) -> Result<metor_ci_types::api::RunCancelled> {
        let path = Self::spec_path(&r.into(), &format!("/runs/{number}/cancel"));
        self.client.send(self.req(Method::POST, &path)).await
    }

    /// `GET /job_specs/{ref}/runs`: newest first.
    pub async fn runs(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        page: &metor_ci_types::api::RunPage,
    ) -> Result<metor_ci_types::api::SpecRunList> {
        let path = Self::spec_path(&r.into(), "/runs");
        let req = self
            .req(Method::GET, &path)
            .query(page)
            .query(&page.meta.pairs());
        self.client.send(req).await
    }

    /// `GET /job_specs/{ref}/runs/{n}`.
    pub async fn spec_run(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        number: u64,
    ) -> Result<metor_ci_types::spec::SpecRun> {
        let path = Self::spec_path(&r.into(), &format!("/runs/{number}"));
        self.client.send(self.req(Method::GET, &path)).await
    }

    /// `PATCH /job_specs/{ref}/runs/{n}/metadata`: merges `patch` into the run's metadata.
    pub async fn merge_run_metadata(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
        number: u64,
        patch: &Metadata,
    ) -> Result<metor_ci_types::spec::SpecRun> {
        let path = Self::spec_path(&r.into(), &format!("/runs/{number}/metadata"));
        self.client
            .send(self.req(Method::PATCH, &path).json(patch))
            .await
    }

    /// `GET /job_specs/{ref}/revisions`: every saved program, newest first.
    pub async fn revisions(
        &self,
        r: impl Into<Ref<metor_ci_types::spec::JobSpec>>,
    ) -> Result<metor_ci_types::api::SpecRevisionList> {
        let path = Self::spec_path(&r.into(), "/revisions");
        self.client.send(self.req(Method::GET, &path)).await
    }

    /// `POST /job_specs/check`: evaluates a program without saving it.
    pub async fn check(
        &self,
        program: &str,
        args: serde_json::Map<String, Value>,
    ) -> Result<metor_ci_types::api::SpecChecked> {
        let body = metor_ci_types::api::CheckSpec {
            program: program.into(),
            args,
        };
        let req = self
            .req(
                Method::POST,
                &format!(
                    "{}/check",
                    routes::collection::<metor_ci_types::spec::JobSpec>()
                ),
            )
            .json(&body);
        self.client.send(req).await
    }
}
