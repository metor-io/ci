# Plan 08: the metor-ci web GUI

**Crate:** `crates/metor-ci-web` (new). It is a gpui app built for the browser with gpui_web.
**Depends on:** plan 06 (`metor-gpui`) and plan 07 (API support, wasm client, serving).
**Decisions:** D65–D77, D80–D82. **UI reference:** Buildkite.

## 1. Shape

```
crates/metor-ci-web/
  index.html            canvas host + loader for the wasm-bindgen output
  src/
    main.rs             wasm entry: gpui_web app, metor_gpui::init, open the root window
    app.rs              Root view: sidebar + routed page + banner + modal layer
    route.rs            PURE: Route enum, parse(&str) / Display, title()
    history.rs          browser history (pushState/popstate) on wasm; in-memory stack natively
    session.rs          token + API URL (localStorage on wasm, memory natively), Client construction
    settings.rs         Appearance prefs (theme, density, time format), persisted in localStorage
    tone.rs             PURE: JobState/TaskState -> metor_gpui StateTone, labels, icons
    store/
      mod.rs            Stores registry: get_or_open(query) -> Entity<Store<R>>, ref-counted drop
      reduce.rs         PURE: Snapshot + Event<R> -> ordered map, D26 enter/leave handling
      jobs.rs           JobsQuery (filter + section), paging (load more)
      job.rs            single-job store (watch one id)
      runners.rs        runner list; `online` refreshed every stale_after/2 (heartbeats emit no events)
      logs.rs           per-task log buffer: tail socket, chunk -> lines, seq dedupe
      related.rs        neighbourhood fetch (§5.4)
    log/
      ansi.rs           PURE: SGR parser -> styled spans (16/256/truecolor, bold, dim, italic, underline)
      lines.rs          PURE: chunk stream -> line index (stdout/stderr, chunk timestamps, partial lines)
      search.rs         PURE: find/next/prev, filter-to-matches
    views/
      sidebar.rs        metor_gpui::side_tabs: Jobs, Runners, Webhooks (disabled), Queues (disabled), Settings
      login.rs          token paste, validated with GET /info
      jobs/{list.rs, table.rs, cards.rs, filters.rs}
      job/{page.rs, header.rs, tasks.rs, graph.rs, timeline.rs, related.rs, log_view.rs}
      runners/{list.rs, detail.rs}
      settings.rs
      common.rs         state pill, duration, timestamps (relative/absolute, local/UTC), empty/error states
```

**Native build.** The crate also builds natively, for tests only (`cfg(not(target_family =
"wasm"))` swaps history and storage). Every `PURE` module has unit tests, and views get gpui
`TestAppContext` tests against `metor_ci_server::testing::spawn_test_server` (D81).

## 2. Dependencies

- **UI:** `gpui` and `gpui_platform` from the metor-io/zed fork at the **same rev as metor**.
  The `[patch.crates-io]` chain is copied from metor's root Cargo.toml, and wasm builds turn off
  `default-features` (single-threaded, D65).
- **Workspace crates:** `metor-gpui` by git rev, plus `metor-ci-types` and the wasm-capable
  `metor-ci-client` (plan 07).
- **Browser access:** `web-sys` for `History`, `Storage`, `Location` and `Clipboard`, plus
  `wasm-bindgen` and `wasm-bindgen-futures`.
- **Toolchain:** the workspace toolchain stays stable 1.98; wasm32 is added as a target.

## 3. App frame

- **Layout:**
  - a **sidebar** on the left, 200 px wide, resizable from 140 to 420 like the panel; its width
    is persisted
  - the **page** on the right
  - a **status banner** across the top of the page when any socket is reconnecting, or when the
    server reports `/healthz` watch `stalled`
- **Routing (D70):** `route.rs` parses the location on startup and on popstate. Navigation
  calls `history.push(route)`, which updates the location and the page. Unknown paths show a
  "not found" page with a link to `/jobs`.
- **Session:**
  - With no token, every route shows `login`. A 401 from any call clears the token and returns
    to login, keeping the route so it resumes after login.
  - The token goes in `localStorage["metor-ci.token"]`. The API URL defaults to the page's
    origin and can be overridden in Settings.
- **Keyboard:**
  - `g j` / `g r` / `g s`: go to jobs, runners, settings
  - `/`: focus the filter or log search
  - `j` / `k`: move the selection in lists
  - `enter`: open
  - `esc`: close the panel or modal

