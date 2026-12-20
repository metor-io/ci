//! `metor-ci action`: spec programs a task publishes as buttons on its job's page (plan 20 §8,
//! D188).

use std::io::Read;

use metor_ci_types::api::{ArtifactFilter, CreateArtifact, NewArtifact, Ref, RunAction};
use metor_ci_types::artifact::ArtifactKind;
use metor_ci_types::{ArtifactId, ArtifactKindName, JobId};

use crate::args::ActionCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::ArtifactList;
use crate::style::OK;

fn job_of(ctx: &Ctx, job: Option<i64>) -> Result<JobId> {
    match job {
        Some(id) => Ok(JobId(id)),
        None => ctx
            .ambient_job()
            .ok_or_else(|| CliError::Usage("name a job with --job, or run inside a task".into())),
    }
}

pub async fn run(ctx: &Ctx, cmd: ActionCmd) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.artifacts();
    match cmd {
        ActionCmd::Add {
            label,
            description,
            file,
            job,
        } => {
            let job = job_of(ctx, job)?;
            let program = if file.as_os_str() == "-" {
                let mut p = String::new();
                std::io::stdin().read_to_string(&mut p)?;
                p
            } else {
                std::fs::read_to_string(&file)?
            };
            let req = CreateArtifact {
                job,
                task: None,
                kind: NewArtifact::Action {
                    label: label.clone(),
                    description,
                    program,
                },
            };
            let action = api.create(&req).await?;
            let pretty = format!(
                " {} added action {label:?} (#{}) to job #{job}",
                ctx.p.paint_out(OK, "✓"),
                action.id
            );
            ctx.p.object_line(&action, pretty, action.id)?;
            Ok(0)
        }
        ActionCmd::List { job } => {
            let filter = ArtifactFilter {
                job: Some(vec![job_of(ctx, job)?]),
                kind: Some(vec![ArtifactKindName::Action]),
                ..ArtifactFilter::default()
            };
            let paging = crate::args::Paging {
                all: true,
                ..Default::default()
            };
            let items = super::list_page(&api, filter, &paging).await?;
            ctx.p.print(&ArtifactList(items))?;
            Ok(0)
        }
        ActionCmd::Run { id, args } => {
            let action = api.get(Ref::Id(ArtifactId(id))).await?;
            let ArtifactKind::Action { label, inputs, .. } = &action.spec.kind else {
                return Err(CliError::Usage(format!("#{id} isn't an action")));
            };
            let args = super::spec::collect_args(ctx, inputs, Default::default(), &args)?;
            let ran = api.run(action.id, &RunAction { args }).await?;
            for line in &ran.printed {
                ctx.p.status(line.clone());
            }
            let ids: Vec<String> = ran.jobs.iter().map(|j| format!("#{j}")).collect();
            let pretty = format!(
                " {} ran {label:?}: {}",
                ctx.p.paint_out(OK, "✓"),
                if ids.is_empty() {
                    "no jobs".to_string()
                } else {
                    format!("created {}", ids.join(", "))
                }
            );
            let raw = ran
                .jobs
                .iter()
                .map(|j| j.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            ctx.p.object_line(&ran, pretty, raw)?;
            Ok(0)
        }
    }
}
