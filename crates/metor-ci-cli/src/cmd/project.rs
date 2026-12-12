//! `project` commands (plan 17 §6).

use metor_ci_types::Project;
use metor_ci_types::api::{CreateProject, ProjectFilter, Ref};

use super::{delete_named, list_page};
use crate::args::ProjectCmd;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::{ProjectList, ProjectView};

pub async fn run(ctx: &Ctx, cmd: ProjectCmd) -> Result<u8> {
    let client = ctx.client()?;
    match cmd {
        ProjectCmd::List { paging } => {
            let sp = ctx.p.spinner("listing projects");
            let projects = list_page(&client.projects(), ProjectFilter::default(), &paging).await?;
            drop(sp);
            ctx.p.print(&ProjectList {
                projects,
                current: ctx.project().0,
            })?;
        }
        ProjectCmd::Get { project } => {
            let name = project.unwrap_or_else(|| ctx.project().0);
            let p = client.projects().get(Ref::<Project>::parse(&name)).await?;
            ctx.p.print(&ProjectView(p))?;
        }
        ProjectCmd::Create {
            name,
            description,
            metadata,
            id_token_sub,
        } => {
            let body = CreateProject {
                name,
                description,
                metadata: super::meta::parse_entries(&metadata)?,
                id_token_sub,
            };
            let p = client.projects().create(&body).await?;
            ctx.p.print(&ProjectView(p))?;
        }
        ProjectCmd::Update {
            project,
            description,
            id_token_sub,
            default_sub,
        } => {
            let name = project.unwrap_or_else(|| ctx.project().0);
            let api = client.projects();
            let mut p = api.get(Ref::<Project>::parse(&name)).await?;
            if let Some(d) = description {
                p.spec.description = (!d.is_empty()).then_some(d);
            }
            if default_sub {
                p.spec.id_token_sub = None;
            } else if id_token_sub.is_some() {
                p.spec.id_token_sub = id_token_sub;
            }
            let p = api.update(&p).await?;
            ctx.p.print(&ProjectView(p))?;
        }
        ProjectCmd::Delete { projects, yes } => {
            return delete_named(ctx, &client.projects(), &projects, yes, "project", |p| {
                format!("delete project {}?", p.name)
            })
            .await;
        }
    }
    Ok(0)
}
