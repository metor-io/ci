//! `job watch`, `runner watch` and `queue watch` (plan 04 §4.6, §5; plan 09 §1.4).
//!
//! Both commands build a stream of [`ListWatchEvent`]s and a [`View`] describing how to show
//! them, then hand both to [`drive`], which keeps the live set and redraws it.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use futures_util::{FutureExt, Stream, StreamExt, TryStreamExt};
use metor_ci_client::ListWatchEvent;
use metor_ci_types::api::{JobFilter, Order, QueueFilter, Ref, RunnerFilter, WebhookFilter};
use metor_ci_types::{Event, Job, JobStateKind, Object, Queue, Runner, Spec, Webhook};
use serde::Serialize;

use crate::args::{JobWatchArgs, states};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::follow::{JobOutcome, ctrl_c};
use crate::output::{
    JobList, JobView, Printer, QueueList, QueueView, Render, RunnerList, RunnerView, WebhookList,
    WebhookView,
};

/// Terminal jobs stay in the live list this long.
const LINGER: Duration = Duration::from_secs(30);
/// Pretty runner lists re-list this often, since heartbeats emit no events.
const RELIST_TICKS: u32 = 10;

type Items<T> = BoxStream<'static, Result<ListWatchEvent<T>>>;
type Draw<T> = Box<dyn Fn(&Printer, Vec<Object<T>>) -> io::Result<Vec<u8>> + Send + Sync>;
type ExitFn<T> = fn(&Object<T>) -> Option<u8>;
type Relist<T> = Box<dyn Fn() -> BoxFuture<'static, Result<Vec<Object<T>>>> + Send + Sync>;

/// How one watch mode shows its objects.
struct View<T: Spec> {
    /// The state column of raw rows.
    state: fn(&Object<T>) -> String,
    /// Renders the pretty view of the live set.
    draw: Draw<T>,
    /// Drop objects for which this holds after [`LINGER`].
    linger: Option<fn(&Object<T>) -> bool>,
    /// Exit with this code once it returns `Some` for the watched object.
    exit: Option<ExitFn<T>>,
    /// Pretty mode re-fetches the set with this every [`RELIST_TICKS`] seconds.
    relist: Option<Relist<T>>,
    /// Single-object mode: a `delete` event ends the watch with [`CliError::Deleted`].
    single: bool,
}

fn from_list_watch<T: Spec>(
    s: impl Stream<Item = metor_ci_client::Result<ListWatchEvent<T>>> + Send + 'static,
) -> Items<T> {
    s.map_err(CliError::from).boxed()
}

fn from_events<T: Spec>(
    s: impl Stream<Item = metor_ci_client::Result<Event<T>>> + Send + 'static,
) -> Items<T> {
    s.map_ok(ListWatchEvent::Event)
        .map_err(CliError::from)
        .boxed()
}

/// A single object as a one-item snapshot, followed by its watch.
fn single<T: Spec>(
    obj: Object<T>,
    s: impl Stream<Item = metor_ci_client::Result<Event<T>>> + Send + 'static,
) -> Items<T> {
    let as_of = obj.version;
    let snapshot = ListWatchEvent::Snapshot {
        items: vec![obj],
        as_of,
    };
    futures_util::stream::once(async move { Ok(snapshot) })
        .chain(from_events(s))
        .boxed()
}

fn render<R: Render>(p: &Printer, r: &R) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    p.render(r, &mut v)?;
    Ok(v)
}

