//! `metor-ci artifact`: upload files and test reports from a task, list and download them
//! (plan 20 §3).

use std::path::{Component, Path, PathBuf};

use metor_ci_client::Api;
use metor_ci_types::api::{ArtifactFilter, Ref};
use metor_ci_types::test_report::TestReport;
use metor_ci_types::{Artifact, ArtifactId, ArtifactKindName, JobId, Object, TaskKey};
use tokio::io::AsyncWriteExt;

use super::list_page;
use crate::args::ArtifactCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{ArtifactList, ArtifactView};
use crate::style::{self, OK};

/// The environment variables naming the task a process runs in, and its work directory.
const ENV_TASK_KEY: &str = "METOR_CI_TASK_KEY";
const ENV_WORKDIR: &str = "METOR_CI_WORKDIR";

pub async fn run(ctx: &Ctx, cmd: ArtifactCmd) -> Result<u8> {
    match cmd {
        ArtifactCmd::Upload {
            paths,
            junit,
            job,
            task,
        } => upload(ctx, &paths, junit, job, task).await,
        ArtifactCmd::List {
            job,
            task,
            kind,
            paging,
        } => {
            let client = ctx.client()?;
            let job = job.map(JobId).or_else(|| ctx.ambient_job());
            let filter = ArtifactFilter {
                job: job.map(|j| vec![j]),
                task: task.as_deref().map(task_key).transpose()?,
                kind: (!kind.is_empty()).then_some(kind),
                ..ArtifactFilter::default()
            };
            // A job id works in any project; without one, the list is the project's.
            let api = match job {
                Some(_) => client.artifacts(),
                None => ctx.in_project(&client).artifacts(),
            };
            let sp = ctx.p.spinner("listing artifacts");
            let items = list_page(&api, filter, &paging).await?;
            drop(sp);
            ctx.p.print(&ArtifactList(items))?;
            Ok(0)
        }
        ArtifactCmd::Get { id } => {
            let a = ctx
                .client()?
                .artifacts()
                .get(Ref::Id(ArtifactId(id)))
                .await?;
            ctx.p.print(&ArtifactView(a))?;
            Ok(0)
        }
        ArtifactCmd::Download {
            artifact,
            job,
            dir,
            stdout,
        } => download(ctx, &artifact, job, &dir, stdout).await,
    }
}

fn task_key(k: &str) -> Result<TaskKey> {
    TaskKey::new(k).map_err(|e| CliError::Usage(format!("task {k:?}: {e}")))
}

async fn upload(
    ctx: &Ctx,
    paths: &[PathBuf],
    junit: bool,
    job: Option<i64>,
    task: Option<String>,
) -> Result<u8> {
    let job = match job {
        Some(id) => JobId(id),
        None => ctx.ambient_job().ok_or_else(|| {
            CliError::Usage("specify a job with --job, or run inside a task".into())
        })?,
    };
    let task = match task.or_else(|| std::env::var(ENV_TASK_KEY).ok()) {
        Some(k) => Some(task_key(&k)?),
        None => None,
    };
    let workdir = std::env::var_os(ENV_WORKDIR).map(PathBuf::from);
    let api = ctx.client()?.artifacts();
    for local in paths {
        if !local.is_file() {
            return Err(CliError::Usage(format!("{} isn't a file", local.display())));
        }
        let name = artifact_name(local, workdir.as_deref())?;
        let sp = ctx.p.spinner(&format!("uploading {name}"));
        let a = if junit {
            let xml = tokio::fs::read_to_string(local)
                .await
                .map_err(|e| metor_ci_client::Error::file(local, e))?;
            let report = TestReport::parse_junit(&xml)?;
            api.upload_report(job, task.clone(), &name, &report).await?
        } else {
            api.upload_file(job, task.clone(), local, &name).await?
        };
        drop(sp);
        print_uploaded(ctx, &a)?;
    }
    Ok(0)
}

fn print_uploaded(ctx: &Ctx, a: &Object<Artifact>) -> Result<()> {
    let what = match a.spec.kind_name() {
        ArtifactKindName::TestReport => "test report",
        _ => "artifact",
    };
    let size = a.spec.blob().map(|b| style::size(b.size()));
    let pretty = format!(
        " {} uploaded {} ({}) as {what} #{}",
        ctx.p.paint_out(OK, "✓"),
        a.spec.name(),
        size.unwrap_or_default(),
        a.id
    );
    ctx.p.object_line(a, pretty, a.id)?;
    Ok(())
}

