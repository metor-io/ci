//! The jobs a submission or a run would create and each one's place in line (D295), asked of the
//! server shortly after each edit.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    App, Context, EventEmitter, IntoElement, Render, SharedString, Task, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{Form, Place, Preview, PreviewJob};
use metor_ci_types::{JobId, JobSpecId};
use metor_gpui::{StateTone, theme};
use serde_json::{Map, Value};

use crate::session::{Session, session};
use crate::views::common::muted;

/// How long to wait after an edit, so typing asks once.
pub const SETTLE: Duration = Duration::from_millis(350);

/// How often to ask again while it shows, since the line moves.
const REFRESH: Duration = Duration::from_secs(30);

/// What would create the jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Gate(JobId),
    Spec(JobSpecId),
}

impl Source {
    /// What it asks for with `args` so far (D300).
    pub async fn form(
        self,
        client: &metor_ci_client::Client,
        args: Map<String, Value>,
    ) -> Result<Form, metor_ci_client::Error> {
        match self {
            Self::Gate(id) => client.jobs().form(id, args).await,
            Self::Spec(id) => client.job_specs().form(id, args).await,
        }
    }
}

/// Told when a new preview arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Previewed;

/// The last preview, kept on screen while the next one loads.
pub struct PreviewPane {
    source: Source,
    shown: Option<Result<Preview, SharedString>>,
    _asking: Task<()>,
}

impl EventEmitter<Previewed> for PreviewPane {}

/// `1st`, `2nd`, `3rd`, `4th`, `11th`.
fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Where a job would stand: `next in line · 1 running`, `3rd in queue bench-a`.
pub fn place_label(place: &Place) -> String {
    let nth = |n: u32| match n {
        1 => "next".to_owned(),
        n => ordinal(n),
    };
    match place {
        Place::Runner {
            position, running, ..
        } => {
            let busy = match running {
                0 => String::new(),
                n => format!(" · {n} running"),
            };
            format!("{} in line{busy}", nth(*position))
        }
        Place::Queue { name, position, .. } => format!("{} in queue {name}", nth(*position)),
        Place::NoRunner => "no online runner can take this".into(),
    }
}

/// How deep each job sits under the preview's top-level ones, in order.
fn depths(jobs: &[PreviewJob]) -> Vec<usize> {
    let mut by_key: HashMap<u32, usize> = HashMap::new();
    jobs.iter()
        .map(|j| {
            let depth = j.parent.and_then(|p| by_key.get(&p)).map_or(0, |d| d + 1);
            by_key.insert(j.key, depth);
            depth
        })
        .collect()
}

impl PreviewPane {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            shown: None,
            _asking: Task::ready(()),
        }
    }

    /// The last preview, or why there is none.
    pub fn shown(&self) -> Option<&Result<Preview, SharedString>> {
        self.shown.as_ref()
    }

    /// Asks what `args` would create, once they have stopped changing, and again every
    /// [`REFRESH`]. `None` while they don't pass, which leaves nothing to ask.
    pub fn ask(&mut self, args: Option<Map<String, Value>>, cx: &mut Context<Self>) {
        let Some(args) = args else {
            self.shown = None;
            self._asking = Task::ready(());
            cx.emit(Previewed);
            cx.notify();
            return;
        };
        let source = self.source;
        self._asking = cx.spawn(async move |this, cx| {
            let mut wait = SETTLE;
            loop {
                cx.background_executor().timer(wait).await;
                wait = REFRESH;
                let Ok(Some(client)) = this.update(cx, |_, cx| session(cx).client().cloned())
                else {
                    return;
                };
                let result = match source {
                    Source::Gate(id) => client.jobs().preview(id, args.clone()).await,
                    Source::Spec(id) => client.job_specs().preview(id, args.clone()).await,
                };
                let alive = this.update(cx, |this, cx| {
                    this.shown = match result {
                        Ok(p) => Some(Ok(p)),
                        Err(e) if Session::expire(&e, cx) => None,
                        Err(e) => Some(Err(e.to_string().into())),
                    };
                    cx.emit(Previewed);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        });
    }

    /// The place of each stage's first job, by stage.
    pub fn stage_places(&self) -> HashMap<String, SharedString> {
        let mut places = HashMap::new();
        if let Some(Ok(p)) = &self.shown {
            for j in &p.jobs {
                if let (Some(stage), Some(place)) = (&j.stage, &j.place) {
                    places
                        .entry(stage.clone())
                        .or_insert_with(|| place_label(place).into());
                }
            }
        }
        places
    }

    fn row(job: &PreviewJob, depth: usize, cx: &App) -> gpui::Div {
        let theme = theme(cx);
        let place = match &job.place {
            Some(p) => place_label(p),
            None => "waits for a person".into(),
        };
        let color = match &job.place {
            Some(Place::NoRunner) => theme.state_color(StateTone::Failure),
            // A later job's place is where it would stand now, not when its turn comes.
            _ if !job.starts_now => muted(cx),
            _ => theme.text_secondary,
        };
        div()
            .flex()
            .flex_row()
            .gap(px(12.0))
            .pl(px(14.0 * depth as f32))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_color(theme.text_primary)
                    .child(job.name.clone()),
            )
            .child(div().flex_none().text_color(color).child(place))
    }
}

impl Render for PreviewPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let body = div().flex().flex_col().gap(px(4.0));
        match &self.shown {
            None => body,
            Some(Err(e)) => body.child(
                div()
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(e.clone()),
            ),
            Some(Ok(p)) => {
                let title = match p.jobs.len() {
                    0 => "Creates no jobs".to_owned(),
                    1 => "Creates 1 job".to_owned(),
                    n => format!("Creates {n} jobs"),
                };
                let rows: Vec<_> = p
                    .jobs
                    .iter()
                    .zip(depths(&p.jobs))
                    .map(|(j, depth)| Self::row(j, depth, cx))
                    .collect();
                body.child(div().text_color(muted(cx)).child(title))
                    .children(rows)
                    .children(
                        p.printed
                            .iter()
                            .map(|l| div().text_color(muted(cx)).child(l.clone())),
                    )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_read_as_sentences() {
        let place = |position, running| Place::Runner {
            position,
            runners: 2,
            running,
        };
        assert_eq!(place_label(&place(5, 1)), "5th in line · 1 running");
        assert_eq!(place_label(&place(1, 0)), "next in line");
        let nth: Vec<String> = [2, 3, 11, 12, 13, 21, 112].map(ordinal).to_vec();
        assert_eq!(nth, ["2nd", "3rd", "11th", "12th", "13th", "21st", "112th"]);
    }
}
