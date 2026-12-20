# Starlark in metor-ci

metor-ci uses [Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md), a small
Python-like language, in three places (plan 14, D127):

- **Spec programs**: a spec's `main` returns the jobs a run creates.
- **Webhook `when` and `args`**: these decide whether a delivery runs the spec, and with which
  arguments.
- **Role binding `when`**: this narrows who a binding matches at sign-in.

Everything runs on the server, so the result doesn't depend on any machine's environment.

## The language

Standard Starlark with a few additions:

- **Supported:** type annotations, checked when the program runs; keyword-only arguments; and
  f-strings.
- **Not supported:** `load()`. Each program stands alone (D134).
- **No outside world:** no files, network, clock or randomness. The same program and
  arguments always give the same jobs.
- **Limits:**

  | | Steps | Memory | Time |
  |---|---|---|---|
  | Spec programs | 10 million | 64 MiB | 2 s |
  | Expressions | 100,000 | 8 MiB | 250 ms |

  A program that hits a limit fails with `spec_limit`, MCI-3024.
- **Available:** `struct`, `json.encode`/`json.decode`, `map`, `filter`, `partial` and
  `print`. In a spec, `print` output is shown by `spec run` and `spec check`.

## Spec programs

A spec defines `main`. Every parameter of `main` is an **input**, declared by its default, or
`ctx`:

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

`main` receives plain values. The server reads the inputs when the spec is saved. The GUI's
Run dialog, `spec run`'s prompts and the checks on every run's arguments all come from them.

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

### Context

When `main` has a `ctx` parameter, it receives:

- `ctx.spec.name` and `ctx.spec.revision`;
- `ctx.run.number`, the run's number;
- `ctx.trigger`: `{kind: "manual"}`, `{kind: "webhook", webhook_id, delivery_id}` or
  `{kind: "job", job_id}`.

An action's program (`metor-ci action add`, plan 20) runs without a spec or a run number. Its
`ctx` has instead:

- `ctx.action.id`, `ctx.action.label`, and `ctx.action.job`, the job that published it;
- `ctx.trigger`: `{kind: "action", artifact_id}`.

Its jobs are plain root jobs in the publishing job's project, and `run(..., metadata = ...)`'s
metadata has no run to go on, so it is dropped.

### Jobs

- `job(name, tasks, depends_on = [], children = [], runner = None, queue = None,
  allow_failure = False)` builds a job.
  - `depends_on` takes other `job()` values of the same program, or the ids of existing jobs.
  - `children` are created as the job's child jobs. A parent waits for its children (D116).
  - A job with a `queue` can't have children or dependents in the same run.
- `task(id, cmds, depends_on = [], env = {}, name = None, timeout = None,
  allow_failure = False, artifacts = [], junit = [])` builds a task.
  - `cmds` is a string or a list of strings, run as one bash script.
  - `depends_on` names other tasks of the same job.
  - `artifacts` and `junit` are globs relative to the job's work directory, such as
    `"dist/*.tar.gz"`. When the task ends, however it ends, the runner uploads each match of
    `artifacts` as a file and parses each match of `junit` as a JUnit test report (plan 20).
- `runner.exact(key, value)`, `runner.contains(key, value)`, `runner.all(...)` and
  `runner.any(...)` choose runners by their metadata.
- `shell_quote(s)` quotes `s` as one shell word. Use it when a value from arguments or a
  payload goes into `cmds`, or pass the value in through `env`.

`main` returns a job, a list of jobs, or `run(jobs, metadata = {...})`. Each job may appear
once. The server creates them all in one transaction, numbered as one run (D130, D136).

### Gates

A gate pauses a run until a person answers it, then runs the jobs its function returns (plan 26).
`spec check` shows the jobs a spec makes, gates included.

```python
def deploy(env = choice(["staging", "prod"]), ctx = None):
    return job("deploy " + env, [task("d", "./deploy.sh", env = {"SHA": ctx.values["sha"]})])

def main(sha = string(None)):
    release = job("release", [task("r", "./release.sh")])
    return [release,
            gate("Deploy", deploy, depends_on = [release], values = {"sha": sha}, optional = True)]
```

