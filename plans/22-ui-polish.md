# Plan 22: Design system, responsive layout and page polish

A UI and design audit of the GUI after plan 20 (2026-12-06), done in Chrome at 1440, 1024, 768
and 500 px wide. Its findings:

- **Nothing works below about 900 px.** The sidebar never collapses, row content draws past its
  cards, the job title overlaps its state pill, tabs run off the edge, and narrow tables drop the
  Name column first.
- **One idea, many implementations.** About nine pill helpers, three tab styles, four ways to
  draw a state, and a different header on every page.
- **Orange means four things:** running, links, the primary or selected control, and the
  graph's focus ring.
- **Every list row is tinted by status**, so lists are mostly green stripes and failures don't
  stand out.
- **Status that misleads.** A succeeded job with an allowed failure shows "1 failed" and a red
  segment, its graph says 4/5 while its header says 5/5, a running job at 0/1 shows a full bar,
  and running jobs offer Re-run.
- **Rough pages:** a timeline axis that repeats its labels, a graph that doesn't fit itself, spec
  rows with no status, schema jargon in the Run dialog, a filter popover that covers its button,
  and a theme picker painted in 14 themes.

The audit's report and screenshots are in `.dev/ui-audit/` (not committed).

Decisions: D205 (plan shape), D206 (primitives in metor-gpui), D207 (colour roles), D208 (neutral
rows), D209 (pill variants), D210 (status glyphs), D211 (page header), D212 (tabs), D213 (minimum
width), D214 (sidebar), D215 (narrow tables), D216 (allowed failures), D217 (`allowed` count),
D218 (running progress), D219 (row text), D220 (typography), D221 (re-run), D222 (timeline axis),
D223 (spec rows), D224 (`last_run`), D225 (theme picker), D226 (Run dialog), D227 (filter
popover), D228 (project switcher), D229 (switch knob). Branch `ui-polish` off `job-outputs`.

## 1. Primitives in metor-gpui (D206, D229)

The shared pieces go in metor-gpui on a metor branch off main, used here through a `path`
dependency while building, then pushed and pinned by rev (as in plans 13 and 19):

- **`Theme::link`** (§2) and the theme files that set it.
- **`Pill`** with the four variants of §3, replacing every pill helper here.
- **`PageHeader`** (§5).
- **`selector` with equal segment padding**, so the job page's tabs stop crowding (§6).
- **`Table` column minimum widths and horizontal scrolling** (§8).
- **The switch knob (D229):** knob radius = track radius minus padding, which settles the
  nesting rule the panel's switch breaks. metor-panel picks it up with the rev.

## 2. Colour roles (D207)

The theme gains a **`link`** role: `text_primary`, underlined on hover. Runner names, the
Tests tab's `Log`, identity provider names and every other in-text link use it.

Orange (`control_active`, `state.active`) is left meaning **running, the primary action and
the selected control**. The family graph's focus ring becomes `text_secondary`, so a selected
succeeded job no longer looks like a running one.

## 3. Pills (D209)

One `Pill` with a closed set of variants:

| Variant | Used for | Look |
| --- | --- | --- |
| `State(tone)` | job, task, test, queue, runner and provider state | dot and label, tone border, dimmed tone fill |
| `Meta` | metadata, argument hashes, run context, file counts | neutral fill, no border, optional leading glyph |
| `Count(tone)` | warnings, test counts | tone text, no dot |
| `Toggle` | filter chips, multi-choice inputs | button-like; accent fill and a check mark when on |

It replaces `common::pill`, `tone_pill`, `args_pill`/`arg_pills`, `metadata::pill`/`MetaPill`,
`counts_pill`, `tests_pill`, access `status_pill`, queues `state_pill`, webhooks `verify_pill`
and `outcome_pill`, the warnings and Actions badges, and the runner's `online` pill.

## 4. Rows and status (D208, D210, D219)

- **Neutral rows (D208).** List rows on Home, Jobs, runner pages and spec pages use the normal
  card background and border. Only the status tile is coloured.
- **One glyph per density (D210).** List and table rows use the **icon tile**; page headers and
  the Tests table use the **State pill**; graph nodes and Gantt rows use a **bare dot**. Nothing
  shows two at once, so the runner row loses its `online` pill.
- **Useful text only (D219).** Rows drop the state word, since the glyph carries it. The task
  summary appears only when it adds something: `1 of 5 failed`, not `1 failed` on a one-task
  job. In the header, the test-count `Count` pill sits beside the State pill without a second
  red border.

## 5. Page header (D211)

`PageHeader` has one fixed layout on every page:

1. **Title row:** the breadcrumb or title, the State pill, and actions on the right.
   Destructive actions (Delete runner) are danger buttons. List pages keep Filter and
   List/Table here.
2. **Meta row** (optional): one wrapping line of compact fields, as D176 has it.
3. **Tabs row** (optional): §6.

Each row count has one height, and every page has a divider under the header. Access gets an
"Access" title and Runner pages a proper title row. At narrow widths the title shrinks with an
ellipsis before the pill moves, and actions fold into a `⋯` menu below 600 px (§7).

## 6. Tabs (D212)

D175 extends to every page: **Access** (Identity providers, Role bindings, Sessions) and
**Spec** (Runs, Program, Revisions) use the sliding switch instead of buttons, so an active tab
no longer looks like the primary action. Segments get equal padding (§1). When the tabs don't
fit, the strip scrolls sideways.

## 7. Responsive layout (D213, D214)

The GUI is fully usable down to **360 px**.

- **Sidebar (D214):** below 1100 px it collapses to the icon rail on its own. Below 700 px it
  hides behind a menu button in the header and opens as an overlay drawer that closes on
  navigation or `esc`. A manual collapse is remembered above those widths, as now.
- **Rows:** the flexible middle (name and pills) takes `min_w(0)` and ends with an ellipsis
  instead of a hard clip. The right cluster (time, chevron) stays pinned. Below 600 px the
  right cluster wraps under the title rather than overflowing the card.
- **Job page:** the header shrinks as in §5, the tabs scroll (§6), the family rail gets a label
  and tooltip ("Jobs in this run") and an icon distinct from the sidebar's chevron, and the log
  panel becomes a full-screen sheet with a back arrow that keeps search, settings, download and
  close.
- **Dialogs and popovers** fit the viewport at 360 px.

## 8. Narrow tables (D215)

Tables keep **every column at its minimum width and scroll sideways** when the page is
narrower. The Jobs, Tests, Runners and Specs tables set minimum widths per column. A table is
inset from the sidebar by the same page gutter as the list view. The Tests table's border ends
after its last row.

## 9. Allowed failures and progress (D216, D217, D218)

- **`TaskCounts.allowed` (D217):** a new count of tasks that failed or were cancelled with
  `allow_failure`, counted apart from `failed` and `cancelled`, so `total()` doesn't change.
  `#[serde(default)]`, so stored `Job.subtree` payloads (D178) still read; trees pick it up the
  next time a job in them is written. Golden fixtures and snapshots change deliberately.
- **Muted "allowed" tone (D216):** a dimmed failure colour, hatched in bars; text reads
  `1 failed (allowed)`. Allowed tasks count as done, so the header bar, the graph box and the
  rows all agree (5/5).
- **Running share (D218):** finished tasks fill solid, running tasks fill their share with a
  pulse (static when Motion is Reduced or Off), and pending tasks are empty track. A running
  job at 0/1 shows a pulsing bar, not a full one.

## 10. Actions (D221, D228)

- **Re-run only when terminal (D221):** active jobs show Cancel and no Re-run in the header,
  table rows, hover actions and row menus. Finished jobs show Re-run. Cancel joins the row menu
  for active jobs, as D181 lists.
- **Project switcher (D228):** on Runners, Access and Settings it keeps showing the last project
  instead of `...`.

## 11. Specs (D223, D224, D226)

