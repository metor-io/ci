//! `runner` commands other than `start` (plan 04 §5).

use metor_ci_types::Runner;
use metor_ci_types::api::{Ref, RunnerFilter};

use super::{confirm, list_page, watch};
use crate::args::{RunnerListArgs, RunnerManageCmd};
use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::{RunnerList, RunnerView};
use crate::style::OK;

pub async fn run(ctx: &Ctx, cmd: RunnerManageCmd) -> Result<u8> {
    match cmd {
        RunnerManageCmd::List(a) => list(ctx, a).await,
        RunnerManageCmd::Get { runner } => {
            let r = ctx
                .client()?
                .runners()
                .get(Ref::<Runner>::parse(&runner))
                .await?;
            ctx.p.print(&RunnerView(r))?;
            Ok(0)
        }
        RunnerManageCmd::Delete { runners, yes } => delete(ctx, &runners, yes).await,
        RunnerManageCmd::Watch { runner, since } => watch::runners(ctx, runner, since).await,
    }
}

async fn list(ctx: &Ctx, a: RunnerListArgs) -> Result<u8> {
    let client = ctx.client()?;
    let filter = RunnerFilter {
        name: a.name,
        online: match (a.online, a.offline) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        },
    };
    let sp = ctx.p.spinner("listing runners");
    let runners = list_page(&client.runners(), filter, &a.paging).await?;
    drop(sp);
    ctx.p.print(&RunnerList(runners))?;
    Ok(0)
}

async fn delete(ctx: &Ctx, refs: &[String], yes: bool) -> Result<u8> {
    let client = ctx.client()?;
    for r in refs {
        let runner = client.runners().get(Ref::<Runner>::parse(r)).await?;
        if !confirm(
            ctx,
            yes,
            &format!("delete runner {} (#{})?", runner.name, runner.id),
        )? {
            continue;
        }
        client.runners().delete_if(&runner).await?;
        let pretty = format!(
            " {} deleted runner {} (#{})",
            ctx.p.paint_out(OK, "✓"),
            runner.name,
            runner.id
        );
        ctx.p.object_line(&runner, pretty, runner.id)?;
    }
    Ok(0)
}