- `gate(name, function, depends_on = [], values = {}, optional = False, timeout = None)` builds a
  job that waits for a person.
  - `function` is defined at the top level, and its parameters are inputs, like `main`'s. They are
    the form people fill in. A function with no inputs that returns `[]` makes an approval.
  - `values` is a dict the function reads as `ctx.values`. The program is evaluated again for the
    answer, so nothing else in `main` reaches the function.
  - An `optional` gate is outside the run: the run doesn't wait for it. Nothing can depend on it,
    and it can't be a child job.
  - `timeout` cancels the gate that many seconds after it opens.

The jobs the function returns become the gate's children, so whatever depends on the gate waits for
them too. If it returns none, the gate succeeds. If it fails, such as with `fail("...")`, the person
sees why and the gate stays open.

An answer is final. Cancelling a gate declines it, which skips the jobs after it. Re-running an
answered or finished gate asks again in a new optional gate that opens on the old answer, and
re-running a spec's run prefills its gates from the answers given then.

A gate's `ctx` has `values`, `gate` (`id`, `name` and the ids in `depends_on`) and, unless it is
optional, the run's `run.number` and `spec`.

```sh
metor-ci gate list                                        # the gates waiting for someone
metor-ci gate answer 42 -a env=prod --preview             # the jobs, and each one's place in line
metor-ci gate answer 42 -a env=prod
metor-ci job cancel 42                                    # decline
metor-ci gate create --name Deploy -f deploy.star --optional --value sha=$SHA   # from a task
```

Users and admins can answer gates. A role binding can allow only some, with the right
`{op = "answer", resource = "job", name = "Deploy*"}`, which matches the gate's name. Job tokens
can create gates but never answer them.

### Stages

`stages()` is an input whose value is a graph of stages, composed from blocks the author offers:

```python
def hil(plan = stages(
        blocks = [block("Flash", flash), block("Soak", spec = "hil-soak")],
        presets = {"Nightly": [
            stage("Flash", id = "flash", bench = "bench-b"),
            stage("Soak", after = ["flash"], hours = 8),
        ]})):
    return plan.jobs()
```

- `stages(blocks, presets = {}, default = None, description = None)`: `default` is a preset's name
  or a list of `stage()`.
- `block(name, function, description = None)` runs a top-level function, whose inputs are the
  settings of each stage. `block(name, spec = "name")` runs a saved spec, with itself as
  `ctx.spec` and the rest of `ctx` as the gate has it.
- `stage(block, id = None, after = [], **settings)` is one stage of a preset. Stages without an `id`
  are numbered `s1`, `s2` and so on.
- `plan.jobs(after = [])` gives the jobs. Each stage's run after all the top-level jobs of the
  stages it follows, and the first stages' run after `after`. A stage that makes no jobs, or only
  optional gates, passes its order on.
- `plan.stages` lists the stages, with `id`, `block`, `args` and `after`, for rules of your own:
  `fail("...")` shows its message to the person.
- On the command line, give a plan as `preset:NAME`, as JSON, or as `@plan.json`.
- A block's spec is pinned to its current revision when the gate is created or the spec with the
  input is saved. Save or re-run to pick up a newer one.
- A job in a `queue` can't have dependents, so it can only go in a last stage.

### Metadata

Specs, runs, jobs and tasks carry metadata: a dict of labels such as the commit a run builds
(plan 16).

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

Objects from outside, such as payloads and claims, read as `x.field` or `x["field"]`. A
missing field is an error. Use `"field" in x` or `getattr(x, "field", default)` for optional
ones, and `json.decode(body.payload)` for GitHub's form-encoded payloads.

```python
# webhook `when`
headers['x-github-event'] == 'push' and body.ref.startswith('refs/heads/')
# webhook `args`
{"ref": body.ref, "sha": body.after}
# role binding `when`
claims.tid == '9188040d-6c67-4c5b-b112-36a304b66dad' and 'metor-io/core' in groups
```
