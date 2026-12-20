//! The Tests tab (plan 20 §9): the totals of the subject's test reports as a bar, the failed
//! and errored cases first, each expanding to its message and output, then a searchable,
//! sortable table of every case.
//!
//! Cases come from each report's blob, fetched through a download link the first time the tab
//! needs them (D186). A ready report never changes, so they are kept for the page's life.

use std::rc::Rc;

use gpui::{AnyElement, Context, IntoElement, Pixels, Window, div, prelude::*, px};
use metor_ci_types::artifact::{ArtifactKind, BlobState};
use metor_ci_types::test_report::{TestCase, TestStatus};
use metor_ci_types::{Artifact, JobId, Object, TaskKey};
use metor_gpui::{
    CONTROL_RADIUS, Column, ColumnSort, Icon, ProgressBar, SelectableText, StateTone, Table,
    TableDelegate, theme,
};

use crate::route::{JobRoute, JobTab, Route};
use crate::session::{Session, session};
use crate::views::common::{TEXT, error_message, format_duration, message, muted, tone_pill};
use crate::views::job::JobPage;
use crate::views::job::header::job_label;
use crate::views::job::outputs::{Cases, counts_label, total_counts};

/// The most failed cases listed above the table; the table has the rest.
const MAX_FAILURES: usize = 100;

/// A status's tone and label.
fn status_tone(s: TestStatus) -> (StateTone, &'static str) {
    match s {
        TestStatus::Passed => (StateTone::Success, "passed"),
        TestStatus::Failed => (StateTone::Failure, "failed"),
        TestStatus::Errored => (StateTone::Failure, "errored"),
        TestStatus::Skipped => (StateTone::Skipped, "skipped"),
    }
}

/// Failures first, then passes, then skips.
fn severity(s: TestStatus) -> u8 {
    match s {
        TestStatus::Failed => 0,
        TestStatus::Errored => 1,
        TestStatus::Passed => 2,
        TestStatus::Skipped => 3,
    }
}

fn case_duration(ms: Option<u64>) -> String {
    ms.map_or_else(
        || "—".to_string(),
        |ms| format_duration(chrono::TimeDelta::milliseconds(ms as i64)),
    )
}

/// One case in the table, with where it came from.
#[derive(Clone, Debug)]
pub struct CaseRow {
    pub case: TestCase,
    /// `#12 web › test`, when the subject's cases span jobs; else the task.
    pub source: String,
}

/// The [`TableDelegate`] of the Tests tab's table.
#[derive(Default)]
pub struct CaseRows {
    rows: Vec<CaseRow>,
    sort: Option<(usize, ColumnSort)>,
}

impl CaseRows {
    /// Replaces the rows, keeping the chosen sort.
    pub fn set_rows(&mut self, rows: Vec<CaseRow>) {
        self.rows = rows;
        self.apply_sort();
    }

    /// The rows in table order.
    pub fn rows(&self) -> &[CaseRow] {
        &self.rows
    }

    fn apply_sort(&mut self) {
        let (col, dir) = self.sort.unwrap_or((0, ColumnSort::Default));
        self.rows.sort_by(|a, b| {
            let (a, b) = (&a.case, &b.case);
            let ord = match (col, dir) {
                (_, ColumnSort::Default) | (0, _) => severity(a.status)
                    .cmp(&severity(b.status))
                    .then_with(|| (&a.suite, &a.name).cmp(&(&b.suite, &b.name))),
                (2, _) => (&a.suite, &a.name).cmp(&(&b.suite, &b.name)),
                (3, _) => a.duration_ms.cmp(&b.duration_ms),
                _ => a.name.cmp(&b.name),
            };
            if dir == ColumnSort::Descending {
                ord.reverse()
            } else {
                ord
            }
        });
    }
}

