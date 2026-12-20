# Starlark in metor-ci

metor-ci uses [Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md), a
Python-like configuration language, in three places:

- **Spec programs**: `main()` returns the jobs created by a spec run.
- **Webhook `when` and `args`**: determine whether a delivery triggers the spec and build its
  input arguments.
- **Role binding `when`**: filter which authenticated identities match a role binding.

All Starlark code executes on the server, independent of any client or runner environment.

## The language

Standard Starlark with the following extensions and constraints:

- **Supported:** runtime-checked type annotations, keyword-only arguments, and f-strings.
- **Not supported:** `load()`. Each program must be self-contained.
- **Deterministic and sandboxed:** no filesystem, network, clock, or randomness access. The
  same program and arguments always produce the same output.
- **Limits:**

  | | Steps | Memory | Time |
  |---|---|---|---|
  | Spec programs | 10 million | 64 MiB | 2 s |
  | Expressions | 100,000 | 8 MiB | 250 ms |

  Programs that exceed these limits fail with `spec_limit` (`MCI-3024`).
- **Available builtins:** `struct`, `json.encode`/`json.decode`, `map`, `filter`, `partial`,
  and `print`. In spec programs, `print()` output is displayed by `spec run` and `spec check`.

## Spec programs

A spec program must define `main`. Every parameter of `main` (except the optional `ctx`)
declares an **input** via its default value:

```python
def main(
        ref = string("main", description = "Branch or tag"),
        platforms = choices(["linux", "macos"], default = ["linux"]),
        shards = integer(4, min = 1, max = 16),
        env = choice(["staging", "prod"], default = "staging"),
        dry_run = boolean(False),
        ctx = None):
    ...
    return [job(...), ...]
```

### Inputs

`main` receives plain values. The server extracts input definitions when the spec is saved and
uses them to power the web Run dialog, interactive `spec run` prompts, and server-side argument
validation.

| Builtin | Value | Options |
|---|---|---|
| `string(default, description, multiline, pattern)` | a string | `pattern` must match the whole value |
| `integer(default, description, min, max)` | an int | |
| `number(default, description, min, max)` | a float | |
| `boolean(default, description)` | a bool, defaulting to false | |
| `choice(options, default, description)` | one of `options` | |
| `choices(options, default, description)` | a list from `options` | |

A `default` of `None` makes an input required, except for a boolean. On the command line,
pass every value as text with `-a NAME=VALUE`, and choices as `a,b`.

### Inputs that depend on each other

Give `main` one parameter, `form(function)`, when what you need to ask depends on what was chosen:

```python
def flash_form(v):
    fields = {"bench": choice(["bench-a", "bench-b"], default = "bench-a")}
    if v.bench == "bench-a":
        fields["voltage"] = number(3.3, max = 5)
    else:
        fields["slot"] = choice(["left", "right"])
    return fields

def main(v = form(flash_form), ctx = None):
    ...  # v.bench, then v.voltage or v.slot
```

- **The function runs again after every change** and returns the fields to show, as a dict of names to
  inputs. A choice can add fields, or change another field's options, limits or default.
- **`v` in the form function** has the current values, with defaults filled in. A field with no valid
  value yet, or that the form doesn't show, is `None`. Every field is `None` the first time, so write
  `(v.hours or 0) > 8`, not `v.hours > 8`.
- **`v` in `main`** has the checked values of exactly the fields that show. Reading another one is an
  error.
- **The form function sees nothing else:** no `ctx`, and what it prints is dropped. It must settle: one
  that hides a field because of that field's own value is refused.
- **Hidden fields aren't sent.** The GUI remembers what was typed in them. On the command line,
  `-a` for a field that doesn't show is an error.
- **`form()` must be the only parameter** besides `ctx`. The form can return every kind of input,
  `stages()` included.
- It works the same for a gate's function and a block's. Each stage then has its own form.
- **Spec blocks** in a form's `stages()` must be offered from the start: only the ones in the form's
  first fields are pinned, and a stage that uses another fails.

### Context

When `main` accepts a `ctx` parameter, it receives:

