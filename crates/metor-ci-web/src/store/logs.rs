//! One task's log, fed by the log tail socket (plan 08 §6).
//!
//! The tail starts at the first chunk, so it replays the whole log and then follows it live; it
//! ends when the server says the task finished.

use futures_util::StreamExt;
use gpui::{Context, SharedString, Task};
use metor_ci_types::{JobId, TaskKey};

use crate::log::lines::LineIndex;
use crate::session::{Session, session};

/// Where a log feed is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedStatus {
    /// Replaying or following a running task.
    Live,
    /// The task finished and every chunk is in.
    Done,
    Failed(SharedString),
}

/// The lines of one task's log, kept live.
pub struct LogFeed {
    pub job: JobId,
    pub task: TaskKey,
    pub index: LineIndex,
    pub status: FeedStatus,
    _tail: Task<()>,
}

impl LogFeed {
    pub fn new(job: JobId, task: TaskKey, cx: &mut Context<Self>) -> Self {
        let tail = match session(cx).client() {
            Some(client) => {
                let stream = client.logs(job, task.clone()).tail(None);
                cx.spawn(async move |this, cx| {
                    let mut stream = Box::pin(stream);
                    while let Some(chunk) = stream.next().await {
                        let alive = this.update(cx, |feed, cx| {
                            match chunk {
                                Ok(chunk) => feed.index.push(&chunk),
                                Err(e) => {
                                    if !Session::expire(&e, cx) {
                                        feed.status = FeedStatus::Failed(e.to_string().into());
                                    }
                                }
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    this.update(cx, |feed, cx| {
                        if feed.status == FeedStatus::Live {
                            feed.index.finish();
                            feed.status = FeedStatus::Done;
                        }
                        cx.notify();
                    })
                    .ok();
                })
            }
            None => Task::ready(()),
        };
        Self {
            job,
            task,
            index: LineIndex::default(),
            status: FeedStatus::Live,
            _tail: tail,
        }
    }

    /// Fetches the whole log with the paged log endpoint and offers it as a file.
    pub fn download(&self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let logs = client.logs(self.job, self.task.clone());
        let name = format!("job-{}-{}.log", self.job, self.task.as_str());
        cx.spawn(async move |_, _| {
            let mut text = String::new();
            let mut query = metor_ci_types::api::LogQuery::default();
            loop {
                let Ok(page) = logs.read(&query).await else {
                    return;
                };
                for chunk in &page.chunks {
                    text.push_str(&chunk.data);
                }
                match page.next_after {
                    Some(after) if !page.chunks.is_empty() => query.after = Some(after),
                    _ => break,
                }
            }
            crate::platform::download(&name, &text);
        })
        .detach();
    }
}