- **`last_run` (D224):** a spec's derived data gains `last_run: Option<{ number, state,
  created_at }>`, updated by the server whenever a run of that spec is created or changes
  state, with a spec event so watches stay live. It's a wire change; fixtures and snapshots
  update deliberately.
- **Spec rows (D223):** the status tile of the last run, the name, the description when set, the
  last run's number and time, and a hover **Run…** button. Run rows on the spec page get the
  status tile and the progress bar, as on Home.
- **The Run dialog (D226):** each input shows its name and description, with no type words.
  - a single choice is a sliding switch;
  - a multi choice is a row of `Toggle` pills with check marks;
  - a boolean is the switch (D229);
  - an integer is a number field with steppers;
  - a string is a text field.

## 12. Page polish (D220, D222, D225, D227)

- **Typography (D220):** monospace stays everywhere, as in metor-panel. Prose (empty states,
  help text, dialog descriptions) uses `text_secondary`, a smaller size and a maximum line
  length. Backticked commands render as code spans through the Markdown element, or as a
  copyable block like Settings → New tokens.
- **Timeline (D222):** the domain fits the job's span, ticks are rounded offsets from its start
  (`+0.2s`, `+30s`, `+5m`), and the wall-clock start appears once in the corner.
- **Theme picker (D225):** a select showing the current theme with a four-colour swatch. The
  menu lists every theme with its swatch, and the theme previews while the pointer or arrow
  keys move through the menu.
- **Filter popover (D227):** it opens below its button with elevation. States are grouped
  **Active** (claimed, running, cancelling), **Waiting** (blocked, pending, waiting) and
  **Finished** (succeeded, failed, cancelled, skipped), each with a group toggle. It has Clear
  and a primary Apply, and the Filter button shows how many filters are on.

## 13. Milestones

| # | Scope |
|---|---|
| U1 | metor-gpui: `Theme::link`, `Pill`, `PageHeader`, `selector` padding, `Table` minimum widths and horizontal scroll, the switch knob (§1) |
| U2 | Colour roles, neutral rows, status glyphs, row text, and every pill helper moved to `Pill` (§2–§4) |
| U3 | `PageHeader` on every page, sliding-switch tabs, re-run and cancel, the project switcher (§5, §6, §10) |
| U4 | Responsive: sidebar rail and drawer, rows, job page, log sheet, tables, dialogs at 360 px (§7, §8) |
| U5 | `TaskCounts.allowed` through types, server, fixtures and client; the allowed tone; running share (§9) |
| U6 | `last_run` on specs, spec and run rows, the Run dialog (§11) |
| U7 | Typography, timeline axis, graph fit, theme picker, filter popover and the smaller fixes below (§12) |

Each milestone adds `TestAppContext` tests against `spawn_test_server` where behaviour changes
(re-run hidden on active jobs, `last_run` updating live, allowed counts, sidebar mode by width).
The user checks the look in a real browser at 1440, 1024, 768 and 360 px. Before merging, the
user pushes metor-gpui and the rev is bumped.

## Implementation notes

- **Choices made while planning** (small enough not to need a decision; say so if any should
  be one):
  - Breakpoints: 1100 px (rail), 700 px (drawer), 600 px (row wrap, header actions into `⋯`).
  - The filter popover's three state groups as listed in §12.
  - **No backfill of `allowed`** into stored subtrees: finished trees from before U5 keep
    showing allowed failures as failed until a job in the tree is written again.
  - The graph fits itself when it opens, when the window resizes and when the side panel opens
    or closes, unless the user has panned or zoomed since.
  - The Tests tab's summary bar uses the legend's order (passed, failed, skipped). The failing
    test's summary card goes away, since the table already lists it first.
  - Formatting helpers: durations as `1m 00s` / `72h` with no space; byte sizes as `64 GiB`
    (runner `memory` metadata); absolute times with their zone.
  - Empty pages hide the List/Table toggle.
  - Settings: the label column grows to fit ("Runners go stale after" on one line), Apply moves
    beside the Server URL field, and Identity providers get column headers.
  - The stale "Collapse sidebar" tooltip is dismissed when the sidebar collapses.
  - The runner page's metadata card loses its empty caret line and bottom padding, and its job
    rows lose the redundant runner column.

- **What was built (U1–U7).** metor-gpui, on branch `sphw/gpui-ui-polish`:
  - `Pill` / `PillKind` (`State`, `Meta`, `Count`, `Toggle`) replaces `MetaPill`, `arg_pill`
    and the per-page badges. `tone_pill` gives every state pill the shared id `pill-{label}`.
  - `PageHeader` has a 44 px title row, a leading slot (the drawer button), actions, a meta
    line and a scrolling tabs row.
  - `StateTone::Allowed` is the failure colour at half alpha. `Theme::link()` and
    `focus_ring()` are new roles.
  - `ProgressBar` draws allowed segments as a dimmed, slashed fill, and active segments pulse
    unless motion is reduced.
  - `Switch::fit()` sizes each position to its label. The knob nests inside the track (D229).
  - `Table` honours column minimum widths and scrolls sideways (D215).
  - `Modal` cards are capped at the viewport width minus 32 px.
  - `Gantt::set_elapsed` draws the ruler as offsets from the first start (`+30s`, `+5m 30s`),
    with "from HH:MM:SS" in the gutter corner.
  - The graph refits when its size changes, until the user pans or zooms (`moved`).
- **Allowed failures (U5).** `TaskCounts.allowed` is `#[serde(default)]` and always
  serialized, so every fixture and CLI snapshot with task counts gained `"allowed": 0`. The
  server's subtree and descendant SQL count a failed or cancelled task with `allow_failure` as
  `allowed`. `total()` is unchanged and `finished()` includes `allowed`.
