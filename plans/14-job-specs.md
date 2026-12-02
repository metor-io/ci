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

### S1 (Starlark), as built

- **Crate:** `metor-ci-starlark`, on starlark-rust 0.14.3. Only the server and the CLI depend on
  it; the input types and `check_args` live in `metor-ci-types::spec`, so the GUI can use them.
- **Dialect:** Standard Starlark, plus:
  - type annotations checked at run time;
  - keyword-only arguments;
  - f-strings;
  - `load()` off.

  Library extensions: `struct`, `json` (`encode` and `decode`), `map`, `filter`, `partial`,
  `typing` and `print`. `print` output is collected and returned with a run.
- **Limits** (`Limits::SPEC` and `Limits::EXPR`):

  | | Ticks | Heap | Wall clock |
  |---|---|---|---|
  | Spec programs | 10 M | 64 MiB | 2 s |
  | `when` and `args` | 100 k | 8 MiB | 250 ms |

  The wall-clock limit is a `set_check_cancelled` deadline. In debug builds the runaway test hits
  the deadline before the tick limit; either way the error is `spec_limit`.
- **Values:** `job()`, `task()`, selectors and input descriptors are immutable Rust values.
  - A job holds its tasks and children by value. Its `depends_on` on another `job()` is a key
    from a process-wide counter.
  - The output renumbers the keys 0… in tree order, so the stored output doesn't depend on what
    ran before.
  - Returning the same job twice is `bad_spec_output`.
  - A job can't name its own ancestor in `depends_on`: values are immutable, and a parent is
    built after its children. The ancestor check in `renumber` stays as a guard.
- **Reading inputs** (D141): `main`'s documentation gives each default's repr. An input
  descriptor's repr is `input(<json>)`, which is parsed back. The only parameter allowed
  without an input default is `ctx`.
- **Payloads:** a JSON object comes in as a `Data` value, which supports:
  - `x.f` and `x["f"]`, with a missing field an error;
  - `"f" in x`, `len` and `getattr(x, "f", default)`.

  Arrays become lists.
- **Builtins added for S3:** `shell_quote(s)`, replacing the old jinja `sh` filter, plus
  `eval_args` and `eval_identity_when`. GitHub's form-encoded `payload=` is read with
  `json.decode(body.payload)`.

### S2 (server), as built

- **Spec objects:** `job_spec` is a new object type and DB enum value, added by migration
  000007. The server owns `inputs` and `revision`. A PUT that changes the program bumps the
  revision and saves the new program in `job_spec_revisions`. Unchanged program and description
  is a no-op.
- **Run numbers:** runs live in `job_spec_runs` with their arguments, output, trigger,
  `created_by`, job ids and `rerun_of`. There is no counter table: a run takes
  `pg_advisory_xact_lock(spec id)`, then `max(number) + 1`, within its own transaction.
  - An advisory lock, because a row lock on the spec would break the ascending lock order
    against the token's job.
  - A failed run takes no number.
  - `main` runs on the blocking pool inside that transaction, so `ctx.run.number` is the
    run's number.
- **Creating the jobs:** `create_tree` uses Kahn's algorithm over parent and `after` edges, in
  tree order. Each job goes through `job::create_in` as `Actor::Server`, with `parent` and
  `depends_on` filled from the ids created so far, and `Origin` gains `spec_run`.
  - `Tx::restart_lock_order` lets a run lock rows it just inserted. Those are invisible to
    other transactions, so the debug lock-order check is reset before each create.
  - **A job with a queue may not have children or dependents in its run.** It may wait as a
    queue entry, which has no id yet. Queue entries carry `spec_run`, so the job they pop into
    keeps it. The plan's "the rest of the tree is created when the root is popped" is not
    built.
- **Rights:** the Datalog policy lets users and job-scoped runners `run` a `job_spec`. A job
  token's block also allows `run` on `job_spec`; tokens minted before this change don't.
  `run` can only be granted on `job_spec`.
- **Endpoints:** `GET /job_specs/{ref}/runs[?before&limit]`, `…/runs/{n}`,
  `…/revisions`, and `POST /job_specs/check`, which evaluates with `run.number = 0` and
  creates nothing.
- **Jobs:** `Job.spec_run` (skipped when absent, so existing fixtures are unchanged). The new
  `JobFilter.spec` and `spec_run` use the index `objects_job_spec_run`, from migration 000008.
- **Codes:** 1031–1033 and 3023–3024, as planned, plus 1034 `unknown_spec` and 3025
  `spec_in_use`, both from S3.

### S3 (webhooks and expressions), as built

- **Webhooks** (D132): `{spec, args, when, verify, body_format}`.
  - The spec is resolved to an id on create and update; an unknown one is 1034. `when` and
    `args` are checked to parse (1024).
  - A delivery evaluates `when`, then `args`, on the blocking pool with `Limits::EXPR`, then
    runs the spec through the same code as `POST …/runs`, with trigger
    `webhook {webhook_id, delivery_id}`.
  - The run's jobs get `Trigger::Webhook`, so `?webhook=` still finds them.
  - The delivery is recorded after the run commits, with `run_number` and the first job; it
    used to be recorded inside the job's transaction.
- **Delivery outcomes:**

  | What happened | Outcome |
  |---|---|
  | `when`, `args` or the program failed | `render_failed` (3017) |
  | Bad arguments or invalid jobs | `invalid` |
  | The spec ran | `created`, with `run` |

  `HookResponse` and `Delivery` gain `run`.
