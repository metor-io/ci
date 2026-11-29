# Plan 14: JobSpecs and Starlark

A **JobSpec** is a named, versioned Starlark program that builds jobs. People, webhooks and
parent jobs run it with typed arguments. Each run gets a number per spec (`build-ci #142`), and
can be re-run exactly or re-evaluated with the latest version. **Starlark replaces minijinja
everywhere**: in spec programs, in webhook `when` and `args`, and in role binding `when`.

Decisions: D127–D140. The research behind them surveyed Buildkite, GitHub Actions, GitLab,
Tekton, Argo and others: per-constructor numbering, trigger kept separate from constructor,
and runs that snapshot what they ran.

## 1. The language (D127, D139)

- **Crate:** `starlark` (starlark-rust 0.14), in a new crate **`metor-ci-starlark`**. Only the
  server and the CLI depend on it; the CLI uses it to check programs locally. It stays out of
  `metor-ci-types`, so the GUI's wasm bundle doesn't grow.
- **Dialect:** standard Starlark with type annotations, checked at load. No `load()` (D134).
- **No outside world:** no I/O, no clock, no randomness, and `print` goes to the run's
  evaluation log. Running the same version with the same args always gives the same jobs.
- **Limits:** a step budget (`max_steps`, default 10 M) and a heap cap (default 64 MiB), plus
  a wall-clock backstop of 2 s on the blocking pool. Exceeding any of them fails the run with
  a clear error.
- **Builtins** (doc-commented and listed in `docs/starlark.md`):
  - `job(name, tasks, depends_on=[], children=[], runner=None, allow_failure=False, queue=None)`
    returns a `Job` value.
  - `task(id, cmds, depends_on=[], env={}, name=None, timeout=None, allow_failure=False)`.
  - `runner.exact(k, v)`, `runner.contains(k, v)`, `runner.all(...)`, `runner.any(...)`.
  - `json.encode` / `json.decode`, `struct`, and the standard library.
- **Values from outside:** payloads, claims and contexts come in as read-only values that
  allow both `x.field` and `x["field"]`. A missing field is an error, and
  `getattr(x, "f", default)` and `x.get("f")` read optional ones.

## 2. JobSpec (D131, D133, D138)

```rust
pub struct JobSpec {
    pub description: Option<String>,
    /// The Starlark program. It must define `main(...)` returning a job or a list of jobs.
    pub program: String,
}
pub struct JobSpecDerived {
    /// From `main`'s typed signature, read on save.
    pub params: Vec<Param>,
    /// The program's current version number, 1, 2, 3, …
    pub revision: u32,
    pub runs: u64,
}
pub struct Param { pub name: String, pub ty: ParamType, pub default: Option<Value>, pub required: bool }
pub enum ParamType { Str, Int, Bool, Float, List(Box<ParamType>), Any }
```

- **Validation on save:** the program parses and type-checks; `main` exists; every parameter
  has a supported annotation; and defaults evaluate. A failure is 422 `spec_invalid`, with the
  line and column.
- **History:** every saved `program` goes into a `job_spec_revisions(spec_id, revision,
  program, saved_at, saved_by)` table, and `derived.revision` points at the newest.
  `GET /job_specs/{ref}/revisions[/{n}]` reads them.
- **Context:** `main`'s parameters are the args. A program can also accept a `ctx` keyword,
  which carries `ctx.spec {name, revision}`, `ctx.run {number}` and `ctx.trigger` (manual,
  webhook delivery or parent job).

## 3. Runs (D130, D135, D136, D137)

- `POST /job_specs/{ref}/runs {args, queue?}` returns `201 {number, jobs: [ids]}`, or `202`
  when the root job was enqueued.
- **Steps:**
  1. Check the args against `params`. A mismatch is 422 `bad_args`, listing each problem.
  2. Evaluate the program; an error is 422 `spec_failed`.
  3. Validate the tree: every job and task as at create, `depends_on` between jobs of the
     program resolved to ids, and no ancestor cycles (1030).
  4. In one transaction, take the next number from `spec_counters` and record the run in
     **`job_spec_runs(spec_id, number, revision, args, output jsonb, trigger, created_by,
     created_at)`**.
  5. Create the jobs. Each records `spec_run: {spec, revision, number}`. Children get
     `parent`, and a job token's run puts the tree under its own job.
