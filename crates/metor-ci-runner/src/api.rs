//! The slice of the API the control loop uses, as a trait so tests can swap in a
//! fake.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;

use futures_util::stream::{BoxStream, StreamExt};
use metor_ci_client::{Backoff, Client, Error as ClientError};
use metor_ci_types::api::{JobFilter, Order, PageParams, Ref, ServerInfo, list};
use metor_ci_types::spec::{SpecRun, SpecRunRef};
use metor_ci_types::test_report::TestReport;
use metor_ci_types::{Artifact, Event, Job, JobId, Object, Project, ProjectId, Runner, TaskKey};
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
    /// Creates the runner or replaces its metadata.
    fn register(
        &self,
        name: &str,
        metadata: BTreeMap<String, Value>,
    ) -> impl Future<Output = Result<Object<Runner>, ClientError>> + Send;
    /// The heartbeat: a PUT of the stored object, which only stamps `last_seen`.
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
    /// `PUT /jobs/{id}`; the body's `version` is the CAS precondition.
    fn update_job(
        &self,
        job: &Object<Job>,
    ) -> impl Future<Output = Result<Object<Job>, ClientError>> + Send;
    /// `GET /job_specs/{id}/runs/{n}`, for the run's metadata (D157).
    fn spec_run(
        &self,
        run: SpecRunRef,
    ) -> impl Future<Output = Result<SpecRun, ClientError>> + Send;
    /// `GET /projects/{id}`, for the name a task's `METOR_CI_PROJECT` carries (D167).
    fn project(
        &self,
        id: ProjectId,
    ) -> impl Future<Output = Result<Object<Project>, ClientError>> + Send;
    /// Uploads the file at `local` as an artifact of `task` named `path`, authenticated by the
    /// job token: runner tokens can't write artifacts.
    fn upload_file(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        local: &Path,
        path: &str,
    ) -> impl Future<Output = Result<Object<Artifact>, ClientError>> + Send;
    /// Uploads a parsed JUnit report of `task`, named `path`, authenticated by the job token.
    fn upload_report(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        path: &str,
        report: &TestReport,
    ) -> impl Future<Output = Result<Object<Artifact>, ClientError>> + Send;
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

    async fn spec_run(&self, run: SpecRunRef) -> Result<SpecRun, ClientError> {
        self.job_specs().spec_run(run.spec, run.number).await
    }

    async fn project(&self, id: ProjectId) -> Result<Object<Project>, ClientError> {
        self.projects().get(id).await
    }

    async fn upload_file(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        local: &Path,
        path: &str,
    ) -> Result<Object<Artifact>, ClientError> {
        self.with_token(token)
            .artifacts()
            .upload_file(job, Some(task.clone()), local, path)
            .await
    }

    async fn upload_report(
        &self,
        token: &str,
        job: JobId,
        task: &TaskKey,
        path: &str,
        report: &TestReport,
    ) -> Result<Object<Artifact>, ClientError> {
        self.with_token(token)
            .artifacts()
            .upload_report(job, Some(task.clone()), path, report)
            .await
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