impl TableDelegate for CaseRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("Status", 90.0).sortable(),
            Column::new("Name", 360.0)
                .sortable()
                .flex()
                .min_width(220.0),
            Column::new("Suite", 220.0).sortable(),
            Column::new("Duration", 90.0).sortable(),
            Column::new("From", 180.0),
        ]
    }

    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row_height(&self) -> Pixels {
        px(30.0)
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let row = &self.rows[row_ix];
        let cell = div()
            .h_full()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden();
        match col_ix {
            0 => {
                let (tone, label) = status_tone(row.case.status);
                cell.child(tone_pill(tone, label, cx)).into_any_element()
            }
            1 => cell
                .text_color(theme(cx).text_primary)
                .child(SelectableText::new(
                    ("case-name", row_ix),
                    row.case.name.clone(),
                ))
                .into_any_element(),
            2 => cell
                .text_color(muted(cx))
                .child(row.case.suite.clone())
                .into_any_element(),
            3 => cell
                .text_color(muted(cx))
                .child(case_duration(row.case.duration_ms))
                .into_any_element(),
            _ => cell
                .text_color(muted(cx))
                .child(row.source.clone())
                .into_any_element(),
        }
    }

    fn row_tint(&self, row_ix: usize, cx: &gpui::App) -> Option<gpui::Hsla> {
        matches!(
            self.rows[row_ix].case.status,
            TestStatus::Failed | TestStatus::Errored
        )
        .then(|| metor_gpui::Theme::dim(theme(cx).state_color(StateTone::Failure), 0.08))
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        self.sort = Some((col_ix, sort));
        self.apply_sort();
        cx.notify();
    }
}