pub async fn jobs(ctx: &Ctx, a: JobWatchArgs) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.jobs();
    let runners = if ctx.p.is_pretty() {
        ctx.runner_names(&client).await
    } else {
        HashMap::new()
    };
    let job_state: fn(&Object<Job>) -> String = |j| j.spec.state.kind().to_string();
    let (stream, view) = match a.id {
        Some(id) => {
            let job = api.get(id).await?;
            let since = a.since.or(Some(job.version));
            let view = View {
                state: job_state,
                draw: Box::new(move |p, mut v| {
                    let job = v.remove(0);
                    render(
                        p,
                        &JobView {
                            job,
                            runners: runners.clone(),
                        },
                    )
                }),
                linger: None,
                exit: Some(|j| JobOutcome::of(&j.spec.state).map(JobOutcome::exit_code)),
                relist: None,
                single: true,
            };
            (single(job, api.watch_one(Ref::Id(id), since)), view)
        }
        None => {
            let explicit = states(&a.state);
            let filter = JobFilter {
                state: explicit.clone().or_else(|| {
                    Some(
                        JobStateKind::ALL
                            .iter()
                            .copied()
                            .filter(|k| !k.is_terminal())
                            .collect(),
                    )
                }),
                parent: a.parent,
                ..Default::default()
            };
            let stream = match a.since {
                Some(s) => from_events(api.watch(filter, Some(s))),
                None => from_list_watch(api.list_watch(filter)),
            };
            let view = View {
                state: job_state,
                draw: Box::new(move |p, mut jobs| {
                    jobs.reverse();
                    render(
                        p,
                        &JobList {
                            jobs,
                            runners: runners.clone(),
                        },
                    )
                }),
                linger: explicit
                    .is_none()
                    .then_some(|j: &Object<Job>| j.spec.state.is_terminal()),
                exit: None,
                relist: None,
                single: false,
            };
            (stream, view)
        }
    };
    drive(&ctx.p, stream, view).await
}

pub async fn runners(ctx: &Ctx, runner: Option<String>, since: Option<i64>) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.runners();
    let state: fn(&Object<Runner>) -> String = |r| {
        if r.derived.online {
            "online"
        } else {
            "offline"
        }
        .into()
    };
    let (stream, view) = match runner {
        Some(r) => {
            let obj = api.get(Ref::<Runner>::parse(&r)).await?;
            let s = api.watch_one(Ref::Id(obj.id), since.or(Some(obj.version)));
            let view = View {
                state,
                draw: Box::new(|p, mut v| render(p, &RunnerView(v.remove(0)))),
                linger: None,
                exit: None,
                relist: None,
                single: true,
            };
            (single(obj, s), view)
        }
        None => {
            let stream = match since {
                Some(s) => from_events(api.watch(RunnerFilter::default(), Some(s))),
                None => from_list_watch(api.list_watch(RunnerFilter::default())),
            };
            let relist_api = api.clone();
            let view = View {
                state,
                draw: Box::new(|p, mut v| {
                    v.reverse();
                    render(p, &RunnerList(v))
                }),
                linger: None,
                exit: None,
                relist: Some(Box::new(move || {
                    let api = relist_api.clone();
                    async move {
                        Ok(api
                            .list_all(RunnerFilter::default(), Order::Asc)
                            .try_collect()
                            .await?)
                    }
                    .boxed()
                })),
                single: false,
            };
            (stream, view)
        }
    };
    drive(&ctx.p, stream, view).await
}

pub async fn queues(ctx: &Ctx, queue: Option<String>, since: Option<i64>) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.queues();
    let state: fn(&Object<Queue>) -> String = |q| {
        format!(
            "{}/{} {}",
            q.spec.active.len(),
            q.spec.concurrency,
            q.spec.entries.len()
        )
    };
    let (stream, view) = match queue {
        Some(r) => {
            let obj = api.get(Ref::<Queue>::parse(&r)).await?;
            let s = api.watch_one(Ref::Id(obj.id), since.or(Some(obj.version)));
            let view = View {
                state,
                draw: Box::new(|p, mut v| render(p, &QueueView(v.remove(0)))),
                linger: None,
                exit: None,
                relist: None,
                single: true,
            };
            (single(obj, s), view)
        }
        None => {
            let stream = match since {
                Some(s) => from_events(api.watch(QueueFilter::default(), Some(s))),
                None => from_list_watch(api.list_watch(QueueFilter::default())),
            };
            let view = View {
                state,
                draw: Box::new(|p, mut v| {
                    v.reverse();
                    render(p, &QueueList(v))
                }),
                linger: None,
                exit: None,
                relist: None,
                single: false,
            };
            (stream, view)
        }
    };
    drive(&ctx.p, stream, view).await
}