- `ctx.spec.name` and `ctx.spec.revision`
- `ctx.run.number`, the run number
- `ctx.trigger`: `{kind: "manual"}`, `{kind: "webhook", webhook_id, delivery_id}`, or
  `{kind: "job", job_id}`

### Jobs

- `job(name, tasks, depends_on = [], children = [], runner = None, queue = None,
  allow_failure = False)` builds a job.
  - `depends_on` accepts other `job()` values from the same program or existing job IDs.
  - `children` are created as child jobs. A parent job waits for its children to complete.
  - A queued job (`queue != None`) cannot have children or dependents within the same run.
- `task(id, cmds, depends_on = [], env = {}, name = None, timeout = None,
  allow_failure = False, artifacts = [], junit = [])` builds a task.
  - `cmds` is a string or list of strings executed as a bash script.
  - `depends_on` lists other task IDs within the same job.
  - `artifacts` and `junit` are glob patterns relative to the job work directory (e.g.
    `"dist/*.tar.gz"`). When the task finishes, regardless of exit status, the runner uploads
    files matching `artifacts` and parses files matching `junit` as JUnit XML test reports.
- `runner.exact(key, value)`, `runner.contains(key, value)`, `runner.all(...)`, and
  `runner.any(...)` select runners by metadata.
- `shell_quote(s)` quotes `s` as a single shell word. Use it when interpolating arguments or
  payload fields into `cmds`, or pass values via `env`.

`main` returns a single `job()`, a list of jobs, or `run(jobs, metadata = {...})`. Each job
object may appear only once. All returned jobs are created atomically in a single transaction
under one run number.

### Gates

A gate pauses a run until a user submits it, then creates the jobs returned by its function.
`spec check` displays all jobs a spec creates, including gates.

```python
def deploy(env = choice(["staging", "prod"]), ctx = None):
    return job("deploy " + env, [task("d", "./deploy.sh", env = {"SHA": ctx.values["sha"]})])

def main(sha = string(None)):
    release = job("release", [task("r", "./release.sh")])
    return [release,
            gate("Deploy", deploy, depends_on = [release], values = {"sha": sha}, optional = True)]
```

- `gate(name, function, depends_on = [], values = {}, optional = False, timeout = None)` creates a
  gate job that waits for user submission.
  - `function` must be a top-level function whose parameters declare inputs like `main`. A function
    with no inputs that returns `[]` acts as a simple approval gate.
  - `values` is a dict exposed to `function` as `ctx.values`. The program is re-evaluated upon
    submission, so local state from `main` is not preserved.
  - An `optional` gate runs independently of the run (the run does not wait for it). Nothing can
    depend on an optional gate, and it cannot be a child job.
  - `timeout` automatically cancels the gate if not submitted within the given number of seconds.

Jobs returned by `function` become children of the gate, so downstream jobs wait for them as well.
Returning an empty list succeeds the gate immediately. Raising an error (such as `fail("...")`)
displays the message to the user and keeps the gate open.

Submissions are final. Cancelling a gate declines it and skips downstream jobs. Re-running a
submitted or finished gate creates a new optional gate prefilled with the previous submission;
re-running a spec run prefills its gates from the original run's submissions.

A gate's `ctx` provides `values`, `gate` (`id`, `name`, and `depends_on` IDs), and (for required
gates) `run.number` and `spec`.

```sh
metor-ci gate list                                        # list open gates
metor-ci gate submit 42 -a env=prod --preview             # preview jobs and queue positions
metor-ci gate submit 42 -a env=prod
metor-ci job cancel 42                                    # decline gate
metor-ci gate create --name Deploy -f deploy.star --optional --value sha=$SHA   # from a task
```

Users and admins can submit gates. Role bindings can restrict submission to specific gates using
`{op = "submit", resource = "job", name = "Deploy*"}`, matched against the gate name. Job tokens
can create gates but cannot submit them.

### Stages

`stages()` declares an input whose value is a user-editable stage graph built from defined blocks:

```python
def hil(plan = stages(
        blocks = [block("Flash", flash), block("Soak", spec = "hil-soak")],
        presets = {"Nightly": [
            stage("Flash", id = "flash", bench = "bench-b"),
            stage("Soak", after = ["flash"], hours = 8),
        ]})):
    return plan.jobs()
```

