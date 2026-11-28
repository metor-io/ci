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
    is persisted. It collapses to an icon rail with its toggle or `[`, sliding, and the choice is
    persisted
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

- **One list:** active and finished root jobs share one table, newest first by id. This replaces
  the earlier active and recently finished sections (user decision, overriding D71's split).
  - Two stores feed it: a live store with `root=true` and the active states
    (`blocked,pending,claimed,running,cancelling`), and a paged store with `root=true` and the
    terminal states, newest first. The page merges them by id, so a job that finishes moves from
    one store to the other and stays in its row, updated in place.
  - A single "Load more" at the bottom fetches the finished store's next page using the cursor.
    Every active job is always shown, so an old active job sits below newer finished ones and
    older finished jobs fill in around it as pages load.
  - A job briefly in both stores during its move shows once, from the finished store.
- **Children:**
  - A row whose job has children (from `derived`, or the presence of `parent=<id>` results) shows
    a disclosure arrow.
  - Expanding it opens a `parent=<id>` store and shows the children indented beneath; they fade
    in.
  - Children can nest one more level; anything deeper links to the job.
- **Table columns:** state pill, `#id`, name, task progress bar (segments per task state from
  `derived.task_counts`), runner, started (relative), duration (live for running jobs) and
  actions (cancel, re-run).
  - Sortable columns sort client-side within each level.
  - Rows use `metor_gpui::Table` (virtualized).
- **Cards:** the same list as a grid of cards: state bar, name, id, mini task-state strip,
  runner and duration. A sliding selector in the header switches views and is remembered in
  localStorage.
- **Filters** (reflected in the URL query `?state=…&name=…&runner=…&parent=…`): state
  multi-select, name (exact, D-api), runner (`ran_by`, D78), and parent, after Buildkite's
  filter UI (user decision).
  - A Filter button in the header opens them in an inspector popover; `/` opens it and focuses
    the name.
  - Right-clicking a state, id, name or runner cell opens the same inspector, offering to filter
    by that value first.
  - Active filters show beside the button as removable chips, and the button counts them.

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
  - Long lines wrap off by default. A settings menu behind a gear icon holds "Show timestamps"
    and "Wrap lines".
  - Lines are selectable: drag across lines, double-click a word, and cmd/ctrl-C to copy.
- **Tail:**
  - The view follows while scrolled to the bottom. Scrolling up stops following and shows a
    "jump to bottom · N new lines" button.
  - On open, it scrolls to `#L{n}` if the URL has one, otherwise to the bottom for running tasks
    and the top for finished ones.
- **Search:** `/` or the search icon opens find. It shows the match count, and `enter`/`shift-enter` move to the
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

## 9. Implementation notes

Three commits: milestones 1–2 (skeleton, login, stores, jobs table), 3–4 (job page, log viewer,
Graph and Timeline), 5–8 (filters, cards, runners, Related, Settings). No browser check was
possible here: headless Chromium can't run gpui_web's wgpu without a GPU, so every view was
checked only through `TestAppContext` tests. The manual browser pass is still to do.

**Build.**
- **Dependencies:** gpui and gpui_platform at metor's rev, with metor's `[patch.crates-io]`
  chain (gpui, async-task, calloop, khronos-egl). The facet fork entries aren't needed: neither
  metor-gpui nor gpui uses facet. metor-gpui is a path dependency on
  `/home/sphw/code/metor/metor-gpui-wt/libs/metor-gpui`; it becomes a git rev once metor PR #81
  and the `metor-gpui` branch land. Until then `nix flake check` can't build the workspace (the
  path is outside the flake), and `packages.metor-ci-web` stays deferred.
- **gpui_platform is a wasm-only dependency.** Native builds exist for tests only and use gpui's
  test platform, so the native build needs no Wayland, X11 or Vulkan libraries.
- **wasm-bindgen 0.2.130,** matching the flake's `wasm-bindgen-cli`. The Zed fork asks for
  `0.2.120` or later, so metor's 0.2.129 pin isn't needed here; the 0.2.129 CLI wasn't used.
- **Profile:** `just web` builds with a new `wasm-release` profile (`opt-level = "z"`, fat LTO,
  one codegen unit), as metor does, instead of `--release`. `just check` also checks
  metor-ci-web for wasm32.
- **Bundle size:** the wasm is 22.0 MB after `wasm-opt -Oz` (9.5 MB gzip, 4.8 MB brotli); the JS
  glue is 175 KB (21 KB brotli). About 13.9 MB of it is metor-gpui's three IoskeleyMono Nerd Font
  faces, compiled in with `include_bytes!` (see the questions).