/// The name a local file is uploaded under: its path relative to the task's work directory
/// when it's inside it, as the runner names declared outputs; else the path as given when it's
/// relative and stays below the current directory; else its file name.
fn artifact_name(local: &Path, workdir: Option<&Path>) -> Result<String> {
    let relative = |p: &Path| -> Option<String> {
        let parts: Option<Vec<&str>> = p
            .components()
            .filter(|c| *c != Component::CurDir)
            .map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect();
        parts.filter(|p| !p.is_empty()).map(|p| p.join("/"))
    };
    if let (Some(w), Ok(real)) = (workdir, local.canonicalize())
        && let Ok(w) = w.canonicalize()
        && let Some(name) = real.strip_prefix(&w).ok().and_then(relative)
    {
        return Ok(name);
    }
    if let Some(name) = relative(local) {
        return Ok(name);
    }
    local
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| CliError::Usage(format!("{} has no UTF-8 file name", local.display())))
}

async fn download(
    ctx: &Ctx,
    artifact: &str,
    job: Option<i64>,
    dir: &Path,
    stdout: bool,
) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.artifacts();
    let a = match Ref::<Artifact>::parse(artifact) {
        Ref::Id(id) => api.get(Ref::Id(id)).await?,
        Ref::Name(path) => {
            let job = job
                .map(JobId)
                .or_else(|| ctx.ambient_job())
                .ok_or_else(|| {
                    CliError::Usage(
                        "specify a job with --job when downloading by path, or pass an artifact ID"
                            .into(),
                    )
                })?;
            by_path(&api, job, &path).await?
        }
    };
    if a.spec.blob().is_none() {
        return Err(CliError::Usage(format!(
            "artifact #{} is an annotation and has no downloadable content",
            a.id
        )));
    }
    let sp = ctx.p.spinner(&format!("downloading {}", a.spec.name()));
    let mut resp = api.download(a.id).await?;
    if stdout {
        let mut out = tokio::io::stdout();
        while let Some(chunk) = resp.chunk().await.map_err(metor_ci_client::Error::from)? {
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        return Ok(0);
    }
    let file_name = a.spec.name().rsplit('/').next().unwrap_or("artifact");
    let dest = dir.join(file_name);
    let mut file = tokio::fs::File::create(&dest).await?;
    let mut written = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(metor_ci_client::Error::from)? {
        file.write_all(&chunk).await?;
        written += chunk.len() as u64;
    }
    file.flush().await?;
    drop(sp);
    let pretty = format!(
        " {} saved #{} to {} ({})",
        ctx.p.paint_out(OK, "✓"),
        a.id,
        dest.display(),
        style::size(written)
    );
    ctx.p.object_line(&a, pretty, dest.display())?;
    Ok(0)
}

/// The newest file or test report of `job` named `path`.
async fn by_path(api: &Api<Artifact>, job: JobId, path: &str) -> Result<Object<Artifact>> {
    let filter = ArtifactFilter {
        job: Some(vec![job]),
        kind: Some(vec![ArtifactKindName::File, ArtifactKindName::TestReport]),
        ..ArtifactFilter::default()
    };
    let paging = crate::args::Paging {
        all: true,
        ..Default::default()
    };
    list_page(api, filter, &paging)
        .await?
        .into_iter()
        .find(|a| a.spec.name() == path)
        .ok_or_else(|| CliError::Usage(format!("job {job} has no artifact {path:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_work_dir() {
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path().join("work");
        std::fs::create_dir_all(w.join("dist")).unwrap();
        let f = w.join("dist/app.tar.gz");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(artifact_name(&f, Some(&w)).unwrap(), "dist/app.tar.gz");
        assert_eq!(
            artifact_name(Path::new("./dist/x.txt"), None).unwrap(),
            "dist/x.txt"
        );
        assert_eq!(
            artifact_name(Path::new("../up/x.txt"), None).unwrap(),
            "x.txt"
        );
        assert_eq!(artifact_name(&f, None).unwrap(), "app.tar.gz");
    }
}
