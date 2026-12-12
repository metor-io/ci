//! The artifact store: an S3 bucket the server holds credentials for and signs URLs into
//! (D183, D191, D202).
//!
//! Clients never see the credentials. They upload and download through presigned URLs, so
//! the bytes don't pass through the server. The server itself only checks uploads with `HEAD`
//! and deletes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use metor_ci_types::api::{DownloadLink, UploadUrl};
use metor_ci_types::{ArtifactId, JobId};
use rusty_s3::actions::{DeleteObject, GetObject, HeadObject, PutObject};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::Deserialize;
use url::Url;

use crate::error::ServerError;

/// The `[server.artifacts]` config block. Without it, files and test reports are disabled
/// (D203).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsConfig {
    pub bucket: String,
    /// The S3 endpoint the server reaches, such as `https://s3.us-east-1.amazonaws.com`.
    pub endpoint: String,
    /// The endpoint browsers and the CLI reach, when it differs. Their URLs are signed for
    /// this host.
    #[serde(default)]
    pub public_endpoint: Option<String>,
    /// The endpoint runners and their tasks reach, when it differs from `endpoint`, such as a
    /// cluster-internal service. URLs asked for with runner and job tokens are signed for it.
    #[serde(default)]
    pub runner_endpoint: Option<String>,
    #[serde(default = "defaults::region")]
    pub region: String,
    /// Prepended to every key, such as `artifacts/`.
    #[serde(default = "defaults::prefix")]
    pub prefix: String,
    /// `https://endpoint/bucket/key` rather than `https://bucket.endpoint/key`, as most MinIO
    /// setups need.
    #[serde(default)]
    pub path_style: bool,
    /// With `secret_access_key_path`; otherwise `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`
    /// and `AWS_SESSION_TOKEN` from the environment.
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub secret_access_key_path: Option<PathBuf>,
    #[serde(default = "defaults::max_artifact_bytes")]
    pub max_artifact_bytes: u64,
    /// Bytes older than this are deleted, and their artifacts kept as expired (D185). 0 keeps
    /// them until their job is deleted.
    #[serde(default = "defaults::retention_days")]
    pub retention_days: u64,
    #[serde(default = "defaults::upload_url_secs")]
    pub upload_url_secs: u64,
    #[serde(default = "defaults::download_url_secs")]
    pub download_url_secs: u64,
    /// How often expiry, abandoned uploads and queued deletions are swept.
    #[serde(default = "defaults::sweep_interval_secs")]
    pub sweep_interval_secs: u64,
}

mod defaults {
    pub fn region() -> String {
        "us-east-1".into()
    }
    pub fn prefix() -> String {
        "artifacts/".into()
    }
    pub fn max_artifact_bytes() -> u64 {
        1 << 30
    }
    pub fn retention_days() -> u64 {
        30
    }
    pub fn upload_url_secs() -> u64 {
        3600
    }
    pub fn download_url_secs() -> u64 {
        300
    }
    pub fn sweep_interval_secs() -> u64 {
        300
    }
}

impl ArtifactsConfig {
    /// A config for `bucket` at `endpoint`, with path-style URLs and defaults for the rest.
    pub fn new(endpoint: impl Into<String>, bucket: impl Into<String>) -> Self {
        Self {
            bucket: bucket.into(),
            endpoint: endpoint.into(),
            public_endpoint: None,
            runner_endpoint: None,
            region: defaults::region(),
            prefix: defaults::prefix(),
            path_style: true,
            access_key_id: None,
            secret_access_key_path: None,
            max_artifact_bytes: defaults::max_artifact_bytes(),
            retention_days: defaults::retention_days(),
            upload_url_secs: defaults::upload_url_secs(),
            download_url_secs: defaults::download_url_secs(),
            sweep_interval_secs: defaults::sweep_interval_secs(),
        }
    }
}

/// What the store holds for a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub size: u64,
    /// Lowercase hex, when the object was uploaded with a SHA-256 checksum.
    pub sha256: Option<String>,
}

/// A failed request to the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("artifact store request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("artifact store answered {status} to {op}: {body}")]
    Status {
        op: &'static str,
        status: reqwest::StatusCode,
        body: String,
    },
}

impl From<StoreError> for ServerError {
    fn from(e: StoreError) -> Self {
        tracing::warn!(error = %e, "artifact store");
        ServerError::api(
            metor_ci_types::codes::Code::ArtifactStoreFailed,
            "the artifact store failed",
        )
    }
}

/// Who a presigned URL is for, which picks the host it's signed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// Browsers and the CLI: `public_endpoint`.
    Public,
    /// Runners and their tasks: `runner_endpoint`.
    Runner,
}