pub async fn webhooks(ctx: &Ctx, webhook: Option<String>, since: Option<i64>) -> Result<u8> {
    let client = ctx.client()?;
    let api = client.webhooks();
    let state: fn(&Object<Webhook>) -> String = |h| {
        if h.spec.secret_set_at.is_some() {
            "secret".into()
        } else {
            "no-secret".into()
        }
    };
    let (stream, view) = match webhook {
        Some(r) => {
            let obj = api.get(Ref::<Webhook>::parse(&r)).await?;
            let s = api.watch_one(Ref::Id(obj.id), since.or(Some(obj.version)));
            let url = client.hook_url(&obj.name);
            let view = View {
                state,
                draw: Box::new(move |p, mut v| {
                    render(
                        p,
                        &WebhookView {
                            hook: v.remove(0),
                            url: url.clone(),
                        },
                    )
                }),
                linger: None,
                exit: None,
                relist: None,
                single: true,
            };
            (single(obj, s), view)
        }
        None => {
            let stream = match since {
                Some(s) => from_events(api.watch(WebhookFilter::default(), Some(s))),
                None => from_list_watch(api.list_watch(WebhookFilter::default())),
            };
            let view = View {
                state,
                draw: Box::new(|p, mut v| {
                    v.reverse();
                    render(p, &WebhookList(v))
                }),
                linger: None,
                exit: None,
                relist: None,
                single: false,
            };
            (stream, view)
        }
    };
    drive(&ctx.p, stream, view).await
}

/// The `op` column of raw rows.
fn op<T: Spec>(e: &Event<T>) -> &'static str {
    match e {
        Event::Create { .. } => "create",
        Event::Update { .. } => "update",
        Event::Delete { .. } => "delete",
    }
}

/// The JSON line for a snapshot; events are printed as themselves.
#[derive(Serialize)]
struct SnapshotLine<'a, T: Spec> {
    op: &'static str,
    objects: &'a [Object<T>],
}

