# Plan 17: Projects

Everything in metor-ci shares one namespace today: one `release` spec, one `deploy` queue. A
**project** groups jobs, specs, webhooks and queues and gives them their own names. In the GUI,
a selector in the top left picks the project you work in.

This plan is namespacing. Isolation, meaning runners locked to a project and access scoped to
projects, is [plan 18](18-project-isolation.md). Until then every runner is global and every
grant covers every project.

Decisions: D159 (membership), D160 (names), D161 (project object), D162 (crossing), D165 (API),
D166 (GUI), D167 (CLI), D168 (plan shape). D163 (runners) and D164 (access) are plan 18's.

## 1. The project object (D159, D161)

```rust
pub struct Project {
    pub description: Option<String>,
    pub metadata: Metadata,          // plan 16; `git.repo` here links every commit in the project
}
```

- **An object type** like the others: `ObjectType::Project`, `ProjectId`, versioned, evented
  and watchable.
- **Names:** `[a-z0-9][a-z0-9-]{0,62}`. A project can't be renamed.
- **Writes:** admins create and update projects; anyone who can read may list them.
- **Delete:** only when the project is empty (a new code, `project_not_empty`).
- **`default`:** the migration creates a project named `default` and moves every existing
  object into it. It can't be deleted, but it is otherwise an ordinary project, reached at
  `/projects/default/…` like any other. Nothing falls back to it on the API.

## 2. Membership and names (D159, D160, D162)

- **Envelope:** every object envelope gains `project: Option<ProjectId>`.
  - **Always set:** jobs, specs, webhooks and queues (D159).
  - **Not set:** runners (until plan 18), identity providers, role bindings, sessions and
    projects.
- **Storage:** `objects.project_id bigint REFERENCES objects(id)`. The unique name index
  becomes `(type, coalesce(project_id, 0), name) WHERE type <> 'job'`, so names are unique
  within a project (D160). The migration:
  - creates `default`;
  - sets every job, spec, webhook and queue's `project_id` to it.
- **Refs:**
  - A bare name means the route's project.
  - `project/name` names one in another project, for the CLI and links. Inside a request it
    must still be the route's project (D162).
  - Ids stay global.
- **Staying in one project (D162):** every reference stays within its project, and a reference
  to another project fails with a new code, `cross_project`, naming the field.
  - A child job inherits its parent's project.
  - A job's `depends_on`, its `queue`, and a spec run's jobs are in the spec's project.
  - A webhook's spec is in its own project.
  - A job token creates jobs and runs specs only in its job's project. This is a consistency
    rule, not access control: plan 18 adds the token fact that enforces it in the policy.

## 3. Runners

Runners stay global and claim jobs from every project. Each claimed job carries its project,
and the runner sets **`METOR_CI_PROJECT`** in every task to it, so the CLI inside a task stays
in the task's project (D167).

## 4. Access

Unchanged. Projects are read like any other object, and every existing grant covers every
project. Admins create, update and delete projects.

## 5. API (D165)

```
GET/POST    /api/v1/projects                                project list and create
GET/PUT/DEL /api/v1/projects/{p}                            one project
*           /api/v1/projects/{p}/jobs[/{id}[/…]]            create and list jobs
*           /api/v1/projects/{p}/job_specs[/{name}[/runs[/{n}[/…]]]]
*           /api/v1/projects/{p}/webhooks[/{name}[/…]]
*           /api/v1/projects/{p}/queues[/{name}[/…]]
GET         /api/v1/projects/{p}/{type}/watch               watches scoped to the project
POST        /hooks/{p}/{name}                               webhook deliveries
```

- **Every create and every name lookup is nested.** There are no default routes: `POST /jobs`,
  `/job_specs/release` and `/hooks/{name}` are gone, and the `default` project is
  `/projects/default/…`.
- **Flat routes by id:** `/jobs/{id}`, `/job_specs/{id}` and the others keep working by id,
  since ids are global. A name on a flat route fails with a new code, `project_required`.
- **Flat lists and watches** cover every project, and take `?project=` to narrow them. They
  serve the All projects view and the runner.
- **Nested routes by id:** an id under `/projects/{p}/` must be in `p`, or it is not found.
- **Filters:** `JobFilter`, `JobSpecFilter`, `QueueFilter` and `WebhookFilter` gain
  `project: Option<ProjectId>`. The project is matched on watches too.
- **Client:**
  - `client.project(p)` returns a scoped handle with `jobs()`, `job_specs()`, `queues()` and
    `webhooks()` on the nested routes.
  - `client.jobs()` and the other unscoped handles stay for reads by id and flat lists.
  - `client.projects()` is the project CRUD handle.
- **Breaking:** scripts and webhook URLs move to the nested routes. That includes
  `.ci/metor_ci.py`, the example jobs, the k8s `github/` overlay's webhook URL and the docs.

## 6. CLI (D167)

- **Picking a project:** `-p/--project`, else `$METOR_CI_PROJECT`, else `project` in the CLI
  config, else `default`. The fallback to `default` is the CLI's convenience; the API has none.
- **Commands:**
  - `project list|get|create|delete`.
  - Every list prints a PROJECT column when it covers every project (`--all-projects`).