- `stages(blocks, presets = {}, default = None, description = None)`: `default` accepts a preset
  name or a list of `stage()` values.
- `block(name, function, description = None)` invokes a top-level function whose parameters define
  the stage's settings. `block(name, spec = "name")` invokes a saved spec with `ctx.spec` set to
  that spec and the remaining `ctx` fields inherited from the gate.
- `stage(block, id = None, after = [], **settings)` defines a stage in a preset. Omitted IDs are
  assigned sequentially (`s1`, `s2`, ...).
- `plan.jobs(after = [])` expands the plan into jobs. Each stage waits for all top-level jobs of
  its upstream stages, and initial stages wait for `after`. Stages that produce no jobs (or only
  optional gates) pass dependencies through.
- `plan.stages` exposes the stages (`id`, `block`, `args`, and `after`) for custom validation;
  calling `fail("...")` surfaces the message to the user.
- On the CLI, pass a plan as `preset:NAME`, inline JSON, or `@plan.json`.
- Spec blocks are pinned to the spec's current revision when the gate is created or the enclosing
  spec is saved. Re-save or re-run to pick up a newer revision.
- Because queued jobs cannot have dependents, jobs with a `queue` can only appear in terminal
  stages.

### Metadata

Specs, runs, jobs, and tasks support metadata as key-value dicts (for example, commit SHAs or
branch names):

- `job(..., metadata = {...})` and `task(..., metadata = {...})` label a job or a task.
- `run(jobs, metadata = {...})` labels the run itself, for Home and the run page.
- A top-level `METADATA = {...}` labels the spec. It is read when the spec is saved.
- Keys are 1–64 characters of `[a-z0-9_.-]`, and each object holds at most 64 keys and 16 KiB.

Some keys and value shapes render specially in the GUI:

| Key or shape | Example | Shows as |
|---|---|---|
| `git.repo` | `"https://github.com/metor-io/ci"` | `metor-io/ci`, linked |
| `git.commit` | `"53ccffd9a1…"` | `53ccffd`, linked to the commit |
| `git.branch`, `git.tag` | `"main"` | a ref pill, linked |
| `github.pr`, `github.issue` | `42` or `{"number": 42, "title": "…"}` | `#42 …`, linked |
| `github.actor` | `"octocat"` | `@octocat`, linked |
| any key: `{url, label}` | `{"url": "https://…", "label": "Grafana"}` | a link |
| any key: `{value, unit, label, tone}` | `{"value": 87.2, "unit": "%", "tone": "success"}` | `87.2%` in green |

- **Repository links:** commit, ref and PR links use the nearest `git.repo`: the object's own,
  then its job's, run's or spec's.
- **Status values:** units `%`, `bytes`, `s` and `ms` are formatted, and any other unit is
  written after the number. Tones are `success`, `failure`, `warning` and `neutral`.

```python
METADATA = {"git.repo": "https://github.com/metor-io/ci"}

def main(ref = string("main"), sha = string(None)):
    build = job("build", [task("make", "make")], metadata = {"git.commit": sha})
    return run([build], metadata = {"git.branch": ref, "git.commit": sha})
```

## Expressions

A webhook's `when` and `args`, and a role binding's `when`, are expressions. A program whose
last statement is an expression also works.

- **Webhooks:** `when` and `args` see `body`, `query`, `headers` (lowercase names), `webhook`
  and `delivery`. `args` gives a dict of the spec's arguments.
- **Role bindings:** `when` sees `claims`, `email`, `groups`, `subject` and `name`.

External objects such as webhook payloads and identity claims support both attribute access
(`x.field`) and indexing (`x["field"]`). Accessing a missing field raises an error; use
`"field" in x` or `getattr(x, "field", default)` for optional fields, and
`json.decode(body.payload)` for GitHub form-encoded payloads.

```python
# webhook `when`
headers['x-github-event'] == 'push' and body.ref.startswith('refs/heads/')
# webhook `args`
{"ref": body.ref, "sha": body.after}
# role binding `when`
claims.tid == '9188040d-6c67-4c5b-b112-36a304b66dad' and 'metor-io/core' in groups
```