- **`last_run` (U6).** It is a server-owned field in the spec's payload, not a derived column.
  `Tx` notes each spec whose run's jobs it writes, and at commit, after the subtree roll-up,
  `refresh_last_runs` recomputes the spec's newest run and its state, and writes the spec only
  if that changed. A spec watch therefore sees runs start and finish. `model::spec::update`
  keeps the stored value, so a PUT can't set it.
  - A run's state is the most urgent of its jobs' states (`LastRun::state_of`). An allowed
    failure counts as succeeded.
  - It is omitted until the first run (`skip_serializing_if`). `objects/spec.json` pins it.
- **Spec pages.** Run rows on a spec's page watch their jobs with the `ids` filter, so a spec
  page shows at most `MAX_FILTER_IDS` jobs' worth of run tiles and bars. The page reloads its
  runs when `spec.last_run` moves past the newest it has. The specs list gets its hover
  "Run…" through a new `Item.hover` (`HoverAction`), rendered as a button on rows without a
  link target.
- **Layout.** `Layout` is a global the root sets on every frame from the viewport, holding the
  sidebar mode, `narrow` and `drawer_open`. Pages read it rather than measuring. Below 700 px
  the job page's log panel becomes a full-screen sheet whose close button is its back action.
- **Deviations from the plan:**
  - Header actions wrap onto the next line at narrow widths instead of folding into a `⋯`
    menu.
  - The Tests tab keeps its failure cards, because the table can't show failure messages or
    output yet.
  - The theme picker previews on hover but not with the arrow keys.
- **Not done, left for later:**
  - the duration (`1m 00s`) and byte-size (`64 GiB`) formatting helpers
  - dismissing the stale "Collapse sidebar" tooltip
  - the runner metadata card's padding
  - column headers on Identity providers
- **Tests:**
  - server: `db_allowed_failures_are_counted_apart` and `db_specs_carry_their_last_run`
  - GUI (`TestAppContext`): `the_specs_list_follows_each_specs_last_run`
  - unit: `only_finished_targets_offer_a_rerun`, `the_sidebar_steps_down_as_the_window_narrows`
  - metor-gpui unit: allowed-failure progress, fitted switch positions, ruler offsets
- **Review fixes (D230–D233).** After the first look in a browser:
  - The drawer slides in from the left over a darkening scrim, on the sidebar's
    `SECTION_SLIDE` fade, and slides back out on close. Motion off shows it at once.
  - Annotation cards lose their thick left stripe and keep the accent border and dimmed fill.
  - No third grey (D230). `Pill`'s Meta kind and the jobs filter chips use the control look;
    Count pills take their colour's border around a dimmed fill. Inline Markdown code is
    drawn on rounded, bordered boxes by a new `SelectableText::with_boxes`, padded by a
    no-break space each side, which a copy keeps. Code inside a paragraph with links can't be
    boxed, because linked text isn't a `SelectableText`, so it keeps a flat control-colour
    fill. `pill_bg` stays in the theme for metor-panel.
  - The progress bar is an 8 px track with rounded ends (D231, made borderless by D250).
  - The tests pill is a state pill, worded failures first: "tests: 1 failed · 1 passed" (D232).
    `counts_label` puts failures first everywhere, the Tests tab included.
  - The metadata section (D233) drops its "Metadata" heading and the separate "args" row. Git
    and GitHub entries form one line of pills, and their provenance moves into the tooltip.
    Arguments, then status, link and plain entries, form one property list with a 120 px label
    column, capitalized labels, and values truncated to one line. Inherited entries end in a
    muted "from …" column.
- **Second review pass.**
  - **Toasts.** metor-gpui's new `Toasts` global stacks notices in the window's bottom-right
    corner, above the page. Failures stay until dismissed, and anything else leaves after 5 s;
    at most four show, a new one dropping the oldest. They fade and rise in unless motion is
    off. Every action error (cancel, re-run, download, row-menu actions) now goes there. The
    per-page error banners and `RowMenu`'s floating banner, which covered the page header, are
    gone. Form errors on the login and project pages stay inline beside their forms, and the
    connection banner ("Reconnecting…") stays a banner, since it is the page's state rather
    than an action's outcome.
  - **Re-run bug.** Re-running a job that isn't from a spec created the copy on the global
    jobs route, which needs a project and answered "this route needs a project". It now
    creates it in the job's own project (`a_rerun_from_the_jobs_list_lands_in_the_jobs_project`).
  - **Code boxes on centered or wrapped text.** `TextLayout::position_for_index` ignores text
    alignment and places the character starting a wrapped row at the end of the row before.
    `SelectableText` places characters itself from the wrap boundaries and adds each row's
    alignment shift, for boxes and for the selection highlight.
  - **Theme menu.** The saved theme's row is filled like a selected row instead of carrying a
    check mark, and long names truncate before the swatch.
