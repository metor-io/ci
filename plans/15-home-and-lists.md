# Plan 15: Home, lists and run pages

The GUI had grown a table per page and no overview. This plan adds:

- one Buildkite-style list, shared by every list page, with a List/Table toggle on each;
- a home screen showing what is running and waiting now, then what finished recently, with
  spec runs grouped into one row each;
- a page per spec run.

Decisions: D145 (list rows), D146 (list or table), D147 (home), D148 (run page), D149 (plan
shape).

## 1. metor-gpui: `List` (D145)

A generic widget beside `Table`, on the `metor-gpui` branch through the local worktree, as in
plan 13.

```rust
pub struct ListRow {
    pub id: ElementId,
    pub state: Option<StateTone>,   // the status icon
    pub title: SharedString,
    pub badge: Option<SharedString>,
    pub subtitle: Option<SharedString>,
    pub meta: Vec<SharedString>,    // right-aligned, such as runner, duration, age
    pub expanded: Option<bool>,     // None: no chevron
}
pub trait ListDelegate: 'static {
    fn rows(&self) -> usize;
    fn row(&self, ix: usize, cx: &App) -> ListRow;
    /// The content under an expanded row.
    fn detail(&mut self, ix: usize, window: &mut Window, cx: &mut Context<List<Self>>) -> AnyElement;
    fn open(&mut self, ix: usize, cx: &mut Context<List<Self>>);
    fn toggle(&mut self, ix: usize, cx: &mut Context<List<Self>>);
    /// Optional section headings ("Now", "Recently finished") before a row.
    fn section(&self, ix: usize) -> Option<SharedString> { None }
}
```

- **Rows:**
  - Each row is a card: radius 6 and `bg_elevated`, with a 1 px border in the theme's border
    color, or the state tone's for a failed row.
  - The status icon is a state glyph: ✓ ✗ ● ○ ⊘ ↷ ◑, by `StateTone`.
  - The title is primary text, with the badge as a pill. The subtitle is muted on a second
    line. The meta is right-aligned and muted, then the chevron.
- **Interaction:**
  - A click on the chevron toggles the row; a click anywhere else opens the item.
  - `j` and `k` move the selection, and `enter` opens.
  - Hover uses `selection_bg`.
- **Layout:**
  - Rows have variable height (expanded rows grow), so the list is a scrolling flex column,
    not `uniform_list`. Pages show at most a few hundred rows and page the rest, as the jobs
    list does.
  - Density follows the panel: 8 px between cards, 10 px inside.
- The web gallery gets an example, and there are tests of row building and toggle and open
  events.

## 2. List or table on every page (D146)

`Settings` gains a `views: BTreeMap<String, ListView>` keyed by page (`jobs`, `specs`,
`webhooks`, `queues`, `runners`); `ListView` is `List` or `Table`, and **List is the
default**. The jobs page's `JobsView::Cards` becomes `List`, with `#[serde(alias = "cards")]`
so stored settings keep working.

Each page gets a `List`/`Table` selector in its header and a list delegate:

| Page | Title | Badge | Subtitle | Meta | Expands to |
|---|---|---|---|---|---|
| Jobs | `#id name` | `spec #n` | task progress, parent, trigger | runner, duration, age | tasks, then child jobs (D125) |
| Specs | name | `rev N` | inputs, description | last run's state, age | the latest 5 runs |
| Webhooks | name | verify mode | runs `spec`, `when` | last delivery's outcome, age | the latest 5 deliveries |
| Queues | name | paused | `active/concurrency`, waiting count | | active jobs and waiting entries |
| Runners | name | online or stale | tags | running jobs, last seen | its running jobs |

The jobs list keeps its sections, filters and paging. The tables stay as they are.

## 3. Home (D147)

- `/` is **Home** and the jobs list moves to `/jobs`. A deep link to `/?state=…` (the old jobs
  query) redirects to `/jobs?…`.
- **Sidebar:** Home (key `g h`), then Jobs, Specs, and the rest. The app opens on Home.
- **Now** holds, in one list newest first:
  - **Spec runs** that are active: the root jobs with `spec_run`, grouped by
    `(spec, number)` into one row per run.
    - Its state is the worst of its root jobs: failed beats running beats waiting beats
      pending.
    - Title `release #3`, subtitle "3 jobs · 2 running", and the run's args once fetched.
    - It opens the run page; the chevron lists the top-level jobs.
  - **Standalone root jobs** that are active (no `spec_run`). They use the jobs list's row and
    open the job.
  - **Queue entries** that are waiting, from every queue. The title is the entry's job name,
    the subtitle "waiting in `deploy` · position 2", and the badge `spec #n` when it belongs to
    a run. They open the queue.
- **Recently finished:** spec runs and standalone root jobs that finished, newest first, the
  last 50 by `finished_at`, with "load more".
- **Live data:** the active root jobs store (D71's `root=true` plus active states), the paged
  finished root jobs, the queues store, and the specs store for names. A run's args come from
  `GET /job_specs/{ref}/runs/{n}`, fetched once per run shown and cached on the page.
- Empty: "Nothing running. Run a spec or create a job to see it here."

## 4. Run page (D148)

- `/specs/{name}/runs/{n}`. The header shows `release #3`, its state, its revision, the
  trigger and who started it, when, and its args. **Re-run** and **Re-run with latest**
  (D135).
- **Graph tab** (default): the run's jobs in the family graph. `FamilyGraph` gains a second
  source:
  - the job family, as today;
  - **a run's jobs**, loaded from the live store `JobFilter{spec, spec_run}`, plus anything
    upstream that they depend on.

  Expansion, clicks and the side panel behave as on the job page.
- **Jobs tab:** the run's top-level jobs in the shared list.
- Links to the run page: the job header's Run field, spec page run rows, and Home.

## 5. Milestones

| # | Scope |
|---|---|
| H1 | metor-gpui `List` (path dependency on the worktree) |
| H2 | Per-page List/Table toggle and the list delegates for jobs, specs, webhooks, queues and runners |
| H3 | Home, the `/jobs` move, the sidebar and keys |
| H4 | Run page, `FamilyGraph` run source, links |

Before merging, the user pushes metor-gpui and the rev is bumped, as in plan 13.

## Implementation notes

- List is the default on every page, jobs included (D146 settled the toggle, not the default),
  since the list is the new look.