## 7. GUI (D166)

- **Selector:** it replaces the "metor-ci" label at the top of the sidebar, showing the current
  project with a chevron. Its menu lists:
  - the projects, with a check on the current one;
  - **All projects**;
  - **New project…**, for admins.

  The rail (collapsed sidebar) shows the project's initial.
- **Routes:** project pages move under **`/projects/{p}/…`**: `/projects/{p}` (Home), `/jobs`,
  `/jobs/{id}`, `/specs[/{name}[/runs/{n}]]`, `/webhooks[/{name}]` and `/queues[/{name}]`.
  - Switching project keeps the page type, such as Specs to Specs.
  - A detail page (one spec or job) goes to the list instead.
- **All projects:** Home and Jobs only, at `/all` and `/all/jobs`. Rows get a project badge.
- **Server pages:** **Runners**, **Access** and **Settings** stay at `/runners`, `/access` and
  `/settings`, under a "Server" heading in the sidebar.
- **Remembering:** the last project is kept in settings, and `/` opens it, or `default` the
  first time.
- **Old links:** a job's id has one project, so `/jobs/{id}` redirects to its project's page.
  Old name routes such as `/specs/release` are gone.
- **Project page:** `/projects/{p}/settings` shows the project's description and metadata,
  editable by admins.
- **Links:** the nearest-repo chain (plan 16) gains the project: object, job, run, spec, then
  project.

## 8. Milestones

| # | Scope |
|---|---|
| P1 | Types: `Project`, envelope `project`, refs, filters, codes. Migration: `project_id`, `default`, name index. Server create paths and cross-project checks. |
| P2 | Nested routes, `/hooks/{p}/{name}`, removal of the flat name and create routes, flat lists with `?project=`, client `projects()` and `project(p)`, watches. Moving `.ci/`, examples and docs to the new routes. |
| P3 | `METOR_CI_PROJECT` in tasks. CLI: `--project` chain, `project` commands, PROJECT columns. |
| P4 | GUI: selector, `/projects/{p}/…` routes, All view, server section, project settings page, badges. |

## Implementation notes

P1–P4 are built on `projects`, rebased onto `main` after PR #13 (the sqlx migration).

- **Routes:** the user chose nested routes with no default ones; `default` is reached at
  `/projects/default/…` like any other project. Webhook URLs configured before projects need
  updating to `/hooks/default/{name}`.
- **A name on a flat route** fails with `project_required` rather than not found, so a script
  still using the old routes learns why.
- **One router, mounted twice:** the job, spec, webhook and queue routes are mounted flat and
  under `/projects/{project}`. A `Scope` extractor reads the project from the path; flat routes
  have none. Log routes stay flat, by job id. The project item routes use the same `{project}`
  parameter, since the router can't have two names at one position.
- **Names:** project names follow the other names' rule, `[a-z0-9][a-z0-9_.-]{0,62}`, not all
  digits and not `watch`, rather than the plan's narrower one.
- **Who changes projects:** `project` is an access-like resource, so rights can't grant changes
  to it; only admins create, update and delete. Every role may read and watch projects.
- **Deleting:** the empty check runs under the project's row lock, and inserts into the project
  take a key-share lock on that row through the foreign key, so nothing slips in between.
- **`project/name` references** are a CLI convenience (`spec get|run|rerun|runs|revisions`).
  Request bodies take bare names, looked up in the route's project, or ids. An id in another
  project fails with `cross_project`.
- **Tests and tools:** `model::job::create` creates in `default`, a shorthand for tests.
- **Client:** `Client::project(p)` returns a `ProjectApi` with `jobs()`, `job_specs()`,
  `queues()` and `webhooks()` on the nested routes; `Client::projects()` is the CRUD handle.
  `hook_url` and `Api<Webhook>::deliver` take the project.
- **Runner:** at each task start it reads the job's project name with a new
  `ControlPlane::project`. A failed read logs and goes on without `METOR_CI_PROJECT`.
- **CLI:**
  - `job list` lists the current project's jobs; `--all-projects` spans every project with a
    PROJECT column. The other lists are always the current project's.
  - `project list` marks the current project with `*`.
  - `project create` takes `-m KEY=VALUE` metadata. There is no `project update` yet.
  - `config show` reports the project and where it came from.
- **GUI:**
  - The root resolves the project a URL names before it builds a page, into a `Here` global;
    pages read it when they open their stores.
  - Stores stay on the flat routes with the `project` filter, so the store keys and watches
    need no change. Calls by name, such as a spec's runs, go through `Here::api`.
  - Unprefixed `/`, `/jobs` and `/jobs/{id}` redirect into the last project. Other unprefixed
    project pages show not found. A job page opened under another project moves to its own.
  - In the All view, rows carry a project badge, a folder glyph and the name. Opening a run or
    a queue entry from it switches to that project.
  - The selector's menu also has **Project settings**. That page edits the description; the
    metadata shows read-only.
  - Collapsed, the sidebar shows the project's initial at the top and the collapse toggle at
    the bottom of the rail.
  - Runners, Access and Settings sit under a "Server" heading at the bottom of the sidebar.
- **Not done:** editing project metadata in the GUI or the CLI after creation.
