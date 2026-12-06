# Plan 19: Job page, rows and runs

A pass over the GUI after plans 13–16, from a backlog of rough edges found by using it:

- the family graph changes which log you see but not which job the page is about, and switching
  jobs rebuilds the page;
- the job page has no overview of the jobs around it, its tabs don't match the rest of the GUI,
  and its header puts the title after the state;
- logs clip long lines, and their scrollbar can't be dragged;
- rows list every argument, can't be re-run or cancelled, and don't show how far a run has got;
- a spec run can't be cancelled;
- each page draws metadata its own way.

Decisions: D172 (plan split), D173 (selection is the subject), D174 (job list), D175 (tabs),
D176 (header), D177 (row arguments), D178 (progress rollup), D179 (run cancel), D180 (metadata
card), D181 (row menus). Branch `gui-polish`. Job outputs (artifacts, test results, annotations
and actions) are plan 20.

## 1. The selected job is the subject (D173)

The job page shows one job at a time, its **subject**, inside a family that stays loaded.

- **Clicking a task** in any box of the family graph makes that task's job the subject and opens
  the task's log in the side panel. **Clicking a job's header** makes it the subject and closes
  the panel.
- **Switching subject doesn't rebuild the page.** `JobPage` keeps its `FamilyGraph` (pan, zoom,
  collapse toggles), the job list (§2) and the panel width. The header, Tasks and Timeline
  rebuild for the new subject from the family's live store, so they don't wait on a fetch.
- **The URL follows** the subject with `History::Push`, so back returns to the previous job.
  `app.rs` routes a change of job within the same family to `JobPage::show` instead of opening a
  new page. A job outside the family, such as one reached from a link, still opens a new page.
- A family never crosses projects (D162), so switching subject never changes the project in
  the URL.
- **Expansion (D124)** is recomputed only when the page opens, so selecting a job doesn't
  collapse the boxes the user opened.

## 2. The job list (D174)

A left column on the job page, on every tab, listing the same jobs as the family graph.

- **Rows:** the root first, children indented under their parent, then upstream and downstream
  dependencies in their own groups. Each row has the state icon, `#id name`, duration and a thin
  progress bar of its subtree's tasks, computed in the browser from the family (§6).
- **Selection:** the subject is highlighted, and clicking a row makes it the subject (§1).
  `[` and `]` move up and down the list, alongside `j`/`k` for tasks.
- **Size:** resizable like the side panel and collapsible to nothing with a toggle in the tab
  bar. Its width and whether it's collapsed go in `Settings`.
- **Large families:** the family endpoint already caps and reports truncation (D122). The list
  says "N more not loaded" at the end, as the graph does.
