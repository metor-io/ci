# Plan 14: JobSpecs and Starlark

A **JobSpec** is a named, versioned Starlark program that builds jobs. People, webhooks and
parent jobs run it with typed arguments. Each run gets a number per spec (`build-ci #142`), and
can be re-run exactly or re-evaluated with the latest version. **Starlark replaces minijinja
everywhere**: in spec programs, in webhook `when` and `args`, and in role binding `when`.

Decisions: D127–D144 (D141 amends D133). The research behind them surveyed Buildkite, GitHub Actions, GitLab,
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
    /// From `main`'s defaults, read on save (D141).
    pub inputs: Vec<Input>,
    /// The program's current version number, 1, 2, 3, …
    pub revision: u32,
    pub runs: u64,
}
pub struct Input {
    pub name: String,
    pub kind: InputKind,
    /// `None` means required.
    pub default: Option<serde_json::Value>,
    pub description: Option<String>,
}
pub enum InputKind {
    String { multiline: bool, pattern: Option<String> },
    Integer { min: Option<i64>, max: Option<i64> },
    Number { min: Option<f64>, max: Option<f64> },
    Boolean,
    Choice { options: Vec<String> },
    /// Zero or more of `options`.
    Choices { options: Vec<String> },
}
```

**Declaring inputs (D141).** Each input is a parameter of `main` whose default is an input
builtin:

```python
def main(
    env = choice(["staging", "prod"], default = "staging", description = "Where to deploy"),
    ref = string("main", description = "Branch or tag to build"),
    platforms = choices(["linux", "macos", "windows"], default = ["linux"]),
    shards = integer(4, min = 1, max = 16),
    dry_run = boolean(False, description = "Print the plan without deploying"),
    notes = string(None, multiline = True),
    ctx = None,
):
    ...
```

- `string(default, …)`, `integer`, `number`, `boolean`, `choice(options, …)` and
  `choices(options, …)` return input descriptors.
- `default = None` makes an input required, except for a boolean. A parameter without a
  descriptor default is refused on save, apart from `ctx`.
- At run time `main` is called with plain values, filled from the defaults and checked by one
  function, `Input::check`:
  - the kind;
  - membership in `options`;
  - `min` and `max`;
  - a full match of `pattern`, via the `regex` crate.

  The GUI dialog, the CLI prompts, the API and webhooks all use that same check, so a bad
  value is refused the same way everywhere, with 1032 `bad_args` listing each input that
  failed.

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
  1. Check the args against the inputs with `Input::check`. A mismatch is 422 `bad_args`,
     listing each input that failed.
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
- `args` must return a dict. Its values go through `Input::check`, like any other run's
  (D144); a failure records the delivery as failed with the inputs it failed on.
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
  - When stdin is a terminal, `spec run` **prompts** for required inputs that `-a` left out
    (D144): a picker for a choice, a toggle list for choices, y/n for a boolean, and a check
    on each answer. Without a terminal, a missing input is `bad_args`.
  - `spec get` lists the inputs with their kinds, defaults, options and descriptions.
  - `spec check -f x.star`, which evaluates locally with sample args and prints the tree.
  - In a task, `spec run` creates the tree under the task's job.
- **GUI:**
  - A **Specs** sidebar section with a list of specs and their last run.
  - A spec page with runs, the program (read-only, with revisions and a diff), and its
    webhooks.
  - A **Run dialog** (D142, D143), a `Modal` generated from the inputs:
    - one row per input, with its name, its description as help text, and a control by kind;
    - controls: a text field (or a multi-line area), a number field with its bounds, a
      checkbox, a dropdown (`selector`), and a toggle list for choices;
    - required inputs are marked;
    - it always opens on the defaults;
    - each field is checked with the same rules as the server, and Run stays disabled until
      every field passes;
    - the server's `bad_args` details land on the matching fields;
    - on success it opens the new run's root job.

    The dialog uses the inputs from `derived`, so the GUI never runs Starlark.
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