- **Queues:** each job may name a queue, as a create would. A root job joins its queue, and
  the rest of the tree is created when the root is popped (D88). The number exists at
  request time either way.
- **Re-run:** `POST /job_specs/{ref}/runs/{n}/rerun` replays `output` under a new number.
  `…/rerun?latest=true` evaluates the newest revision with the stored args.
- **Rights:** op **`run`** on **`job_spec`** with name globs (D137).
  - Users and admins may run every spec; job tokens may run specs.
  - `create/update/delete job_spec` is admin, like webhooks.
  - Running needs no `create job`: the program fixes what gets created.

## 4. Webhooks become triggers (D132, D128)

```rust
pub struct Webhook {
    pub provider: ..., /* auth as today */
    /// Starlark expression over the delivery; false skips it (200 skipped).
    pub when: Option<String>,
    pub spec: Ref<JobSpec>,
    /// Starlark expression over the delivery giving the args dict, e.g.
    /// `{"ref": body.ref, "sha": body.after}`.
    pub args: Option<String>,
}
```

- The delivery context is unchanged from D92: `body`, `query`, `headers`, `webhook` and
  `delivery`.
- A delivery runs the spec with `ctx.trigger = webhook{id, delivery}`.
- `delivery.job` is replaced by `delivery.run {spec, number}`.
- `metor-ci webhook test` evaluates `when` and `args` locally against a sample payload, and
  checks them against the spec's params.
- **Migration (D128):** the webhook payload changes shape (`job` goes, `spec` and `args`
  arrive), so a server migration deletes existing webhooks. Before deleting, it logs each one
  at WARN as JSON so it can be recreated. Their secrets go with them. `example/k8s/github`
  and its README move to the new shape.

## 5. Role binding `when` (D127)

The expression is now Starlark, over `claims`, `email`, `groups` and `subject`. It is checked
on save (1024 `template_syntax`, with the hint now naming Starlark) and evaluated at sign-in
with a tiny step budget. Stored expressions aren't converted. One that no longer parses makes
its binding never match, which is safe because `when` only narrows. `/healthz` and
`role-binding list` flag such bindings.

## 6. Client, CLI, GUI

- **Client:** `job_specs()` CRUD and watch, plus `run(spec, args)`, `rerun`, `revisions`.
- **CLI:**
  - `metor-ci spec apply -f build-ci.star [--name] [--description]` creates or updates by name.
  - `spec list|get|delete`, and `spec run NAME -a k=v … [--follow|--wait]`.
  - `spec rerun NAME N [--latest]`, `spec revisions NAME`.
  - `spec check -f x.star`, which evaluates locally with sample args and prints the tree.
  - In a task, `spec run` creates the tree under the task's job.
- **GUI:**
  - A **Specs** sidebar section with a list of specs and their last run.
  - A spec page with runs, a **Run** form generated from `params`, the program (read-only,
    with revisions and a diff), and its webhooks.
  - Job rows and headers show `build-ci #142`, and a job's page links to its spec run.
  - "Re-run" on a spec job offers replay and "with latest".
- **Jobs list filter:** `JobFilter.spec` and `spec_run`.

## 7. Error codes (to allocate)

| Code | Name | HTTP |
|---|---|---|
| 1031 | spec_invalid | 422 |
| 1032 | bad_args | 422 |
| 1033 | bad_spec_output | 422 |
| 3023 | spec_failed | 422 |
| 3024 | spec_limit | 422 |

## 8. Milestones

| # | Scope |
|---|---|
| S1 | `metor-ci-starlark`: evaluator, builtins, values, limits, signature reading, tests |
| S2 | Types and server: JobSpec object, revisions, counters, runs, re-runs, rights, fixtures |
| S3 | Webhooks as triggers, Starlark `when` for webhooks and bindings, migration; minijinja removed |
| S4 | Client and CLI (`spec …`), the k8s/github example and docs |
| S5 | GUI: Specs section, Run form, run labels |

## Implementation notes
