# Plan 16: Metadata on specs, runs, jobs and tasks

Runners have a metadata map, but nothing else does, so a run can't say which commit it built,
which PR it came from, or where its artifacts went. This plan gives specs, spec runs, jobs and
tasks the same kind of map. Well-known keys and typed values render as links and pills in the
GUI, and other keys show as plain values.

Decisions: D150 (shape), D151 (well-known keys), D152 (typed values), D153 (where it lives),
D154 (Starlark), D155 (writes), D156 (filters), D157 (task env), D158 (GUI). Branch `metadata`
off `home-and-lists`.

## 1. Shape (D150, D152)

`metadata: Metadata` on `JobSpec`, `SpecRun`, `Job`, `Task`, `CreateJob`, `CreateTask` and
`CreateJobSpec`. `Metadata` is a newtype over `BTreeMap<String, serde_json::Value>`, so the
wire form is a plain JSON object, the same as a runner's.

```json
"metadata": {
  "git.repo":   "https://github.com/metor-io/ci",
  "git.commit": "53ccffd9a1c4…",
  "git.branch": "main",
  "github.pr":  42,
  "dashboard":  {"url": "https://grafana.example/d/ci", "label": "Grafana"},
  "coverage":   {"value": 87.2, "unit": "%", "tone": "success"},
  "team":       "flight-sw"
}
```

- **Keys:** lowercase, `[a-z0-9][a-z0-9_.-]{0,63}`. Dots namespace them (`git.*`, `github.*`);
  they don't nest.
- **Typed values** (D152) are recognized by their shape under any key:
  - **link:** `{"url": "https://…", "label"?: "…"}`.
  - **status value:** `{"value": number, "unit"?: "%" | "bytes" | "s" | "ms", "label"?: "…",
    "tone"?: "success" | "failure" | "warning" | "neutral"}`. The unit drives formatting, for
    example 4812731 bytes as `4.6 MiB` and 0.42 s as `420 ms`. The tone colors the pill with
    the state palette.
- **Anything else** (strings, numbers, booleans, other objects) shows as plain text, and
  objects as compact JSON.
- **Limits:** at most 64 keys per object, and at most 16 KiB of JSON. Values may be any JSON.
  Validation fails with a new code, **1035 `bad_metadata`**.

`metor_ci_types::metadata` parses an entry into
`Entry::{GitRepo, GitCommit, GitRef, GithubPr, GithubIssue, GithubActor, Link, Status, Plain}`.
The CLI and the GUI both render from that one parse.

## 2. Well-known keys (D151)

| Key | Value | Renders as |
|---|---|---|
| `git.repo` | repository URL | `owner/name`, linked |
| `git.commit` | full SHA | short SHA (7), linked to the commit |
| `git.branch` | branch name | branch pill, linked to the tree |
| `git.tag` | tag name | tag pill, linked to the tag |
| `github.pr` | number, or `{number, title}` | `#42 title` with the GitHub icon, linked |
| `github.issue` | number, or `{number, title}` | `#17 title`, linked |
| `github.actor` | login | `@login`, linked to the profile |

- **Links need a repository.** They are built from the nearest `git.repo`: the same object's,
  then its job's, then its run's, then its spec's. They follow GitHub's URL scheme and
  GitLab's (`/-/commit/`).
- **No repository:** values show unlinked.
- **Unparsable values:** a well-known key whose value doesn't fit, such as a `github.pr` that
  is a string, renders as Plain, not as an error.

## 3. Where it lives (D153)

| Object | Stored in | Set by |
|---|---|---|
| Spec | its payload | a top-level `METADATA = {...}` in the program, read when saved like the inputs |
| Spec run | `job_spec_runs.metadata jsonb` (new column, GIN index) | `main`'s `run(...)`, then merges |
| Job | its payload | `CreateJob.metadata`, `job(metadata=)`, then merges |
| Task | the job payload's task | `CreateTask.metadata`, `task(metadata=)`, then merges |

- **Jobs:** a GIN index on `payload->'metadata'` (`jsonb_path_ops`) serves the filters.
- **Re-runs (D135):** a replay copies the run's stored metadata as `main` returned it, before
  any merges. Re-run with latest re-evaluates.

