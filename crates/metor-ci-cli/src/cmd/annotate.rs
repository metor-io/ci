//! `metor-ci annotate`: markdown cards on a job's page (plan 20 §7, D187).

use std::io::{IsTerminal, Read};

use metor_ci_types::api::{ArtifactFilter, CreateArtifact, NewArtifact};
use metor_ci_types::artifact::{AnnotationStyle, ArtifactKind, DEFAULT_CONTEXT};
use metor_ci_types::{ArtifactKindName, JobId, TaskKey};

use crate::args::{AnnotateArgs, AnnotationStyleArg};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::style::OK;

/// The environment variable naming the task a process runs in.
const ENV_TASK_KEY: &str = "METOR_CI_TASK_KEY";

impl From<AnnotationStyleArg> for AnnotationStyle {
    fn from(s: AnnotationStyleArg) -> Self {
        match s {
            AnnotationStyleArg::Info => Self::Info,
            AnnotationStyleArg::Success => Self::Success,
            AnnotationStyleArg::Warning => Self::Warning,
            AnnotationStyleArg::Error => Self::Error,
        }
    }
}

pub async fn run(ctx: &Ctx, a: AnnotateArgs) -> Result<u8> {
    let job = match a.job {
        Some(id) => JobId(id),
        None => ctx.ambient_job().ok_or_else(|| {
            CliError::Usage("specify a job with --job, or run inside a task".into())
        })?,
    };
    let context = a.card.unwrap_or_else(|| DEFAULT_CONTEXT.to_owned());
    let api = ctx.client()?.artifacts();
    if a.remove {
        let filter = ArtifactFilter {
            job: Some(vec![job]),
            kind: Some(vec![ArtifactKindName::Annotation]),
            ..ArtifactFilter::default()
        };
        let paging = crate::args::Paging {
            all: true,
            ..Default::default()
        };
        let found = super::list_page(&api, filter, &paging)
            .await?
            .into_iter()
            .find(|c| matches!(&c.spec.kind, ArtifactKind::Annotation { context: c, .. } if *c == context));
        let Some(card) = found else {
            ctx.p.warn(format!("job {job} has no card {context:?}"));
            return Ok(0);
        };
        api.delete(card.id).await?;
        let pretty = format!(
            " {} removed card {context:?} from job #{job}",
            ctx.p.paint_out(OK, "✓")
        );
        ctx.p.object_line(&card, pretty, card.id)?;
        return Ok(0);
    }
    let body = match a.body {
        Some(b) => b,
        None if std::io::stdin().is_terminal() => {
            return Err(CliError::Usage(
                "provide annotation text as an argument or on stdin".into(),
            ));
        }
        None => {
            let mut b = String::new();
            std::io::stdin().read_to_string(&mut b)?;
            b
        }
    };
    let task = std::env::var(ENV_TASK_KEY)
        .ok()
        .and_then(|k| TaskKey::new(&k).ok())
        .filter(|_| a.job.is_none_or(|j| ctx.ambient_job() == Some(JobId(j))));
    let req = CreateArtifact {
        job,
        task,
        kind: NewArtifact::Annotation {
            context: Some(context.clone()),
            style: a.style.into(),
            body,
        },
    };
    let card = api.create(&req).await?;
    let pretty = format!(
        " {} annotated job #{job} ({context})",
        ctx.p.paint_out(OK, "✓")
    );
    ctx.p.object_line(&card, pretty, card.id)?;
    Ok(0)
}