## 4. Stores (D69)

```rust
pub struct Store<R: Resource> { items: IndexMap<Id, Object<R>>, as_of: i64, status: StoreStatus, … }
pub enum StoreStatus { Loading, Live, Reconnecting { since: Instant }, Failed(ApiError) }
```

**Opening a store:**
- `Stores::open(query, cx)` returns an `Entity<Store<R>>` shared by every view using the same
  query.
- The store task runs `Api::list_watch` (snapshot, then events from `as_of`) and feeds
  `reduce::apply`.
- When the last view drops its handle, the task is cancelled.

**Reducers are pure.** `apply(&mut Items, ListWatchEvent<R>)`:
- inserts or updates in sort order
- removes items whose new state leaves the filter (D26 old-or-new)
- handles resync by replacing everything

They are tested against recorded event sequences, including out-of-filter transitions and resync.

**Derived data** (`derived` blocks) is recomputed client-side with `with_derived(DeriveCtx { now,
… })`, where `now` is the server clock offset from `/info`.

## 5. Pages

### 5.1 Jobs list (D71)

- **Active section:** a store with `root=true` and `state=blocked,pending,claimed,running,cancelling`,
  ordered oldest first, so the longest-running jobs are on top.
- **Recently finished:** a paged store with `root=true` and the terminal states, newest first.
  "Load more" fetches the next page using the cursor. New terminal events prepend.
- **Children:**
  - A row whose job has children (from `derived`, or the presence of `parent=<id>` results) shows
    a disclosure arrow.
  - Expanding it opens a `parent=<id>` store and shows the children indented beneath.
  - Children can nest one more level; anything deeper links to the job.
- **Table columns:** state pill, `#id`, name, task progress bar (segments per task state from
  `derived.task_counts`), runner, started (relative), duration (live for running jobs) and
  actions (cancel, re-run).
  - Sortable columns sort client-side within the section.
  - Rows use `metor_gpui::Table` (virtualized).
- **Cards:** the same data as a grid of cards: state stripe, name, id, mini task-state strip,
  runner and duration. A toggle in the header switches views and is remembered in localStorage.
- **Filters** (a bar above, reflected in the URL query `?state=…&name=…&runner=…&parent=…`):
  state multi-select, name (exact, D-api), runner (`ran_by`, D78), and parent.

### 5.2 Job page (D72)

- **Header:**
  - state pill, `#id name`, runner link
  - created, started and finished times, and duration
  - parent link and "N children" link
  - `depends_on` chips
  - **Cancel** (D51 form chosen from the current state; confirm modal) and **Re-run** (D76)
- **Tabs:** Tasks | Graph | Timeline | Related. Each is a sub-route.
- **Tasks:**
  - Tasks are listed in topological order (declaration order breaks ties).
  - Each row: state pill, key and name, duration, exit code or failure reason, allow-failure
    badge.
  - Clicking a row expands its **log** inline (§6). Only one is expanded at a time; the URL
    carries `/tasks/{key}`.
  - When a job finishes with failures, the first failed task auto-expands.
- **Graph:** a `metor_gpui::GraphView` of the tasks.
  - Each node shows a state tone, the key and the duration.
  - Edges follow `depends_on`.
  - Clicking a node opens that task's log in a **side panel** (resizable, closable) next to the
    graph.
- **Timeline:** a `metor_gpui::Gantt` with one lane per task, in topological order.
  - Bars run from `started_at` to `finished_at` (D62), and running bars grow live.
  - The faint queued segment goes from the job's start to the task's start.
  - Dependency arrows can be toggled. Clicking a bar opens the side-panel log.

### 5.3 Runners (D80)

- **List:** a table with an online dot (from `last_seen` vs `runner_stale_after_secs`),
  name, last seen, a tags summary (`metadata.tags` chips, then other keys), and active jobs (a
  `runner_id=<id>` active store, as a count with links).
- **Detail:**
  - the header, then the metadata as a `JsonTree`
  - active jobs
  - recent jobs (`ran_by=<id>`, paged, newest first)
  - **Delete** for admins, with a confirm modal that surfaces `runner_busy`

### 5.4 Related jobs (D73)

**Fetch** (`store/related.rs`): a BFS from the anchor job, `hops` deep (default 2, selectable
1–4). It collects:
- upstream: `depends_on` ids, via GET
- downstream: `depends_on=<id>` list (D79)
- parent: GET
- children: `parent=<id>` list