## 4. Starlark (D154)

- `main` returns a job, a list of jobs, or `run(jobs, metadata = {...})`.
- `job(..., metadata = {})` and `task(..., metadata = {})` label jobs and tasks.
- The metadata dicts are checked like everything else in the output (key format, limits), and
  bad ones fail with `bad_spec_output` (1033) naming the job or task.
- `docs/starlark.md` lists the well-known keys and value shapes.

```python
METADATA = {"git.repo": "https://github.com/metor-io/ci", "team": "ci"}

def main(ref = string("main"), sha = string(None), ctx = None):
    build = job("build", [task("make", "make",
                metadata = {"artifact": {"url": "https://…/ci.tar.gz", "label": "tarball"}})])
    return run([build], metadata = {"git.branch": ref, "git.commit": sha})
```

## 5. Writes (D155)

Metadata is set at creation. After that, keys are merged with a **JSON merge patch** on the
top-level keys: a key with `null` is removed, and any other value replaces the key.

| Endpoint | Who |
|---|---|
| `PATCH /jobs/{id}/metadata` | `update` on the job, or that job's token |
| `PATCH /jobs/{id}/tasks/{key}/metadata` | `update` on the job, or that job's token |
| `PATCH /job_specs/{ref}/runs/{n}/metadata` | `update` on the spec, or the token of a job in that run |

- **Version and events:** a merge bumps the job's version and emits its event, so watches and
  the GUI update live.
- **Spec metadata** changes only by saving the program.
- **Terminal jobs:** merges are allowed after a job finishes, so a later job can label an
  earlier one's run. Users need `update` for that; job tokens stop working when their job ends.
- **Client and CLI:**
  - Client: `Api<Job>::merge_metadata`, `merge_task_metadata` and `Api<JobSpec>::merge_run_metadata`.
  - CLI: `metor-ci meta set KEY=VALUE…`, `meta rm KEY…` and `meta get`. Inside a task these
    default to the current job (from `METOR_CI_JOB_ID`); `--task` (or `--task=KEY`) and `--run` pick the
    others, and `--job ID` targets another job.
  - Values parse as JSON when they can, and are strings otherwise, so `-m coverage='{"value":87,"unit":"%"}'` works.
- **Job tokens:** they gain `update` on the job's own metadata and its run's (plan 10's token
  blocks).

## 6. Filters (D156)

- **Wire form:** `JobFilter.meta` and the run list filter take `BTreeMap<String, String>`,
  written as `?meta.git.branch=main&meta.team=ci`.
- **Matching:** a filter value matches a string value exactly. It matches a number or boolean
  value when it equals that value's JSON text.
- **Queries:** lists use `payload->'metadata' @> {key: value}`. Watches match old or new, as
  for other filters (D26).
- **GUI:** the jobs page Filter popover gets "Metadata key = value". Right-clicking a metadata
  pill offers to filter by it. `meta.*` filters round-trip through the URL.
- **CLI:** `job list -m key=value` and `spec runs -m key=value`.

## 7. Task environment (D157)

When a task starts, the runner exports the merged metadata of its run, its job and the task
itself. The task's keys win over the job's, which win over the run's.

- **Names:** `METOR_CI_META_<KEY>`, with the key uppercased and `.` and `-` turned into `_`,
  as in `METOR_CI_META_GIT_COMMIT`.
- **Values:** strings are exported as they are, and other values as compact JSON.
- **Timing:** the values are those at task start, so a task sees what earlier tasks merged.
  The claim response carries the run's metadata, so the runner needs no extra request.

## 8. GUI (D158)

- **Rows:** list rows show pills for well-known and typed entries after the args, and they
  clip with them. Plain entries appear only on pages, so rows stay short.
  - Run rows show the run's metadata.
  - Job rows show the job's, falling back to its run's commit and branch.
  - Task chips and the job page's task rows show the task's.
- **Pages:** the run, job and spec pages get a **Metadata** section listing every entry. Each
  entry is rendered in its rich form, or as plain key and value. On the job page, each task's
  entries appear in its expanded log header.
