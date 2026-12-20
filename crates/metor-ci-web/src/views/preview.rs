//! What the server says a submission or a run would do, asked shortly after each edit (D295): why it
//! would fail, or each stage's place in line.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    Context, Div, ElementId, EventEmitter, IntoElement, Render, SharedString, Stateful, Task,
    Window, div, prelude::*,
};
use metor_ci_types::api::{Form, Place, Preview};
use metor_ci_types::{JobId, JobSpecId};
use metor_gpui::{Pill, StateTone, Theme, theme};
use serde_json::{Map, Value};

use crate::session::{Session, session};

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

/// How many jobs would run before one at `place`, in a few words, and the same as a sentence.
pub fn place_text(place: &Place) -> (String, String) {
    let ahead = |position: u32| match position.saturating_sub(1) {
        0 => "Next up".to_owned(),
        n => format!("{n} ahead"),
    };
    let jobs = |n: u32| match n {
        1 => "1 job".to_owned(),
        n => format!("{n} jobs"),
    };
    let before = |position: u32| match position.saturating_sub(1) {
        0 => "No job is waiting ahead of this one".to_owned(),
        1 => "1 job would run before this one".to_owned(),
        n => format!("{n} jobs would run before this one"),
    };
    match place {
        Place::Runner {
            position,
            runners,
            running,
        } => {
            let runners = match runners {
                1 => "The 1 runner that can take it is".to_owned(),
                n => format!("The {n} runners that can take it are"),
            };
            let busy = match running {
                0 => "idle".to_owned(),
                n => format!("working on {}", jobs(*n)),
            };
            (
                ahead(*position),
                format!(
                    "{} if you submitted now. {runners} {busy}.",
                    before(*position)
                ),
            )
        }
        Place::Queue {
            name,
            position,
            active,
            ..
        } => (
            ahead(*position),
            format!(
                "{} in queue {name} if you submitted now. The queue is running {}.",
                before(*position),
                jobs(*active)
            ),
        ),
        Place::NoRunner => (
            "No runner".into(),
            "No online runner can take this, so it would wait for one.".into(),
        ),
    }
}

/// Where a job would stand, as a pill that explains itself on hover.
pub fn place_pill(id: impl Into<ElementId>, place: &Place, theme: &Theme) -> Stateful<Div> {
    let (short, long) = place_text(place);
    let pill = match place {
        Place::NoRunner => Pill::count(theme.state_color(StateTone::Failure), short),
        _ => Pill::new(short),
    };
    pill.tooltip(long).render(id, theme)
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
    pub fn stage_places(&self) -> HashMap<String, Place> {
        let mut places = HashMap::new();
        if let Some(Ok(p)) = &self.shown {
            for j in &p.jobs {
                if let (Some(stage), Some(place)) = (&j.stage, &j.place) {
                    places.entry(stage.clone()).or_insert_with(|| place.clone());
                }
            }
        }
        places
    }
}

impl Render for PreviewPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failure = theme(cx).state_color(StateTone::Failure);
        let why = match &self.shown {
            Some(Err(why)) => Some(why.clone()),
            _ => None,
        };
        div()
            .min_w_0()
            .children(why.map(|why| div().text_color(failure).child(why)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_say_what_is_ahead() {
        let place = |position, running| Place::Runner {
            position,
            runners: 2,
            running,
        };
        let (short, long) = place_text(&place(5, 1));
        assert_eq!(short, "4 ahead");
        assert_eq!(
            long,
            "4 jobs would run before this one if you submitted now. The 2 runners that can take \
             it are working on 1 job."
        );
        let (short, long) = place_text(&place(1, 0));
        assert_eq!(short, "Next up");
        assert!(
            long.starts_with("No job is waiting ahead of this one if"),
            "{long}"
        );
        assert_eq!(place_text(&Place::NoRunner).0, "No runner");
    }
}