/// Consumes `stream`, keeping the live set and printing it as the format asks: every item as a
/// line in raw and json, a redrawn view in pretty.
async fn drive<T: Spec>(p: &Printer, mut stream: Items<T>, view: View<T>) -> Result<u8> {
    let mut items: BTreeMap<i64, (Object<T>, Option<Instant>)> = BTreeMap::new();
    let mut seq: Option<i64> = None;
    let term = console::Term::stdout();
    let mut drawn = 0;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut ticks = 0u32;
    let raw_row = |seq: Option<i64>, op: &str, o: &Object<T>| {
        let id: i64 = o.id.into();
        format!(
            "{}\t{op}\t{id}\t{}\t{}",
            seq.map_or("-".into(), |s| s.to_string()),
            (view.state)(o),
            o.name
        )
    };
    let upsert = |items: &mut BTreeMap<i64, (Object<T>, Option<Instant>)>, o: Object<T>| {
        let done = view.linger.is_some_and(|f| f(&o)).then(Instant::now);
        items.insert(o.id.into(), (o, done));
    };
    loop {
        let mut exit = None;
        tokio::select! {
            item = stream.next() => {
                let Some(item) = item else { break };
                match item? {
                    ListWatchEvent::Snapshot { items: objs, as_of } => {
                        seq = Some(as_of);
                        items.clear();
                        if p.is_json() {
                            p.json_line(&SnapshotLine { op: "snapshot", objects: &objs })?;
                        }
                        for o in objs {
                            if p.is_raw() {
                                p.line(raw_row(None, "create", &o))?;
                            }
                            exit = exit.or(view.exit.and_then(|f| f(&o)));
                            upsert(&mut items, o);
                        }
                    }
                    ListWatchEvent::Event(ev) => {
                        seq = Some(ev.seq());
                        if p.is_json() {
                            p.json_line(&ev)?;
                        }
                        match &ev {
                            Event::Delete { seq, id } => {
                                let id: i64 = (*id).into();
                                if p.is_raw() {
                                    p.line(format!("{seq}\tdelete\t{id}\t-\t-"))?;
                                }
                                items.remove(&id);
                                if view.single {
                                    return Err(CliError::Deleted { kind: T::TYPE, id });
                                }
                            }
                            Event::Create { seq, object } | Event::Update { seq, object } => {
                                if p.is_raw() {
                                    p.line(raw_row(Some(*seq), op(&ev), object))?;
                                }
                                exit = view.exit.and_then(|f| f(object));
                                upsert(&mut items, object.clone());
                            }
                        }
                    }
                }
            }
            _ = tick.tick() => {
                ticks += 1;
                items.retain(|_, (_, done)| done.is_none_or(|t| t.elapsed() < LINGER));
                if p.is_pretty() && ticks.is_multiple_of(RELIST_TICKS) && let Some(relist) = &view.relist {
                    let fresh = relist().await?;
                    items.clear();
                    for o in fresh {
                        upsert(&mut items, o);
                    }
                }
            }
            () = ctrl_c() => {
                if let Some(s) = seq {
                    eprintln!("last seq: {s}");
                }
                return Err(CliError::Interrupted(format!(
                    "watch stopped{}",
                    seq.map_or(String::new(), |s| format!(" at seq {s}"))
                )));
            }
        }
        if p.is_pretty() {
            let objs = items.values().map(|(o, _)| o.clone()).collect::<Vec<_>>();
            if !objs.is_empty() || view.exit.is_none() {
                let mut buf = (view.draw)(p, objs)?;
                if view.exit.is_none() {
                    buf.extend_from_slice(format!("seq {}\n", seq.unwrap_or_default()).as_bytes());
                }
                if drawn > 0 {
                    term.clear_last_lines(drawn)?;
                }
                drawn = buf.iter().filter(|&&b| b == b'\n').count();
                let mut out = io::stdout().lock();
                out.write_all(&buf)?;
                out.flush()?;
            }
        }
        if let Some(code) = exit {
            return Ok(code);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use metor_ci_types::ObjectType;

    use super::*;
    use crate::OutputFormat;
    use crate::output::fixtures;

    /// A one-job snapshot followed by that job's deletion.
    fn snapshot_then_delete() -> (Object<Job>, Items<Job>) {
        let job = fixtures::one_task_job();
        let items = futures_util::stream::iter([
            Ok(ListWatchEvent::Snapshot {
                items: vec![job.clone()],
                as_of: job.version,
            }),
            Ok(ListWatchEvent::Event(Event::Delete {
                seq: job.version + 1,
                id: job.id,
            })),
        ])
        .boxed();
        (job, items)
    }

    fn view(single: bool) -> View<Job> {
        View {
            state: |j| j.spec.state.kind().to_string(),
            draw: Box::new(|_, _| Ok(Vec::new())),
            linger: None,
            exit: single.then_some(|_: &Object<Job>| None),
            relist: None,
            single,
        }
    }

    #[tokio::test]
    async fn deleting_the_watched_job_exits_3() {
        let p = Printer::fixed(OutputFormat::Raw, false, 80, fixtures::now());
        let (job, items) = snapshot_then_delete();
        let e = drive(&p, items, view(true)).await.unwrap_err();
        assert!(
            matches!(e, CliError::Deleted { kind: ObjectType::Job, id } if id == job.id.0),
            "{e:?}"
        );
        assert_eq!(e.exit_code(), 3);
        assert_eq!(e.to_string(), format!("job #{} was deleted", job.id));
    }

    #[tokio::test]
    async fn deletes_in_list_mode_just_drop_the_row() {
        let p = Printer::fixed(OutputFormat::Raw, false, 80, fixtures::now());
        let (_, items) = snapshot_then_delete();
        assert_eq!(drive(&p, items, view(false)).await.unwrap(), 0);
    }
}
