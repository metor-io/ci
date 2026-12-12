//! Uploads from local files, for the runner and the CLI (plan 20 §3). Native only.

use std::path::Path;

use metor_ci_types::api::{CreateArtifact, NewArtifact};
use metor_ci_types::artifact::TestFormat;
use metor_ci_types::test_report::TestReport;
use metor_ci_types::{Artifact, JobId, Object, TaskKey};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::{Api, Error, Result};

impl Api<Artifact> {
    /// Uploads the file at `local` as a file artifact of `job` named `path`.
    ///
    /// The file is read twice, once for its digest and once as the streamed upload body, so a
    /// file that changes in between is refused by the store.
    pub async fn upload_file(
        &self,
        job: JobId,
        task: Option<TaskKey>,
        local: &Path,
        path: &str,
    ) -> Result<Object<Artifact>> {
        let (size, sha256) = digest(local).await?;
        let req = CreateArtifact {
            job,
            task,
            kind: NewArtifact::File {
                path: path.to_owned(),
                content_type: content_type(path).map(str::to_owned),
                size,
                sha256,
            },
        };
        let file = tokio::fs::File::open(local)
            .await
            .map_err(|e| Error::file(local, e))?;
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
        self.upload(&req, body).await
    }

    /// Uploads a parsed report as a test report of `job` named `path`. Its blob is the JSON
    /// list of its cases (D186).
    pub async fn upload_report(
        &self,
        job: JobId,
        task: Option<TaskKey>,
        path: &str,
        report: &TestReport,
    ) -> Result<Object<Artifact>> {
        let body = serde_json::to_vec(&report.cases)?;
        let req = CreateArtifact {
            job,
            task,
            kind: NewArtifact::TestReport {
                path: path.to_owned(),
                format: TestFormat::Junit,
                counts: report.counts,
                size: body.len() as u64,
                sha256: hex(&Sha256::digest(&body)),
            },
        };
        self.upload(&req, body).await
    }
}

/// The size and lowercase hex SHA-256 of the file at `local`.
async fn digest(local: &Path) -> Result<(u64, String)> {
    let mut file = tokio::fs::File::open(local)
        .await
        .map_err(|e| Error::file(local, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| Error::file(local, e))?;
        if n == 0 {
            return Ok((size, hex(&hasher.finalize())));
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The media type a browser needs to show or save a file well, from its extension. Anything
/// else is stored as `application/octet-stream`.
fn content_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "gz" | "tgz" => "application/gzip",
        "zst" => "application/zstd",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_by_extension() {
        assert_eq!(
            content_type("dist/index.HTML"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(content_type("a/b.tar.gz"), Some("application/gzip"));
        assert_eq!(content_type("bin/metor-ci"), None);
        assert_eq!(content_type("x.unknown"), None);
    }

    #[tokio::test]
    async fn digest_matches_sha256sum() {
        let dir = std::env::temp_dir().join(format!("metor-ci-digest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc");
        std::fs::write(&f, b"abc").unwrap();
        let (size, sha) = digest(&f).await.unwrap();
        assert_eq!(size, 3);
        assert_eq!(
            sha,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        std::fs::remove_dir_all(dir).unwrap();
        assert!(matches!(digest(&f).await, Err(Error::File { .. })));
    }
}