- The Tasks tab on the right keeps its expanding rows (D125's style) for the subject's tasks.

## 3. Tabs (D175)

The job page's hand-drawn tab bar is replaced by `views::common::selector` (`Switch::choice`), as
on the run page: Graph | Tasks | Timeline, with the job list toggle beside it. Plan 20 adds
Artifacts and Tests.

## 4. Header (D176)

```
release #3 › #42 build   [running]                  [Cancel] [Re-run] [Re-run with latest]
runner gpu-box-1 · 4m 12s · started 10:42 (3 min ago) · manual by alice · ▰▰▰▱ 31/40
```

- **Line 1:** a breadcrumb ending in the title. The run (`release #3`, linked to the run page)
  when the job came from one, then each ancestor (`#40 pipeline`, linked), then `#42 build`
  in primary text. The state pill follows, then a live note where the state alone doesn't say
  why, then the actions on the right.
- **Notes:** counted and live. "Waiting on 3 child jobs", "A task failed; waiting on 3 child
  jobs", "Child job #51 failed". The counts come from the family.
- **Line 2:** one wrapping row of compact fields: runner, duration, started (finished when
  terminal), trigger, created by, queue, and for root jobs the progress bar (§6). Absolute times
  show on hover.
- **Gone from the header:** parent, children and depends-on, which the job list and the graph
  show, and allow-failure, which moves to a pill after the state when it's set. The child count
  request (`count_children`) goes away.
- The run page's header gets the same layout: `release #3` with its state, then revision,
  trigger, started by, created and progress.

## 5. Logs

- **Horizontal scrolling:** when wrap is off, the log scrolls sideways as a whole, gutter pinned.
  The list measures the widest line seen so far for the content width.
- **Scrollbars:** metor-gpui's `Scrollbar` is indicator-only today. It gains a draggable thumb
  and track clicks (`Scrollbar::on_scroll(f)`), and the log shows a vertical one always and a
  horizontal one when wrap is off. Other users of `Scrollbar` keep the indicator behavior until
  they opt in.
- **Deep links (D70 extended):** `/jobs/{id}/{tab}/tasks/{key}#L{n}` works on every tab. On Tasks
  it expands the row, as today; on Graph and Timeline it opens the side panel. Since the panel
  always shows the subject's task (§1), the job id in the path is enough. Clicking a line number
  in either view replaces the URL, and the panel gets the same "copy link" action as the inline
  log.

## 6. Progress (D178)

- **Root jobs store their subtree's task counts.** When a task changes state, the transaction
  that writes it also updates the root of that job's tree, so a root job's version and event
  follow every task in its tree. Roots and depth are known from `parent`, walked as D116's
  waiting propagation walks it.
- **Wire:** `Job` gains `subtree: Option<TaskCounts>`, a server-owned payload field set on root
  jobs, like a queue's `active`. The server copies the stored value over whatever a PUT sends.
  (The plan first had a column read into `derived`; since `derived` is recomputed from the
  payload on every read and delivery, the payload field was chosen instead, and D36 stands.)
  Fixtures change.
- **Cost:** one extra row write per task transition, and a 409 and retry for a root job's own
  runner when a child's task lands between its read and its PUT, as metadata merges already
  cause.
- **Runs** sum their root jobs' counts in the browser. **Non-root jobs** on the job page sum
  their subtree from the family store.
- **Display:** a segmented bar (passed, failed, running, pending, skipped in the state colors)
  with `31/40` beside it, in run and root job rows, the job and run headers, and job list rows.
  It's a new `ProgressBar` in metor-gpui.

## 7. Rows show metadata, not arguments (D177)

- List rows (Home, jobs, run page, spec page) stop showing argument pills. They show metadata
  pills, as plan 16 added, then one **arguments pill**: a short hash of the canonical JSON of the
  args (`args 3f9a1c`). Hovering it shows the full arguments as a tooltip of key/value pairs.
- The run page shows the arguments in full, as today.
- Specs that want an argument visible in rows put it in metadata with `run(metadata=)`.
  `docs/starlark.md` says so.

## 8. Cancelling a run (D179)

- **`POST /job_specs/{ref}/runs/{n}/cancel`**, mounted flat (by spec id) and under
  `/projects/{p}` (by name) like `rerun` (plan 17), cancels every non-terminal job of the run,
  children that joined it included (D169), in one transaction: `cancelled` for unclaimed jobs, `cancelling` for claimed and running ones (D51),
  with D118's cascade to their subtrees. Jobs already terminal are left alone. It answers with
  the number of jobs it cancelled.
- **Rights:** `cancel` on jobs, or the token of a job in the run, which follows D31's rule that a
  job token may cancel its own job.
- **Client and CLI:** `Api<JobSpec>::cancel_run`, reached by name through `Client::project(p)`,
  and `metor-ci spec cancel NAME N` (which takes `project/name` like the other `spec` commands).
- **GUI:** a Cancel button on the run page header, with the confirmation modal the job page uses,
  and Cancel in a run's row menu (§10).

## 9. Metadata card (D180)

One `MetadataCard` in `views/metadata.rs`, used by the spec, run, job and task views in place of
the per-page `section` calls.

- **Entries:** the object's own, then those it inherits: a task's from its job, a job's from its
  run, a run's from its spec. An inherited entry carries a muted source tag ("from run", "from
  spec"). A key set closer to the object hides the inherited one.
- **Order:** well-known keys (git, GitHub), then typed values (links, status values), each in
  its rich form, then plain key/value pairs, sorted by key.
- **Copy:** clicking a value copies its raw text, and shows the existing copied tooltip.
- On the job page, the card sits under the header and collapses to one row of pills when the
  window is short. In a task's expanded row it replaces the current list of task entries.

## 10. Row menus (D181)

A right-click menu and a hover `⋯` button on every row that stands for a job or run: Home, the
jobs list, the run page's Jobs tab, the spec page's runs, the new job list, and the family graph's
box headers. Both open the same menu, built by one function per kind of row in `views/menus.rs`.

| Item | Jobs | Runs |
|---|---|---|
| Open | the job page | the run page |
| Re-run | D76's copy, or the run's replay for a job from a run | replay (D135) |
| Re-run with latest | for a job from a run | re-evaluate (D135) |
| Cancel | D51/D118, confirmed | §8, confirmed |
| Copy link | the job's URL | the run's URL |
| Copy id | `42` | `release #3` |

- Items that don't apply to the row's state are left out, not greyed: no Cancel on a finished
  job.
- **Re-run on hover:** Home and jobs list rows also show a Re-run icon button on hover beside
  `⋯`, so the common case is one click. A re-run from a row stays on the current page and shows
  a banner linking to the new job or run.
- The jobs table keeps its filter suggestions on right-click, under the new items after a
  separator.

## 11. Milestones

| # | Scope |
|---|---|
| G1 | Header and tabs (D175, D176) on the job and run pages; metadata card (D180) |
| G2 | Subject switching without a rebuild (D173), the job list (D174), deep links on every tab |
| G3 | Logs: horizontal scroll and draggable scrollbars (metor-gpui `Scrollbar`) |
| G4 | Run cancel endpoint, client, CLI and button (D179) |
| G5 | Progress rollup on root jobs (D178): storage, derived, fixtures, `ProgressBar`, display |
| G6 | Row menus and hover actions (D181), argument hash pills (D177) |
| G7 | After review: one page for runs and jobs (D192), the jump-to-bottom arrow on every log, the running task opening on Tasks |

Before merging, the user pushes metor-gpui and the rev is bumped, as in plan 13.

## Implementation notes

- **Choices made while planning:** the deep-link scheme in §5 (the subject's id plus the
  task in the path on every tab), horizontal scrolling and draggable scrollbars for logs, `[`/`]`
  to move through the job list, the job list's grouping, the argument hash format, and keeping
  the jobs table's filter suggestions under the row menu.
- **G1–G2 (header, tabs, metadata card, subject switching, job list, deep links):**
  - `JobPage` creates its `FamilyGraph` when it opens rather than on the Graph tab, since the
    header (breadcrumb, counted notes) and the job list need the family on every tab. The
    `count_children` request is gone.
  - `app.rs` reuses the page for any loaded family member (`JobPage::holds`). A subject switch
    opens the new job's own store; until it loads, the family's copy stands in.
  - The side panel follows the route: a graph or Gantt click navigates to
    `/jobs/{id}/{tab}/tasks/{key}`, and closing the panel or pressing Escape navigates without
    the task. Switching tabs keeps the open task, so a panel log reopens inline on Tasks.
  - Selecting a job expands its box in the graph; clicking a box header closes the panel.
  - On the run page, a task click opens the job page's Graph with the task in the panel, rather
    than the Tasks tab.
  - `Family` gained `places` (job list order), `ancestors`, `children` and `subtree_counts`, and
    `TaskCounts` gained `total`, `finished`, `AddAssign` and `Sum`.
  - The job list shows `finished/total` text for each subtree until G5 adds `ProgressBar`.
  - The job page fetches the subject's run once, for the card's "from run" entries; run merges
    aren't followed live there.
  - **Metadata card:** plain values and pills without a link copy on click, with a "Click to
    copy" tooltip (there was no copied tooltip to reuse). A task shows its card in its expanded
    row only when it has metadata of its own. Collapsing the card on short windows is not done.
- **G4 (run cancel):**
  - `children::cancel_many` cancels a set of jobs and their subtrees in one pass. Every job,
    descendants included, is locked up front in ascending order, since cancelling the run's jobs
    one at a time made a parent's cascade lock its children before the loop came back to a
    lower id. `cancel_subtree` now uses the same code.
  - The run's waiting queue entries are removed too (`entries` in the answer), so they can't pop
    after the cancel. `RunCancelled.jobs` counts every job of the run it changed, children that
    joined the run included.
  - A runner's own token is refused (403); it may update jobs it owns but not cancel runs.
  - The run page shows Cancel while any of its jobs is unfinished. The CLI prints
    `⊘ release #1: 3 jobs, 1 queue entry`.
- **G3 (logs):**
  - metor-gpui's `Scrollbar` gained `on_event`, reporting `DragStarted`, `Scrolled(offset)` and
    `DragEnded`. The drag listens window-wide, so it follows the pointer off the bar. Pressing
    the track centers the thumb there. Without `on_event` it is the indicator it was.
  - The log's vertical bar drives the `ListState` through its scrollbar hooks, which keep the
    content height fixed during a drag and resume tail following when dragged to the end.
  - Sideways scrolling is the log view's own offset: each line's text shifts left inside a
    clipped cell, so the gutter and timestamps stay put. The widest line rendered so far, times
    the font's `m` advance, sets how far it goes. Wheels scroll sideways with their horizontal
    motion, or vertical motion with shift held. Turning wrap on resets it.
- **G5 (progress):**
  - `Tx` keeps the counts. A root job's own insert or update counts its tasks from the new
    payload plus its descendants' from the database, so the object it answers with is current
    and a runner's next PUT doesn't conflict. A write to any other job (a delete records the
    parent) marks it, and at commit the roots above marked jobs are recounted and rewritten
    only if their counts moved.
  - Roots are locked out of order at commit, after their descendants. Two writers on one tree
    queue on the root, and a deadlock with a cascade is retried by `with_retry`.
  - Tests that kept a root object across creating its children now re-read it, and the test
    finishing a parent and child together retries on 409, as the runner does (it re-applies
    to the current object in the 409 body, up to 20 times in a row).
  - `ProgressBar` (metor-gpui) is data with a `render`, like `MetaPill`; `ListRow.progress`
    draws it with `finished/total` before the meta. Root job rows and Home's run rows show it,
    as do the job and run headers and the job list.
  - Four runner tests (`executor::local` and `db_e2e_cancel_running_job`) fail on macOS
    because they read `/proc`; they fail the same way without this change.
- **G6 (row menus, argument pills):**
  - One menu for the whole app: `views/menus.rs` holds the open menu, the cancel confirmation
    and the last error in a global, and the root view draws them. Rows only call
    `menus::open(target, position)`, and `menus::items` builds the entries, so the jobs table's
    filter menu reuses them above its suggestions.
  - metor-gpui's `ListDelegate` gained `menu` (right-click) and `actions` (hover buttons before
    the chevron), and `GraphView` a `GroupMenu` event for a right-clicked box header.
  - Rows with menus: Home (jobs and runs), the jobs list and table, the run page's Jobs tab,
    the spec page's runs (with a `⋯` button), the job page's job list and the graph's box
    headers. List rows show Re-run and `⋯` on hover.
  - Re-runs from a row stay on the page; the new job or run appears in the live lists, and a
    failure shows in a banner at the top of the window. The page buttons still open the new
    job (`actions::rerun` and `rerun_spec` take an `open` flag).
  - The spec page's run rows don't load their jobs, so their menus always offer Cancel; the
    server cancels whatever is still unfinished.
  - Copy link uses the target's own project, falling back to the page's.
  - The arguments pill is `args` plus six hex digits of FNV-1a over the arguments' JSON with
    keys sorted; hovering lists them. Home and the spec page's run rows show it after the
    metadata pills, and `ListRow.args` is no longer used.