- **Deleting a spec:** refused with 3025 while webhooks run it.
- **Migration 000009** logs each jinja webhook (`payload ? 'job'`) at WARN, deletes it, and
  adds `webhook_deliveries.run_number` (D128).
- **minijinja is gone:**
  - `metor-ci-types::template` keeps the delivery context, body parsing and
    `GrantResolution::resolve`. That function now takes the `when` evaluator as an argument;
    the server and CLI pass `metor_ci_starlark::eval_identity_when`.
  - A role binding's `when` is checked to parse on save, and its error joins the validation
    errors in one 422.
  - Webhook validation no longer needs the `template` feature.
  - 1025 `webhook_parent` is unused now but stays registered.
- **CLI:**
  - `webhook test` evaluates `when` and `args` locally, then runs the webhook's spec locally
    and prints the arguments and the job tree.
  - The unquoted-interpolation warning is gone; `shell_quote` is explicit now.
  - `CliError::Starlark` maps each kind of evaluation error to its code, with exit code 7.
- **Example:** `example/k8s/github` gains `github.star`, and `webhook.toml` is now a trigger.
  A starlark-crate test runs both against push, ping, fork and tag payloads.

### S4 (client, CLI, docs), as built

- **Client:** `job_specs()`, with `run`, `rerun`, `runs`, `spec_run`, `revisions` and `check`
  on `Api<JobSpec>`.
- **CLI commands:**
  - `spec list|get [--program]|apply -f [--name] [--description]|delete`.
  - `spec run NAME -a k=v [--follow|--wait]` and `spec rerun NAME N [--latest]`.
  - `spec runs NAME [--limit --before]` and `spec revisions NAME [--show N]`.
  - `spec check -f FILE -a k=v` evaluates locally and never calls the server.
- **`apply`:** checks the program locally, then creates the spec or replaces the program of
  the one with that name. The name defaults to the file's stem.
- **Prompts** (D144): `cliclack`'s select, multi-select, confirm and input. A text field is
  checked as it's typed with `Input::check`. Arguments go through `check_args` locally first,
  so problems show as 1032 with exit code 7 before anything is sent.
- **`--follow` and `--wait`:** apply to the run's top-level jobs (those whose parent isn't in
  the run). Parents wait for their children (D116), so these cover the tree. `--follow` with
  one top-level job follows its logs; anything else waits for all of them with `job wait`'s
  helper.
- **Docs:** `docs/starlark.md` covers the language, inputs, `ctx`, the builtins and the
  expression contexts. `example/specs/release.star` and a new section 7 in `example/README.md`.
- **Tests:** e2e `db_spec_commands` covers apply, get, the missing-input error without a
  terminal, run, runs, apply of revision 2, rerun with `--latest`, revisions `--show`, check
  and delete.

### S5 (GUI), as built

- **Navigation:** a **Specs** sidebar entry (icon `Play`) right after Jobs. Routes `/specs` and
  `/specs/{name}`; the page also accepts an id. The key chord `g p` opens it.
- **Specs list** (`views/specs/list.rs`): a table of name (a link), revision, inputs and
  description, kept live by a `Scope::All(JobSpecFilter)` store. The client-side store
  matching gained `JobSpecFilter`, and `JobFilter.spec` and `spec_run`.
- **Spec page** (`views/specs/page.rs`):
  - The header shows the name, revision, description and inputs, with required ones starred,
    and a **Run…** button.
  - Tabs:
    - **Runs:** loaded with `runs(limit 50)` and reloaded after a run from the dialog. Each
      row shows the number (linking to the run's first job), when, revision, trigger or who
      ran it, args, job count and "again of #n".
    - **Program.**
    - **Revisions:** loaded when the tab opens, with a button per revision showing its
      program.
  - Runs aren't live: no watch exists for them.
- **Run dialog** (`views/specs/run_dialog.rs`): a `Modal`, built from `spec.inputs`.
  - **Controls:**
    - text field for strings and numbers;
    - true/false buttons for a boolean;
    - a wrapping row of option buttons for a choice;
    - the same, toggling, for choices.

    Multi-line strings get the one-line field; the GUI has no text area yet.
  - **Starting values:** always the defaults (D143). Each field shows its name, kind,
    "required" and description.
  - **Checking:** every field is checked with `Input::check` on change and on Run. An emptied
    string with a default sends `""`; an emptied number sends nothing, so its default applies.
  - **Run:** `DialogButton` has no disabled state, so Run checks the fields first and sends
    nothing while one fails. A server error shows as a banner. On success it opens the run's
    first job and the page reloads its runs.
- **Job page:**
  - A **Run** field links to the spec and names the run (`release #3`), by spec id while the
    specs store loads.
  - For a spec job, **Re-run** replays the whole run (D135) and **Re-run with latest**
    re-evaluates. Other jobs are copied as before (D76).
- **Tests:** `specs_run_from_a_dialog_built_from_their_inputs` covers the list, the page, both
  field problems at once, fixing them, picking a choice, running, the new job's run and args,
  and the page listing run #1.
- **Not done:** jobs table rows don't show `release #3` (the plan's "job rows"). The header
  does.

### Children join their parent's run (D169)

A run's page showed only the jobs its program created, so for the `github` spec it showed the
root job and none of the build jobs `.ci/pipeline.py` creates under it. Jobs created with a job
token had no `spec_run`. Job creation now copies the parent's `spec_run` when the request has
none, including for queued entries. The run page needed no change: its graph and Jobs tab
already read `?spec=&spec_run=`, and the Jobs tab already lists only top-level jobs. Jobs
created before this have no run and are not backfilled.