impl JobPage {
    /// Starts fetching the cases of `reports` that aren't fetched yet.
    fn load_cases(&mut self, reports: &[Object<Artifact>], cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        for report in reports {
            let ready = report.spec.blob().is_some_and(BlobState::is_ready);
            if !ready || self.cases.contains_key(&report.id) {
                continue;
            }
            let id = report.id;
            self.cases.insert(id, Cases::Loading);
            let client = client.clone();
            cx.spawn(async move |this, cx| {
                let fetched = async {
                    let resp = client.artifacts().download(id).await?;
                    let bytes = resp.bytes().await.map_err(metor_ci_client::Error::from)?;
                    Ok::<_, metor_ci_client::Error>(serde_json::from_slice::<Vec<TestCase>>(
                        &bytes,
                    )?)
                }
                .await;
                this.update(cx, |this, cx| {
                    let cases = match fetched {
                        Ok(cases) => Cases::Loaded(Rc::new(cases)),
                        Err(e) => {
                            if Session::expire(&e, cx) {
                                return;
                            }
                            Cases::Failed(e.to_string().into())
                        }
                    };
                    this.cases.insert(id, cases);
                    this.case_rows_key = None;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Where a report's cases came from, for the table and the failures.
    fn case_source(&self, job: JobId, task: Option<&TaskKey>, cx: &gpui::App) -> String {
        let task = task.map_or("job", |t| t.as_str());
        if !self.outputs_span_jobs() {
            return task.to_string();
        }
        let label = self
            .family
            .read(cx)
            .job(job)
            .map_or_else(|| format!("#{job}"), job_label);
        format!("{label} › {task}")
    }

    /// The route to the log of the task that produced a report, in the side panel of the Tests
    /// tab.
    fn case_log_route(&self, job: JobId, task: &TaskKey) -> Route {
        let route = match self.route() {
            Some(r) if r.id == job => r.clone(),
            _ => JobRoute::new(job),
        };
        Route::Job(route.with_tab(JobTab::Tests).with_open(Some(task.clone())))
    }

    pub(super) fn render_tests(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mut page = div()
            .id("tests")
            .size_full()
            .flex()
            .flex_col()
            .p(px(16.0))
            .gap(px(10.0));
        if let Some(toggle) = self.children_toggle(cx) {
            page = page.child(div().flex().flex_row().child(toggle));
        }
        if let Some(note) = self.outputs_status(cx) {
            return page.child(note);
        }
        let reports: Vec<Object<Artifact>> = self
            .shown_outputs(cx)
            .into_iter()
            .filter(|a| matches!(a.spec.kind, ArtifactKind::TestReport { .. }))
            .collect();
        let Some(total) = total_counts(&reports) else {
            return page.child(message(
                "No test reports. Configure `junit` patterns on a task, or upload JUnit XML with \
                 `metor-ci artifact upload --junit`.",
                cx,
            ));
        };
        self.load_cases(&reports, cx);

        // The totals, in the legend's order: passed, failed, skipped.
        let bar = ProgressBar::new(vec![
            (StateTone::Success, total.passed),
            (StateTone::Failure, total.failed + total.errored),
            (StateTone::Skipped, total.skipped),
        ]);
        page = page.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(bar.render(240.0, &theme))
                .child(
                    div()
                        .text_color(theme.text_primary)
                        .child(counts_label(&total)),
                )
                .children(
                    total
                        .duration_ms
                        .map(|ms| div().text_color(muted(cx)).child(case_duration(Some(ms)))),
                ),
        );

        // What couldn't be read.
        let mut problems = Vec::new();
        let mut rows = Vec::new();
        let mut failures = Vec::new();
        for r in &reports {
            let source = self.case_source(r.spec.job, r.spec.task.as_ref(), cx);
            match (r.spec.blob(), self.cases.get(&r.id)) {
                (Some(BlobState::Expired { .. }), _) => {
                    problems.push(format!(
                        "{}: expired (test cases are no longer available)",
                        r.spec.name()
                    ));
                }
                (_, Some(Cases::Failed(e))) => {
                    problems.push(format!(
                        "{}: failed to load test cases: {e}",
                        r.spec.name()
                    ));
                }
                (_, Some(Cases::Loaded(cases))) => {
                    for (ix, case) in cases.iter().enumerate() {
                        if matches!(case.status, TestStatus::Failed | TestStatus::Errored) {
                            failures.push((r.clone(), ix, case.clone()));
                        }
                        rows.push(CaseRow {
                            case: case.clone(),
                            source: source.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        let loading = reports
            .iter()
            .any(|r| matches!(self.cases.get(&r.id), Some(Cases::Loading)));
        page = page
            .children(
                problems
                    .into_iter()
                    .map(|p| error_message(p, cx).p(px(0.0)).justify_start()),
            )
            .when(loading, |page| {
                page.child(message("Loading test cases", cx))
            });

        // Failures first.
        let shown_failures = failures.len().min(MAX_FAILURES);
        let more = failures.len() - shown_failures;
        for (fx, (report, ix, case)) in failures.into_iter().take(MAX_FAILURES).enumerate() {
            let key = (report.id, ix);
            let open = self.expanded_cases.contains(&key);
            let (tone, label) = status_tone(case.status);
            let log = report
                .spec
                .task
                .as_ref()
                .map(|t| self.case_log_route(report.spec.job, t));
            let source = self.case_source(report.spec.job, report.spec.task.as_ref(), cx);
            let row =
                div()
                    .id(("failure", fx))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(if open {
                        theme.selection_bg
                    } else {
                        theme.bg_primary
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .child(
                        if open {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        }
                        .svg(12.0, theme.text_secondary),
                    )
                    .child(tone_pill(tone, label, cx))
                    .child(
                        div()
                            .min_w_0()
                            .text_color(theme.text_primary)
                            .child(case.name.clone()),
                    )
                    .child(div().text_color(muted(cx)).child(case.suite.clone()))
                    .child(div().flex_1())
                    .child(div().text_color(muted(cx)).child(source))
                    .children(log.map(|route| {
                        crate::views::common::link(("failure-log", fx), "Log", route, cx)
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_cases.remove(&key) {
                            this.expanded_cases.insert(key);
                        }
                        cx.notify();
                    }));
            page = page.child(row);
            if open {
                let text = [case.message.clone(), case.output.clone()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("\n\n");
                page = page.child(
                    div()
                        .flex_none()
                        .max_h(px(320.0))
                        .overflow_hidden()
                        .p(px(10.0))
                        .rounded(px(CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.border_primary)
                        .bg(theme.bg_secondary)
                        .font_family(metor_gpui::BUNDLED_FAMILY)
                        .text_size(px(TEXT))
                        .text_color(theme.text_secondary)
                        .child(SelectableText::new(
                            ("failure-output", fx),
                            if text.is_empty() {
                                "No failure message or output.".to_string()
                            } else {
                                text
                            },
                        )),
                );
            }
        }
        if more > 0 {
            page = page.child(
                div()
                    .text_color(muted(cx))
                    .child(format!("{more} more failures shown in the table below.")),
            );
        }

        // Every case, searchable.
        let search = self.case_search.read(cx).text().to_lowercase();
        if !search.is_empty() {
            rows.retain(|r| {
                r.case.name.to_lowercase().contains(&search)
                    || r.case.suite.to_lowercase().contains(&search)
                    || r.case
                        .classname
                        .as_ref()
                        .is_some_and(|c| c.to_lowercase().contains(&search))
            });
        }
        let key = format!(
            "{search}\u{0}{}\u{0}{}",
            rows.len(),
            reports
                .iter()
                .map(|r| r.id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        if self.case_rows_key.as_ref() != Some(&key) {
            self.case_rows_key = Some(key);
            self.case_table.update(cx, |t, cx| {
                t.delegate_mut().set_rows(rows);
                cx.notify();
            });
        }
        page.child(div().w(px(320.0)).child(self.case_search.clone()))
            .child(
                div()
                    .flex_1()
                    .min_h(px(240.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .overflow_hidden()
                    .child(self.case_table.clone()),
            )
    }
}