/// The configured bucket, its credentials and its URL lifetimes.
pub struct ArtifactStore {
    internal: Bucket,
    public: Bucket,
    runner: Bucket,
    credentials: Credentials,
    http: reqwest::Client,
    prefix: String,
    pub max_bytes: u64,
    upload_ttl: Duration,
    download_ttl: Duration,
    /// `None` when bytes are kept until their job is deleted.
    pub retention: Option<Duration>,
    pub sweep_interval: Duration,
}

impl std::fmt::Debug for ArtifactStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactStore")
            .field("bucket", &self.internal.name())
            .field("endpoint", &self.internal.base_url().as_str())
            .field("public", &self.public.base_url().as_str())
            .finish_non_exhaustive()
    }
}

/// How long a request to the store may take, for the server's own requests.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

impl ArtifactStore {
    /// Builds the store from its config, reading the secret key or the AWS environment.
    pub fn new(cfg: &ArtifactsConfig) -> Result<Self, ServerError> {
        let bad = |m: String| ServerError::Config(format!("[server.artifacts]: {m}"));
        let style = if cfg.path_style {
            UrlStyle::Path
        } else {
            UrlStyle::VirtualHost
        };
        let bucket = |endpoint: &str| {
            let url = Url::parse(endpoint).map_err(|e| bad(format!("endpoint {endpoint:?}: {e}")))?;
            Bucket::new(url, style, cfg.bucket.clone(), cfg.region.clone())
                .map_err(|e| bad(format!("bucket {:?}: {e}", cfg.bucket)))
        };
        let internal = bucket(&cfg.endpoint)?;
        let public = bucket(cfg.public_endpoint.as_deref().unwrap_or(&cfg.endpoint))?;
        let runner = bucket(cfg.runner_endpoint.as_deref().unwrap_or(&cfg.endpoint))?;
        let credentials = match (&cfg.access_key_id, &cfg.secret_access_key_path) {
            (Some(key), Some(path)) => {
                let secret = std::fs::read_to_string(path)
                    .map_err(|e| bad(format!("cannot read {}: {e}", path.display())))?;
                Credentials::new(key.clone(), secret.trim().to_owned())
            }
            (None, None) => Credentials::from_env().ok_or_else(|| {
                bad("set access_key_id and secret_access_key_path, or AWS_ACCESS_KEY_ID and \
                     AWS_SECRET_ACCESS_KEY"
                    .into())
            })?,
            _ => {
                return Err(bad(
                    "set both access_key_id and secret_access_key_path, or neither".into(),
                ));
            }
        };
        for (name, v) in [
            ("upload_url_secs", cfg.upload_url_secs),
            ("download_url_secs", cfg.download_url_secs),
            ("sweep_interval_secs", cfg.sweep_interval_secs),
        ] {
            // SigV4 presigned URLs last at most seven days.
            if !(1..=7 * 86_400).contains(&v) {
                return Err(bad(format!("{name} must be 1-604800")));
            }
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| bad(format!("HTTP client: {e}")))?;
        Ok(Self {
            internal,
            public,
            runner,
            credentials,
            http,
            prefix: cfg.prefix.clone(),
            max_bytes: cfg.max_artifact_bytes,
            upload_ttl: Duration::from_secs(cfg.upload_url_secs),
            download_ttl: Duration::from_secs(cfg.download_url_secs),
            retention: (cfg.retention_days > 0)
                .then(|| Duration::from_secs(cfg.retention_days.saturating_mul(86_400))),
            sweep_interval: Duration::from_secs(cfg.sweep_interval_secs),
        })
    }

    /// The key an artifact's bytes are stored under: `{prefix}{job}/{id}`.
    pub fn key(&self, job: JobId, id: ArtifactId) -> String {
        self.prefixed(&Self::relative_key(job, id))
    }

    /// An artifact's key without the store's prefix, as deletions are queued.
    pub fn relative_key(job: JobId, id: ArtifactId) -> String {
        format!("{job}/{id}")
    }