- **G7 (after the user's review):**
  - `JobPage` has a `Subject`, a job route or the run. `/runs/{spec}/{n}` opens it with the
    run as subject (`JobPage::for_run`), and the router switches subjects in place while the
    page holds the job or run (`holds`, `holds_run`). `views/specs/run.rs` is gone; the run's
    header and Jobs tab live in `views/job/run.rs`.
  - `FamilyGraph` starts empty and `load`s `Members::Job(id)` or `Members::Run(ref)`. A job
    page decides once its first job loads: its spec run if it has one, else its family. A
    run's family is every job with that `spec_run` (children inherit it), and `Family.run`
    makes `places` list every top-level job in the tree, one level under the run's row.
  - A run holds only its own jobs, so upstream jobs from other runs and dependents outside the
    run don't appear there; a job outside a run still holds its full family.
  - The run is fetched once and again whenever the sum of its jobs' versions changes, which
    catches metadata merges (plan 16 §8). The job header's run metadata comes from it only
    when the job belongs to that run.
  - Run tabs (Graph, Jobs) aren't in the URL. A click on a task in the run's graph makes its
    job the subject with the log in the side panel, as on a job.
  - `[`/`]` step through the job list including the run's row.
  - The log's jump button is a round chevron that appears whenever the view is above its
    last line, live or not, and counts new lines while live.
  - Arriving on the Tasks tab with no task open (from another tab, another subject or a
    fresh page) opens the running task, or the first one to start if none is running yet.
    Closing a log doesn't reopen it. The failed-task auto-open on finish is unchanged.
- **Pruned item watches:** a store for one object watches from the object's version, the seq
  of its last event. Once that event is pruned (after `event_retention`), the server answers
  `resync_required`, and relisting returned the same version, so the job page showed
  "Reconnecting" for good on any job idle for an hour. Straight after its list, with no drop
  and no event seen, the store now resumes from the watermark: every event for the object
  after the list comes after it. The CLI's `job follow` and `watch` and the client's queue wait
  watch the same way and still have the problem.
- **Job list as side tabs (after the user's review):**
  - Rows are metor-gpui `side_tab`s, as in the sidebar: rounded on hover, the subject drawn
    as the active tab. `SideTab` gained `lead` (the state badge) and `indent` (nesting).
  - The list sits below the header and tabs, beside the tab content as the log panel does.
    It collapses to a rail of state badges with the sidebar's chevron toggle, sliding like the
    sidebar; the tab row's sidebar-icon toggle is gone. Each page starts collapsed, at the
    user's request: expansion lasts while the page does (across subjects) and isn't saved, so
    the `job_list_open` setting is gone.
  - When the page is narrower than the list plus 560 px of content, the list stacks under the
    header, above the tabs, scrolling past 200 px; collapsed there it is a strip of badges.
    The page width is the window less the sidebar, so a resize of the window, the sidebar or
    the list moves between the layouts.