It stops at 200 jobs and shows a "truncated" note when it does.

**Live updates:**
- The anchor job, `depends_on=<anchor>` and `parent=<anchor>` are watched.
- Other nodes refresh when the user re-opens the tab or presses refresh. Watching every node
  would need one socket per job; a multi-id filter is a later API addition.

**Views:** a toggle between Graph and Gantt.
- **Graph:**
  - `depends_on` edges are solid; parent→child edges are dashed.
  - The anchor is highlighted.
  - Clicking a node navigates to that job's page.
- **Gantt:**
  - one lane per job, in topological order
  - bars from the job's `started_at` to its `finished_at` (D78)
  - the faint queued segment runs from `created_at`

### 5.5 Settings (D77)

- **Connection & token:**
  - API URL
  - the token, masked, with replace and clear
  - the caller from `/info` (role, runner, job scope)
  - the token expiry (`token_expires_at`, plan 07 §3)
  - The token-minting card shows the `metor-ci auth mint …` command to run; there's no minting
    in the GUI (D67).
- **Server info:** version, API version, stale threshold, event retention, server clock skew,
  and `/healthz` watch status.
- **Appearance:**
  - theme picker over all metor-gpui palettes, DARK by default, with a live preview
  - density (compact rows 24 / comfortable 30)
  - timestamps relative or absolute, local or UTC
  - motion (full, reduced, off), mapped to metor-gpui `MotionPreference`

## 6. Log viewer (D75)

- **Data:** `store/logs.rs` opens the log tail socket for a task, starting at seq 0 to replay
  history and then follow live.
  - `log/lines.rs` turns chunks into a line index. It keeps byte ranges into an append-only
    buffer, the stream for each line (stdout or stderr), and each chunk's server timestamp.
  - A partial last line is held until a newline arrives or the task finishes.
- **Rendering:** a `uniform_list` over lines. Each row has a gutter with the line number
  (clickable; it sets `#L{n}` and selects), an optional timestamp column, and the text styled by
  `log/ansi.rs` spans.
  - stderr lines get a subtle left marker.
  - Long lines wrap off by default, with a toggle.
- **Tail:**
  - The view follows while scrolled to the bottom. Scrolling up stops following and shows a
    "jump to bottom · N new lines" button.
  - On open, it scrolls to `#L{n}` if the URL has one, otherwise to the bottom for running tasks
    and the top for finished ones.
- **Search:** `/` opens find. It shows the match count, and `enter`/`shift-enter` move to the
  next and previous match. A "filter" toggle shows only matching lines, with their original
  line numbers.
- **Limits:** the viewer keeps up to 64 MiB of text per task. Beyond that it drops the oldest
  lines and shows a note. A "download raw" link calls the log endpoint, which already exists.

## 7. Milestones

1. **Skeleton.** The crate, `index.html`, a wasm build through `just web`, embedded serving
   (plan 07 §5), and the sidebar with empty pages and routing/history. Login against `/info`.
2. **Stores.** Reducers, the jobs list (table) with the active and finished sections, live
   updates and the reconnect banner.
3. **Job page.** Header, Tasks tab, and the log viewer with ANSI, tail, search and line links.
4. **Graph and Timeline tabs** (needs plan 06 milestones 5 and 6).
5. **Actions and lists.** Cancel and Re-run, cards view, filters in the URL, and child
   nesting.
6. **Runners.** List and detail.
7. **Related tab.**
8. **Settings.**

Polish passes after that: keyboard shortcuts, empty and error states, density.

Each milestone ends with its pure tests, its `TestAppContext` tests, and a manual browser check
with the `example/` setup (the README gets a "GUI" section).

## 8. Risks

- **Fork-rev gpui_web maturity:** one canvas, IME and font loading. Plan 06 milestone 1 proves
  it before this plan starts.
- **Bundle size:** gpui plus fonts on wasm could be several MB. Use `wasm-opt -Oz` and
  precompressed br/gzip (plan 07 §5). Measure it at milestone 1 and record it.
- **Single-threaded layout:** large DAGs are laid out on the UI thread. Plan 06 caps layout time
  at 50 ms for 500 nodes, and the Related tab truncates at 200 jobs.
- **Many sockets:** one list plus one log plus a few related watches per page is fine.
  Avoid opening a socket per row; child expansion opens one store per expanded parent.
