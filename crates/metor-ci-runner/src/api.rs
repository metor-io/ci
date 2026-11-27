//! The slice of the API the control loop uses (plan 05 §9), as a trait so tests can swap in a
//! fake, plus the retry policy for calls against it.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use futures_util::stream::{BoxStream, StreamExt};
use metor_ci_client::{Client, Error as ClientError};
use metor_ci_types::api::{JobFilter, Order, PageParams, Ref, ServerInfo, list};
use metor_ci_types::{Event, Job, JobId, Object, Runner};
use serde_json::Value;

use crate::logs::LogSink;

/// A gap-free, resuming stream of job events.
pub type JobEvents = BoxStream<'static, Result<Event<Job>, ClientError>>;

/// The API calls the runner makes. Implemented for [`Client`]; tests use an in-memory fake.
pub trait ControlPlane: LogSink {
    /// `GET /info`.
    fn info(&self) -> impl Future<Output = Result<ServerInfo, ClientError>> + Send;
    /// `GET /runners/{ref}`.
    fn runner(
        &self,
        r: Ref<Runner>,
    ) -> impl Future<Output = Result<Object<Runner>, ClientError>> + Send;
    /// Creates the runner or replaces its metadata (D34).
    fn register(
        &self,
        name: &str,
        metadata: BTreeMap<String, Value>,
    ) -> impl Future<Output = Result<Object<Runner>, ClientError>> + Send;
    /// The heartbeat: a PUT of the stored object, which only stamps `last_seen` (D35).
    fn touch(
        &self,
        me: &Object<Runner>,
    ) -> impl Future<Output = Result<Object<Runner>, ClientError>> + Send;
    /// Every job matching `filter`, oldest first, with the event high-water mark of the first
    /// page (the `since` for a gap-free watch).
    fn list_jobs(
        &self,
        filter: JobFilter,
    ) -> impl Future<Output = Result<(Vec<Object<Job>>, i64), ClientError>> + Send;
    /// Watches jobs matching `filter` from `since`.
    fn watch_jobs(&self, filter: JobFilter, since: Option<i64>) -> JobEvents;
    /// `GET /jobs/{id}`.
    fn job(&self, id: JobId) -> impl Future<Output = Result<Object<Job>, ClientError>> + Send;
    /// `PUT /jobs/{id}`; the body's `version` is the CAS precondition (D33).
    fn update_job(
        &self,
        job: &Object<Job>,
    ) -> impl Future<Output = Result<Object<Job>, ClientError>> + Send;
}

impl ControlPlane for Client {
    async fn info(&self) -> Result<ServerInfo, ClientError> {
        Client::info(self).await
    }

    async fn runner(&self, r: Ref<Runner>) -> Result<Object<Runner>, ClientError> {
        self.runners().get(r).await
    }

    async fn register(
        &self,
        name: &str,
        metadata: BTreeMap<String, Value>,
    ) -> Result<Object<Runner>, ClientError> {
        self.runners().register(name, metadata).await
    }

    async fn touch(&self, me: &Object<Runner>) -> Result<Object<Runner>, ClientError> {
        self.runners().touch(me).await
    }

    async fn list_jobs(&self, filter: JobFilter) -> Result<(Vec<Object<Job>>, i64), ClientError> {
        let jobs = self.jobs();
        let mut page = PageParams {
            limit: Some(list::MAX_LIMIT),
            after: None,
            order: Some(Order::Asc),
        };
        let mut items = Vec::new();
        let mut as_of = None;
        loop {
            let resp = jobs.list(&filter, &page).await?;
            as_of.get_or_insert(resp.as_of);
            items.extend(resp.items);
            match resp.next_after {
                Some(a) => page.after = Some(a),
                None => return Ok((items, as_of.unwrap_or_default())),
            }
        }
    }

    fn watch_jobs(&self, filter: JobFilter, since: Option<i64>) -> JobEvents {
        self.jobs().watch(filter, since).boxed()
    }

    async fn job(&self, id: JobId) -> Result<Object<Job>, ClientError> {
        self.jobs().get(id).await
    }

    async fn update_job(&self, job: &Object<Job>) -> Result<Object<Job>, ClientError> {
        self.jobs().update(job).await
    }
}

/// Exponential backoff with full jitter: each delay is drawn from the upper half of the current
/// ceiling, which doubles from `base` up to `cap`.
#[derive(Debug)]
pub(crate) struct Backoff {
    base: Duration,
    cap: Duration,
    attempt: u32,
}

impl Default for Backoff {
    /// The policy for API calls mid-run (plan 05 §5.4): 250 ms to 30 s.
    fn default() -> Self {
        Self::new(Duration::from_millis(250), Duration::from_secs(30))
    }
}

impl Backoff {
    pub(crate) const fn new(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            cap,
            attempt: 0,
        }
    }

    /// Starts over from `base` after a success.
    pub(crate) fn reset(&mut self) {
        self.attempt = 0;
    }

    pub(crate) fn next_delay(&mut self) -> Duration {
        let ceil = self
            .base
            .saturating_mul(1 << self.attempt.min(20))
            .min(self.cap);
        self.attempt = self.attempt.saturating_add(1);
        let ms = u64::try_from(ceil.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(rand::random_range(ms / 2..=ms))
    }

    pub(crate) async fn sleep(&mut self) {
        tokio::time::sleep(self.next_delay()).await;
    }
}

/// `GET /jobs/{id}`, retrying transient failures forever.
pub(crate) async fn get_job_retrying<C: ControlPlane>(
    cp: &C,
    id: JobId,
) -> Result<Object<Job>, ClientError> {
    let mut backoff = Backoff::default();
    loop {
        match cp.job(id).await {
            Err(e) if e.is_transient() => {
                tracing::warn!(job = %id, error = %e, "GET job failed; retrying");
                backoff.sleep().await;
            }
            res => return res,
        }
    }
}
