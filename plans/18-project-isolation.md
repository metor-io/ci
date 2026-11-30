# Plan 18: Project isolation

Plan 17 gives projects their own names, but every runner still claims every project's jobs
and every grant covers every project. This plan makes a project a boundary: runners can belong
to one project, and access can be granted per project.

Decisions: D163 (runners), D164 (access). It builds on plan 17 and is not yet broken into
milestones; the sections below are the decisions made while planning plan 17, kept for when
this plan is picked up.

## 1. Runners (D163)

- **Envelope:** runners gain the optional `project` that plan 17 left unset. None means
  **global**, the default.
- **Token:** a runner's project comes from its token. `auth token mint --role runner --project
  P` adds a `project(P)` fact. The runner reports its project at registration, and the server
  checks it against the token.
- **Claims:**
  - A **global** runner claims jobs from any project.
  - A **project** runner claims only its project's jobs.
  - Selectors still apply on top.
  - The claim query gains `project_id IS NULL OR …`, and the server refuses a claim across
    projects.
- **Job tokens:** they carry their job's project as a fact, so the policy (not only plan 17's
  consistency check) keeps them in it.
- **Filters and pages:** `RunnerFilter` gains `project`; runner pages show each runner's
  project or "global", and a project's settings page lists its runners.

## 2. Access (D164)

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
  - Flat lists and watches return only objects in projects the caller may read.
  - Objects in unreadable projects are not found (404), not forbidden, so ids don't reveal
    what exists.
- **Admins:** server admins stay server-wide. Per-project admins are deferred.

## 3. Open questions

- Whether project-scoped roles alone are enough at first, deferring the per-right project glob.
- Whether user tokens can be bound to a single project, as runner tokens are.
