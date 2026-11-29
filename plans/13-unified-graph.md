# Plan 13: One graph for jobs and tasks

Jobs and their tasks were drawn in separate places: the Graph tab showed one job's tasks, and
Related showed jobs as plain nodes up to a few hops away. This plan merges them, Buildkite style.
The job page opens on a graph of the job's whole family. Each job is a box holding its task
graph, and the boxes can be collapsed. Separately, the jobs list can expand a job into its tasks.

Decisions: D120 (family graph), D121 (metor-gpui groups), D122 (family endpoint and watch),
D123 (tabs), D124 (expanded boxes), D125 (tasks in the jobs list), D126 (plan shape).

## 1. The family

`family(X)` is computed on the server:

1. **Root:** `R`, the topmost ancestor of `X` by `parent` (or `X` itself).
2. **Down:** `R` and everything reachable from it through **children and dependents**,
   repeatedly.
3. **Up:** everything reachable from Down through **parents and dependencies**, repeatedly. Up
   members are not walked down again. Otherwise a shared dependency, such as a nightly base
   build, would pull in every job that uses it.

`family = Down ∪ Up`, capped at **1000 jobs**, ids ascending, with `truncated` set when the cap
is hit. Both walks are recursive CTEs over the `objects_job_parent` and `objects_job_depends_on*`
indexes.

```rust
/// `GET /jobs/{id}/family`
pub struct JobFamily {
    pub root: JobId,
    /// Down members; the rest of `jobs` is upstream context.
    pub down: Vec<JobId>,
    pub jobs: Vec<Object<Job>>,
    pub truncated: bool,
    /// The event horizon the snapshot is consistent with, for watches (D25).
    pub as_of: i64,
}
```

Reading it needs `read job`. A job token reads anything (D31), so no new rights.

## 2. Keeping it live

`JobFilter` gains two multi-id fields, comma-separated in the query like `state`, each with at
most 1000 ids:

- `ids`: the job's id is in the list.
- `linked_to`: the job's `parent`, or any of its `depends_on`, is in the list.

Both are fixed criteria for watches, since ids, `parent` and `depends_on` never change, so they
use the existing D26 matching. The GUI holds two watches:
- `ids = family` keeps every member live.
- `linked_to = down` hears about new children and dependents of Down members. They join Down,
  and both watches reopen from the last seen event.

## 3. metor-gpui: groups in `GraphView` (D121)

On metor's `metor-gpui` branch (worktree `../metor/metor-gpui-wt`, path dependency here while it
is built):

```rust
pub struct GraphGroup {
    pub id: u64,
    pub label: SharedString,
    pub state: Option<StateTone>,
    /// Right of the label, such as "3/5".
    pub badge: Option<SharedString>,
    pub detail: Option<SharedString>,
    pub collapsed: bool,
    /// The sub-graph drawn inside; ignored while collapsed.
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}
pub struct GraphModel { pub nodes, pub groups: Vec<GraphGroup>, pub edges }
pub enum GraphEvent { NodeClicked(u64), NodeHovered(Option<u64>), GroupClicked(u64), GroupToggled(u64) }
```

- **Layout is recursive.** Each expanded group's sub-graph is laid out first with the existing
  `Layout::compute`. The group's size is that layout plus a header and padding; a collapsed
  group is just the header. The outer layout then treats each group as one node of that size.
  `structure_hash` covers groups and their contents, so a collapse relays out.
- **Edges:**
  - Top-level edges connect top-level nodes and groups, from box border to box border.
  - Group edges stay inside the group.
  - Edges between members of different groups are not supported. The family graph doesn't
    need them.
- **Drawing:**
  - A group is a card: radius 6, `bg_elevated`, a border in its state tone, and a header with a
    chevron, state dot, label, badge and detail.
  - The member nodes are drawn above it. Members are offset by the group's padding, so their
    radius-4 corners stay clear of the card's corners.
- **Interaction:**
  - Hit testing prefers the innermost item.
  - A click on the chevron emits `GroupToggled`, and a click elsewhere on the header emits
    `GroupClicked`.
  - Arrow keys move within the layout that holds the selection.
  - The caller owns `collapsed`: it flips it on `GroupToggled` and sets a new model.
- **Ids:** one `u64` namespace for nodes and groups; the caller encodes its own.
- **Tests:**
  - Layout: group sizes, members inside their box, a collapsed group's header-only size,
    edges between groups.
  - Hit tests: the innermost item wins, and the chevron and header are distinct.

## 4. GUI: the job page (D123, D124)

- **Tabs:** **Graph** (default), Tasks, Timeline. Related is gone; `/jobs/{id}/related` opens
  Graph so old links still work. `/jobs/{id}` opens Graph.
- **Family graph** (`views/job/graph.rs`, from `store/family.rs`, which replaces
  `store/related.rs`):
  - One group per job, with id `job_id`. Its label is `#id name`, its badge is
    `done/total tasks`, and its detail is the duration.
  - Inside it, one node per task, with id `job_id << 10 | task_index` (D59 caps a job at 500
    tasks), and its `depends_on` arrows.
  - Job edges: `depends_on` solid, parent→child dashed.
  - The anchor is highlighted.
  - Upstream-only members are drawn like any other job.
  - A "N jobs · truncated at 1000" note when truncated.
- **Expanded at first:** the anchor and every job that is unfinished or failed. Toggles are kept
  per job id while the page is open, and a job that joins later gets the default.
- **Clicks:**
  - A task opens its log in the side panel. The panel now takes `(JobId, TaskKey)`, so it can
    show any family member's task.
  - A header opens that job's page.
  - A chevron toggles the box.
- **Timeline:** unchanged, the anchor's tasks. The job-level Gantt from Related is dropped.

## 5. GUI: tasks in the jobs list (D125)

- Every job row can expand, since every job has tasks. Expanding shows the job's **task rows**
  first, then its child jobs as today (D71 depth limit unchanged).
- A task row:
  - State pill (task state), with the task key indented in the Name column.
  - Started and Duration columns.
  - Other columns empty.
  - A click opens `/jobs/{id}/tasks/{key}`.
- No new requests: list objects carry their tasks, and the child store opens as before.

## 6. Milestones

| # | Scope |
|---|---|
| G1 | metor-gpui groups, on the `metor-gpui` branch, with this workspace on a path dependency |
| G2 | Family endpoint, `ids`/`linked_to` filters, fixtures, client |
| G3 | Job page: family graph, tabs, side panel |
| G4 | Jobs list task rows |

Before merging, the user pushes the metor-gpui commits, and the root `Cargo.toml` goes back to a
git dependency at the new rev.

## Implementation notes