**Structure deviations.**
- `history.rs` became `platform.rs`, which holds every browser seam: location and history,
  `localStorage`, the clock, the UTC offset, the document title and downloads.
- One generic `Store<R>` with three scopes, `All(filter)`, `Paged(filter)` and `One(id)`,
  replaces `store/jobs.rs`, `job.rs` and `runners.rs`. The registry holds weak handles, so a
  store and its socket go away with the last view using it. `Items<R>` in `reduce.rs` keeps
  objects in id order; a paged store ignores events for ids beyond its loaded edge.
- The Graph and Timeline models are both in `views/job/graph.rs`; `topo.rs` holds the shared
  topological order. `actions.rs` holds cancel and re-run, shared by the list and the job page.
- `views/input.rs` is a small text input entity over metor-gpui's `TextField`.

**Behaviour decisions** (conservative choices; see the questions).
- **Reconnect banner:** the client's watches reconnect silently, so `metor-ci-client` gained
  `WatchStream::with_status()`, a stream of `WatchUpdate::{Event, Lost, Restored}`. `Restored`
  is sent on the first `caught_up` after a loss. It's additive; `list_watch` and the CLI are
  unchanged. Log tails don't report their reconnects, so the banner covers stores only.
- **`/healthz`** is checked at startup, whenever a store loses its socket, on the Settings page
  and from its button. It isn't polled (D69).
- **Finished jobs are ordered by id, newest first,** the order the API pages in, not by finish
  time. A job that finishes enters the section at its id's place, if that page is loaded.
- **Child rows:** `derived` has no child count, so every root row has a disclosure arrow, and an
  expanded row with no children says so. Children nest one level; grandchildren link to the job.
- **Runners list:** active jobs come from one store of every claimed, running or cancelling job,
  grouped by owner, instead of a `runner_id=<id>` store per row. The list re-lists every
  `stale_after / 2` (at least 5 s) to refresh `last_seen` and `online`, since heartbeats emit no
  events.
- **Runner filter:** `?runner=<name>` resolves the name through the runners store; an unknown name
  shows a note instead of a list.
- **Filters** apply on `enter` or Apply (state chips at once) and replace the history entry
  rather than pushing one.
- **Log viewer:** it uses gpui's `list` (variable heights, built-in tail following) instead of
  `uniform_list`, so wrapping works. Without wrap, long lines are clipped at the viewport edge
  (no horizontal scroll). Find matches by line, with smart case, and highlights matching lines
  rather than the matched text. Partial last lines wait for their newline or the end of the task.
  "Download raw" reads every page of the log endpoint and saves it as a text file.
- **The children count** in the job header is one list call (up to 1000), not live.
- **Motion "off"** maps to metor-gpui's `Reduced`, which has no third level.
- **The API URL** override and the token are applied together after `/info` accepts them.

**Tests.** 53 in the crate: pure tests for routes, tones, reducers, ANSI, lines, search, topo
order, durations and times, actions, the task and related models, and settings; and five
`TestAppContext` tests against `spawn_test_server`: the jobs table following a cancel and a new
job, 401 back to login, a live log tail and the failed task opening by itself, URL filters and
child nesting, and the runners page. One more test walks a real neighbourhood. The app runs on a
blocking thread with the server's tokio runtime entered, while gpui's test scheduler (with parking
allowed) polls the app.

The workspace suite passes, except that some `metor-ci-server::watch` horizon and heartbeat tests
fail intermittently when the file's tests run in parallel; they pass with `--test-threads 1` and
in other full runs. They hold transactions on purpose, and the xid horizon is cluster-wide, so
they likely hold each other back. This predates plan 08, which doesn't touch the server.

**Questions.**
1. **Fonts (metor-gpui):** the three Nerd Font faces are about 14 MB of the 22 MB bundle. Could
   metor-gpui subset them (drop the Nerd glyphs, or ship only Regular on the web), or let the
   host load fonts over HTTP?
2. **Child counts:** should `JobDerived` gain a child count (or a `has_children` flag), so rows
   show arrows only when there are children?
3. **Finished order:** is id order right for "recently finished", or should it be finish time,
   which needs a sort the API doesn't have?
4. **Log tail reconnects:** should `LogsApi::tail` report lost and restored connections like
   watches now do, so the banner covers logs too?
5. **metor-gpui `Table`:** rows have no click or hover of their own, so each cell carries its own
   click handler. A row-click hook in `TableDelegate` would simplify the jobs and runners tables.
