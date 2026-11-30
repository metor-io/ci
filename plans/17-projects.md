# Plan 17: Projects

Everything in metor-ci shares one namespace today: one `release` spec, one `deploy` queue, and
access that is server-wide. A **project** groups jobs, specs, webhooks and queues, gives them
their own names, scopes access, and lets a team bring its own runners. In the GUI, a selector
in the top left picks the project you work in.

Decisions: D159 (membership), D160 (names), D161 (project object), D162 (crossing), D163
(runners), D164 (access), D165 (API), D166 (GUI), D167 (CLI), D168 (plan shape).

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
- **`default`:** a built-in project created by the migration, which can't be deleted.

## 2. Membership and names (D159, D160, D162)

- **Envelope:** every object envelope gains `project: Option<ProjectId>`.
  - **Always set:** jobs, specs, webhooks and queues (D159).
  - **Optional:** runners, which are global when it is unset (D163).
  - **Never set:** identity providers, role bindings, sessions and projects, which sit above
    projects.
- **Storage:** `objects.project_id bigint REFERENCES objects(id)`. The unique name index
  becomes `(type, coalesce(project_id, 0), name) WHERE type <> 'job'`, so names are unique
  within a project (D160). The migration:
  - creates `default`;
  - sets every job, spec, webhook and queue's `project_id` to it;
  - leaves runners global.
- **Refs:**
  - `Ref<T>` gains a project-qualified form: `project/name`.
  - A bare name means the current project: the route's, the CLI's, or `default` on the old
    routes.
  - Ids stay global.
- **Staying in one project (D162):** every reference stays within its project, and a reference
  to another project fails with a new code, `cross_project`, naming the field.
  - A child job inherits its parent's project.
  - A job's `depends_on`, its `queue`, and a spec run's jobs are in the spec's project.
  - A webhook's spec is in its own project.
  - A job token creates jobs and runs specs only in its job's project.

## 3. Runners (D163)

- **Token:** a runner's project comes from its token. `auth token mint --role runner --project
  P` adds a `project(P)` fact. The runner reports its project at registration, and the server
  checks it against the token.
- **Claims:**
  - A **global** runner, the default, claims jobs from any project.
  - A **project** runner claims only its project's jobs.
  - Selectors still apply on top.
  - The claim query gains `project_id IS NULL OR …`, and the server refuses a claim across
    projects.
- **Job tokens:** they carry their job's project.

## 4. Access (D164)

- **Grants:** a role binding's role and each right gain an optional **`project`**, a glob over
  project names.
  - `{role: user, project: "flight-*"}` makes the subject a user in those projects only.
  - `{op: run, resource: job_spec, project: "ci"}` lets them run any spec in `ci`.
  - Unscoped grants keep meaning every project.
- **Facts:**
  - A request on a project object adds a `project($name)` request fact.
  - Sign-in turns scoped grants into `role_in(role, project_regex)` and
    `right(resource, op, name_regex, project_regex)` facts, and the policy gains matching
    rules.
  - Unscoped grants keep today's facts, so existing tokens keep working.
- **Lists:**
  - Lists and watches without a `project` return only objects in projects the caller may read.
  - The server filters each list by the projects the token's facts allow; for admins and
    unscoped readers that is every project.
- **Admins:** server admins stay server-wide. Per-project admins are deferred.

## 5. API (D165)

```
GET/POST  /api/v1/projects                     project CRUD; {name} routes for get/put/delete
POST      /api/v1/projects/{p}/jobs            create, list (also /jobs?project=p)
*         /api/v1/projects/{p}/job_specs[/{name}[/runs[/{n}[/…]]]]
*         /api/v1/projects/{p}/webhooks[/{name}[/…]]
*         /api/v1/projects/{p}/queues[/{name}[/…]]
GET       /api/v1/projects/{p}/{type}/watch    watches scoped to the project
POST      /hooks/{p}/{name}                    webhook deliveries
```

- **Flat routes:** `/jobs/{id}` and the other flat routes keep working by id. Flat lists and
  watches take `?project=` and, without it, cover every project you can read.
- **Old routes:** the flat create and name routes (`POST /jobs`, `/job_specs/release`,
  `/hooks/{name}`) keep meaning the `default` project, so existing scripts and GitHub webhook
  URLs keep working.
- **Filters:** `JobFilter`, `JobSpecFilter`, `QueueFilter`, `WebhookFilter` and `RunnerFilter`
  gain `project: Option<ProjectId>`. The project is matched on watches too.
- **Client:**
  - `client.project(p)` returns a scoped handle with `jobs()`, `job_specs()`, `queues()` and
    `webhooks()` on the nested routes.
  - `client.jobs()` and the other unscoped handles stay flat.

## 6. CLI (D167)

- **Picking a project:** `-p/--project`, else `$METOR_CI_PROJECT`, else `project` in the CLI
  config, else `default`.
  - The runner sets `METOR_CI_PROJECT` in every task to its job's project.
  - So `job run`, `spec run` and `meta` inside a task stay in the task's project.
- **Commands:**
  - `project list|get|create|delete`.
  - `auth token mint --role runner --project P`.
  - Every list prints a PROJECT column when no project is chosen.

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
- **Runner pages:** show each runner's project or "global".
- **Remembering:** the last project is kept in settings, and `/` opens it.
- **Old links:** a job's id has one project, so `/jobs/{id}` redirects. Old name routes such as
  `/specs/release` mean `default`.
- **Project page:** `/projects/{p}/settings` shows the project's description and metadata,
  editable by admins, and its runners.
- **Links:** the nearest-repo chain (plan 16) gains the project: object, job, run, spec, then
  project.

## 8. Milestones

| # | Scope |
|---|---|
| P1 | Types: `Project`, envelope `project`, refs, filters, codes. Migration: `project_id`, `default`, name index. Server create paths and cross-project checks. |
| P2 | Nested routes, `/hooks/{p}/{name}`, flat-route defaults, client `project(p)` handles, watches. |
| P3 | Runners: token `project` fact, registration check, claim filtering; job tokens and `METOR_CI_PROJECT`. |
| P4 | Access: project-scoped roles and rights, request facts, list filtering by readable projects. |
| P5 | CLI: `--project` chain, `project` commands, PROJECT columns. |
| P6 | GUI: selector, `/projects/{p}/…` routes, All view, server section, project settings page, badges. |

## Implementation notes

- **`/hooks/{name}` keeps meaning `default`**, so webhooks configured on GitHub before projects
  keep working. New URLs are `/hooks/{p}/{name}`.
