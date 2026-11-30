//! `queue` commands.

use metor_ci_client::Mutate;
use metor_ci_types::api::{CreateQueue, QueueFilter, Ref};
use metor_ci_types::{Object, Queue, QueueEntryId};

use super::{list_page, watch};
use crate::args::QueueCmd;
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{QueueList, QueueView};

pub async fn run(ctx: &Ctx, cmd: QueueCmd) -> Result<u8> {
    match cmd {
        QueueCmd::List { name, paging } => {
            let client = ctx.client()?;
            let sp = ctx.p.spinner("listing queues");
            let queues = list_page(
                &ctx.in_project(&client).queues(),
                QueueFilter {
                    name,
                    ..QueueFilter::default()
                },
                &paging,
            )
            .await?;
            drop(sp);
            ctx.p.print(&QueueList(queues))?;
            Ok(0)
        }
        QueueCmd::Get { queue } => {
            let q = ctx
                .in_project(&ctx.client()?)
                .queues()
                .get(Ref::parse(&queue))
                .await?;
            ctx.p.print(&QueueView(q))?;
            Ok(0)
        }
        QueueCmd::Create {
            name,
            concurrency,
            paused,
        } => {
            let body = CreateQueue {
                name,
                concurrency,
                paused,
            };
            let q = ctx
                .in_project(&ctx.client()?)
                .queues()
                .create(&body)
                .await?;
            ctx.p.print(&QueueView(q))?;
            Ok(0)
        }
        QueueCmd::Update {
            queue,
            concurrency,
            pause,
            resume,
        } => {
            let paused = match (pause, resume) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            let q = edit(ctx, &queue, |q| {
                if let Some(c) = concurrency {
                    q.concurrency = c;
                }
                if let Some(p) = paused {
                    q.paused = p;
                }
            })
            .await?;
            ctx.p.print(&QueueView(q))?;
            Ok(0)
        }
        QueueCmd::Remove { queue, entries } => {
            let client = ctx.client()?;
            let q = ctx
                .in_project(&client)
                .queues()
                .get(Ref::parse(&queue))
                .await?;
            let missing: Vec<String> = entries
                .iter()
                .filter(|e| q.spec.position(**e).is_none())
                .map(ToString::to_string)
                .collect();
            if !missing.is_empty() {
                ctx.p
                    .warn(format!("not waiting in {}: {}", q.name, missing.join(", ")));
            }
            let q = ctx
                .in_project(&client)
                .queues()
                .remove_entries(q.id, &entries)
                .await?;
            ctx.p.print(&QueueView(q))?;
            Ok(0)
        }
        QueueCmd::Move { queue, entry, to } => {
            let q = move_entry(ctx, &queue, entry, to).await?;
            ctx.p.print(&QueueView(q))?;
            Ok(0)
        }
        QueueCmd::Delete { queues, yes } => delete(ctx, &queues, yes).await,
        QueueCmd::Watch { queue, since } => watch::queues(ctx, queue, since).await,
    }
}

/// Applies `f` to the queue's spec and PUTs it, retrying on conflict.
async fn edit(ctx: &Ctx, queue: &str, f: impl Fn(&mut Queue)) -> Result<Object<Queue>> {
    let client = ctx.client()?;
    Ok(ctx
        .in_project(&client)
        .queues()
        .retry_on_conflict(Ref::<Queue>::parse(queue), |q| {
            let before = q.spec.clone();
            f(&mut q.spec);
            Ok(if q.spec == before {
                Mutate::Skip
            } else {
                Mutate::Write
            })
        })
        .await?)
}

/// Moves `entry` to the 1-based position `to`, clamped to the end of the queue.
async fn move_entry(
    ctx: &Ctx,
    queue: &str,
    entry: QueueEntryId,
    to: usize,
) -> Result<Object<Queue>> {
    if to == 0 {
        return Err(CliError::Usage("positions start at 1".into()));
    }
    let client = ctx.client()?;
    let q = ctx
        .in_project(&client)
        .queues()
        .get(Ref::<Queue>::parse(queue))
        .await?;
    if q.spec.position(entry).is_none() {
        return Err(CliError::Usage(format!(
            "entry {entry} is not waiting in {}",
            q.name
        )));
    }
    Ok(ctx
        .in_project(&client)
        .queues()
        .retry_on_conflict_from(q, |q| {
            let Some(from) = q.spec.position(entry) else {
                return Err(metor_ci_client::Error::Aborted(format!(
                    "entry {entry} left the queue"
                )));
            };
            let e = q.spec.entries.remove(from - 1);
            let at = (to - 1).min(q.spec.entries.len());
            q.spec.entries.insert(at, e);
            Ok(if from - 1 == at {
                Mutate::Skip
            } else {
                Mutate::Write
            })
        })
        .await?)
}

async fn delete(ctx: &Ctx, refs: &[String], yes: bool) -> Result<u8> {
    let client = ctx.client()?;
    super::delete_named(
        ctx,
        &ctx.in_project(&client).queues(),
        refs,
        yes,
        "queue",
        |q| format!("delete queue {} (#{})?", q.name, q.id),
    )
    .await
}
