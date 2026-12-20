//! `metor-ci meta`: read and merge metadata on a job, a task or a spec run (plan 16 §5).

use metor_ci_types::{JobId, Metadata, TaskKey};
use serde_json::Value;

use crate::args::MetaCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::MetaOut;

/// The environment variable naming the task a process runs in.
const ENV_TASK_KEY: &str = "METOR_CI_TASK_KEY";

pub async fn run(ctx: &Ctx, cmd: MetaCmd) -> Result<u8> {
    let (target, patch) = match cmd {
        MetaCmd::Get { target } => (target, None),
        MetaCmd::Set { entries, target } => (target, Some(parse_entries(&entries)?)),
        MetaCmd::Rm { keys, target } => {
            let patch = keys.into_iter().map(|k| (k, Value::Null)).collect();
            (target, Some(patch))
        }
    };
    let job = match target.job {
        Some(id) => JobId(id),
        None => ctx.ambient_job().ok_or_else(|| {
            CliError::Usage("specify a job with --job, or run inside a task".into())
        })?,
    };
    let client = ctx.client()?;
    let jobs = client.jobs();
    let metadata = if target.run {
        let current = jobs.get(job).await?;
        let run = current.spec.spec_run.ok_or_else(|| {
            CliError::Usage(format!("job #{job} was not created by a spec run"))
        })?;
        let specs = client.job_specs();
        match patch {
            Some(p) => {
                specs
                    .merge_run_metadata(run.spec, run.number, &p)
                    .await?
                    .metadata
            }
            None => specs.spec_run(run.spec, run.number).await?.metadata,
        }
    } else if let Some(task) = target.task {
        let key = match task.as_str() {
            "" => std::env::var(ENV_TASK_KEY)
                .map_err(|_| CliError::Usage("specify a task key with --task=KEY".into()))?,
            _ => task,
        };
        let key = TaskKey::new(&key).map_err(|e| CliError::Usage(format!("task {key:?}: {e}")))?;
        let job = match patch {
            Some(p) => jobs.merge_task_metadata(job, &key, &p).await?,
            None => jobs.get(job).await?,
        };
        job.spec
            .tasks
            .into_iter()
            .find(|t| t.id == key)
            .map(|t| t.metadata)
            .ok_or_else(|| CliError::Usage(format!("job {job} has no task {key}", job = job.id)))?
    } else {
        match patch {
            Some(p) => jobs.merge_metadata(job, &p).await?.spec.metadata,
            None => jobs.get(job).await?.spec.metadata,
        }
    };
    ctx.p.print(&MetaOut(metadata))?;
    Ok(0)
}

/// `KEY=VALUE` arguments as a patch: values that parse as JSON are JSON, others strings.
pub(super) fn parse_entries(entries: &[String]) -> Result<Metadata> {
    entries
        .iter()
        .map(|e| {
            let (k, v) = e
                .split_once('=')
                .ok_or_else(|| CliError::Usage(format!("expected KEY=VALUE, got {e:?}")))?;
            let value = serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_owned()));
            Ok((k.to_owned(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn values_are_json_when_they_parse() {
        let m = parse_entries(&[
            "git.commit=53ccffd".into(),
            "github.pr=42".into(),
            r#"coverage={"value":87,"unit":"%"}"#.into(),
            "note=a=b".into(),
        ])
        .unwrap();
        assert_eq!(m.get("git.commit"), Some(&json!("53ccffd")));
        assert_eq!(m.get("github.pr"), Some(&json!(42)));
        assert_eq!(m.get("coverage"), Some(&json!({"value": 87, "unit": "%"})));
        assert_eq!(m.get("note"), Some(&json!("a=b")));
        assert!(parse_entries(&["nope".into()]).is_err());
    }
}