- **Pills:**
  - built in metor-gpui as a `meta_pill(icon, text, tone, href)` beside `arg_pill`;
  - links open in a new tab;
  - icons: git branch, tag, commit, GitHub, link and gauge. GitHub's already exists on the
    sign-in page; the git icons are new SVGs in metor-gpui.
- **Live updates:**
  - Run metadata merges also bump the run row's `updated_at`.
  - Home and the run page refetch a run when one of its jobs changes, which they already
    watch.
  - A dedicated run feed waits for runs to become watchable objects.

## 9. Milestones

| # | Scope |
|---|---|
| M1 | Types: `Metadata`, `Entry` parsing, validation, code 1035, fixtures. Storage: migration (run column, GIN indexes), create paths. |
| M2 | Starlark `run()`, `metadata=` on `job`/`task`, `METADATA` on specs, re-run behavior. Docs. |
| M3 | Merge endpoints, job-token rights, client, `metor-ci meta` CLI. |
| M4 | Filters (server, client, CLI) and task env in the runner. |
| M5 | GUI: pills in rows, Metadata sections, filter popover, icons in metor-gpui. |

## Implementation notes

M1–M5 are built on `metadata`. The metor-gpui side (`MetaPill`, `ListRow::tags`) is on the
local `metor-gpui` worktree, unpushed, so the workspace has a `path` dependency on it.

- **Choices made while planning:** the key format and limits, link resolution through the
  nearest `git.repo`, `METADATA` in the program for a spec's metadata, merge semantics, the env
  name mangling, and the run refetch in place of a run feed.
- **Filters on the wire (D156):** a query string can't nest a map, so `meta` is `#[serde(skip)]`
  on `JobFilter` and `RunPage`, in a `MetaFilter` type.
  - The client appends `MetaFilter::pairs` (`Resource::extra_query` for lists and watches).
  - The server reads `MetaFilter::from_query` from the raw query.
  - The web store keys shared stores by those pairs too, so a filtered page doesn't share the
    unfiltered store.
- **Filter matching:** the SQL probe is `@>` with every value as a string, OR with values that
  read as numbers or booleans typed. A filter mixing a numeric-looking string with a real
  number on different keys can miss rows the exact `Metadata::matches` would take; watches use
  the exact rule.
- **Spec metadata:** `starlark::describe` replaces `starlark::inputs` and returns the inputs
  and `METADATA` together.
- **Starlark builtins:** because `task()` and `job()` gained a parameter, `builtins.rs` allows
  `clippy::too_many_arguments` module-wide.
- **Run merges and job tokens:**
  - The job-token rule is `update` on `job_spec` with `request_parent` equal to the token's job,
    plus a matching policy rule.
  - The server sets `request_parent` only after checking that the job belongs to the run.
  - A runner's own token passes the policy for any job, so the merge handler also requires a
    runner to own the job, as the update validator does for other writes.
- **Writes:** a `PUT` that changes `metadata` fails as an immutable field, pointing at the merge
  endpoint. A runner whose `PUT` conflicts with a merge re-applies its ops to the merged object
  (plan 05's sync), so merges mid-run cost a retry, nothing more.
- **Task environment:** the runner reads the run's metadata at each task start with a new
  `ControlPlane::spec_run`, using the job's metadata from its local copy. The plan had the claim
  response carry it, which would have changed the wire. A failed read logs and goes on without
  the run's entries.
- **GUI:**
  - Pills use Octicons glyphs from the bundled Nerd Font (branch, commit, tag, PR, issue,
    GitHub, repo, link), so there are no new SVGs.
  - A warning status value takes the palette's yellow, `line_colors[6]`, since the state colors
    have none.
  - Rows show only well-known and typed entries; plain ones appear in the page sections.
  - The jobs page's Filter popover has a Metadata field of `key=value` pairs, shown as one chip
    each.
- **Not done:**
  - Right-clicking a pill to filter by it.
  - The jobs list showing a run's metadata on its jobs' rows (the jobs page doesn't load runs).