    /// `key` under the store's prefix.
    pub fn prefixed(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    /// How long an upload URL lasts.
    pub fn upload_ttl(&self) -> Duration {
        self.upload_ttl
    }

    fn bucket_for(&self, who: Audience) -> &Bucket {
        match who {
            Audience::Public => &self.public,
            Audience::Runner => &self.runner,
        }
    }

    /// A presigned `PUT` for `key` that only accepts `size` bytes hashing to `sha256` (hex).
    pub fn upload_url(
        &self,
        who: Audience,
        key: &str,
        size: u64,
        sha256: &str,
        content_type: &str,
        now: DateTime<Utc>,
    ) -> UploadUrl {
        let headers = BTreeMap::from([
            ("content-length".to_owned(), size.to_string()),
            ("content-type".to_owned(), content_type.to_owned()),
            ("x-amz-checksum-sha256".to_owned(), hex_to_base64(sha256)),
        ]);
        let mut put = PutObject::new(self.bucket_for(who), Some(&self.credentials), key);
        for (k, v) in &headers {
            put.headers_mut().insert(k.clone(), v.clone());
        }
        UploadUrl {
            url: put.sign(self.upload_ttl).to_string(),
            headers,
            expires_at: now + self.upload_ttl,
        }
    }

    /// A presigned `GET` for `key` that saves as `filename` with `content_type`.
    pub fn download_link(
        &self,
        who: Audience,
        key: &str,
        filename: &str,
        content_type: &str,
        now: DateTime<Utc>,
    ) -> DownloadLink {
        let mut get = GetObject::new(self.bucket_for(who), Some(&self.credentials), key);
        get.query_mut()
            .insert("response-content-disposition", content_disposition(filename));
        get.query_mut()
            .insert("response-content-type", content_type.to_owned());
        DownloadLink {
            url: get.sign(self.download_ttl).to_string(),
            expires_at: now + self.download_ttl,
        }
    }

    /// What the store holds under `key`, or `None` if nothing.
    pub async fn head(&self, key: &str) -> Result<Option<Stored>, StoreError> {
        let mut head = HeadObject::new(&self.internal, Some(&self.credentials), key);
        head.headers_mut().insert("x-amz-checksum-mode", "ENABLED");
        let resp = self
            .http
            .head(head.sign(REQUEST_TIMEOUT))
            .header("x-amz-checksum-mode", "ENABLED")
            .send()
            .await?;
        match resp.status() {
            s if s.is_success() => {}
            reqwest::StatusCode::NOT_FOUND => return Ok(None),
            status => {
                return Err(StoreError::Status {
                    op: "HEAD",
                    status,
                    body: String::new(),
                });
            }
        }
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok());
        let size = header("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default();
        let sha256 = header("x-amz-checksum-sha256").and_then(base64_to_hex);
        Ok(Some(Stored { size, sha256 }))
    }

    /// Deletes `key`. Deleting a missing key succeeds.
    pub async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let delete = DeleteObject::new(&self.internal, Some(&self.credentials), key);
        let resp = self.http.delete(delete.sign(REQUEST_TIMEOUT)).send().await?;
        let status = resp.status();
        if status.is_success() || status == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(StoreError::Status {
            op: "DELETE",
            status,
            body: resp.text().await.unwrap_or_default(),
        })
    }
}

/// `attachment` with the file's name: an ASCII fallback and the exact name per RFC 6266.
fn content_disposition(filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if (c.is_ascii_graphic() && c != '"' && c != '\\') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut exact = String::new();
    for b in filename.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            exact.push(b as char);
        } else {
            exact.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{exact}")
}

/// The base64 form S3's checksum headers use, from lowercase hex.
fn hex_to_base64(hex_digest: &str) -> String {
    B64.encode(hex::decode(hex_digest).unwrap_or_default())
}

fn base64_to_hex(b64: &str) -> Option<String> {
    B64.decode(b64).ok().map(hex::encode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispositions_quote_safely() {
        assert_eq!(
            content_disposition("a b.tar.gz"),
            "attachment; filename=\"a b.tar.gz\"; filename*=UTF-8''a%20b.tar.gz"
        );
        assert_eq!(
            content_disposition("é\"x"),
            "attachment; filename=\"__x\"; filename*=UTF-8''%C3%A9%22x"
        );
    }

    #[test]
    fn urls_are_signed_for_each_audience() {
        let secret = std::env::temp_dir().join("metor-ci-store-unit-test.secret");
        std::fs::write(&secret, "s3cret").unwrap();
        let mut cfg = ArtifactsConfig::new("http://minio:9000", "b");
        cfg.public_endpoint = Some("https://ci.example.com".into());
        cfg.runner_endpoint = Some("http://minio.ns.svc:9000".into());
        cfg.access_key_id = Some("k".into());
        cfg.secret_access_key_path = Some(secret);
        let store = ArtifactStore::new(&cfg).unwrap();
        let now = Utc::now();
        let sha = "00".repeat(32);
        let up = store.upload_url(Audience::Public, "artifacts/1/2", 3, &sha, "text/plain", now);
        assert!(up.url.starts_with("https://ci.example.com/b/artifacts/1/2?"), "{}", up.url);
        assert_eq!(up.headers["x-amz-checksum-sha256"], hex_to_base64(&sha));
        let down = store.download_link(Audience::Runner, "artifacts/1/2", "x", "text/plain", now);
        assert!(down.url.starts_with("http://minio.ns.svc:9000/b/artifacts/1/2?"), "{}", down.url);
        assert!(down.url.contains("response-content-disposition="), "{}", down.url);
    }

    #[test]
    fn digests_convert() {
        let hex = "d1d1e5c2b1f2c1a8e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5";
        assert_eq!(base64_to_hex(&hex_to_base64(hex)).as_deref(), Some(hex));
    }
}
