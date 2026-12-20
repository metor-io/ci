# Plan 26: Gates and the stage builder

A run can't stop and ask a person anything today. Actions (D188) start separate jobs after the
fact, and a spec's inputs (D141) are fixed before it starts. This plan adds:

- **gates**: jobs that wait for a person, whose submission decides which jobs they contain. They
  **replace actions**;
- **the stage builder**: an input where people compose a graph of stages from blocks the author
  offers, on a canvas or as a list;
- **a preview** of what a submission would create, and each job's place in line.

The motivating case is hardware-in-the-loop (HIL) testing: build once, then choose which benches
the build goes through, and in what order.

Decisions: D279–D302. **Keep the state space small:** a gate has two settings, `optional` and
`timeout`, a stage has none, and there is one new job state. §9 says what was left out and why.

## 1. Writing a gate (D280)

```python
def flash(bench = choice(["bench-a", "bench-b"]), ctx = None):
    return job("flash " + bench, [task("flash", "./flash.sh", env = {"SHA": ctx.values["sha"]})],
               runner = runner.contains("tags", bench))

def hil(
        plan = stages(
            blocks = [block("Flash", flash), block("Soak", spec = "hil-soak")],
            presets = {
                "Smoke": [stage("Flash", bench = "bench-a")],
                "Nightly": [
                    stage("Flash", id = "flash", bench = "bench-b"),
                    stage("Soak", after = ["flash"], hours = 8),
                ],
            }),
        ctx = None):
    return plan.jobs()

def deploy(env = choice(["staging", "prod"]), ctx = None):
    return job("deploy " + env, [...])

def main(sha = string(None)):
    v = {"sha": sha}
    build = job("build", [task("build", "make")])
    tests = gate("HIL tests", hil, depends_on = [build], values = v)
    release = job("release", [task("r", "./release.sh")], depends_on = [tests])
    return [build, tests, release,
            gate("Deploy", deploy, depends_on = [release], values = v, optional = True)]
```

- **`gate(name, fn, depends_on = [], values = {}, optional = False, timeout = None)`** builds a
  job value. `fn` is a top-level function whose parameters are inputs, read as `main`'s are.
- **`values`** is a JSON dict the function reads as `ctx.values`. The program is evaluated again
  when the gate is submitted, so nothing local to `main` survives except through it.
- **The author keeps the frame.** `fn` may add its own jobs around the plan:
  `[setup] + plan.jobs(after = [setup])`.
- **An approval** is a gate whose function takes no inputs and returns `[]`.
- **Step by step:** a function may return another gate, so people can look at bench A's results
  before choosing bench B.

From a script, a gate's file defines `main`, as an action's does today:

```sh
metor-ci gate create --name Deploy --optional -f deploy.star --value sha=$GITHUB_SHA
```

It prints the job's id, which later jobs can depend on.

## 2. The gate as a job (D279)

- `Job.gate: Option<Gate>` holds the program, the function's name, the inputs, `values`, the two
  settings and the submission. A job has **either tasks or a gate**, which amends D44(3).
- **One new state, `awaiting_input { since }`**, not terminal and owned by no runner:

  | From | To | When |
  |---|---|---|
  | create, `blocked` | `awaiting_input` | its dependencies are satisfied |
  | `awaiting_input` | `waiting` | submitted, and the function returned jobs |
  | `awaiting_input` | `succeeded` | submitted, and it returned none |
  | `awaiting_input` | `cancelled` | cancelled, or timed out |

- The submission's jobs become the gate's **children**. D116 and D117 then do the rest: the gate
  settles when they finish, reports their outcome, and unblocks its dependents.
- **Submitting:** `POST /jobs/{id}/submit {args}`. The program runs in the transaction that
  creates the jobs, as an action's does. The gate row is locked, so **the first submission wins** and
  a second gets 409. `submission` records who, when and the args.
- A program or argument error leaves the gate open, so the person can correct it.
- **Rights (D287):** a new op, `submit`, on `job`, with a glob on the gate's name, such as
  `Deploy*`. Users and admins have it by default. Job tokens never do.
- **`timeout`** (D289), in seconds from when the gate opens, cancels it. There is none by default.

## 3. Required and optional (D288, D293)

| | Required (the default) | Optional |
|---|---|---|
| Where it lives | in its run, under its parent | **a root job outside the run**, linked by `depends_on` |
| The run and GitHub | wait for it, so GitHub shows pending | finish without it |
| Cancelling it, or its jobs failing | fails the run, as for any job (D117) | doesn't touch the run |
| Other jobs may depend on it | yes | no; put them in its function |

Nothing else needs a setting:

- **Declining is Cancel.** To carry on without the tests, submit an empty plan: the gate succeeds
  and the release runs.
- **GitHub status follows from where the gate lives.** The reporter already posts the root job's
  state, so it needs no change.

An optional gate is kept out of its run's state and `last_run`, and out of Home's Now, so ignoring
one costs nothing. While open it is deleted with the jobs it depends on, instead of blocking
their deletion (D44(2)).

## 4. Gates replace actions (D291)

| Actions today | With gates |
|---|---|
| A button on the job page | an optional gate's button on the same page, and its node in the graph |
| Separate root jobs that never affect the run | the same: the optional gate is the root |
| Run any number of times | **Run again** on a finished gate makes a new one, prefilled (§6), so each deploy is its own record with who and when |
| `run` on `artifact`, by label | `submit` on `job`, by name |
| `@SHA@` substituted into the program | `values` |
| `ctx.action.job` | `ctx.gate.depends_on` |

- **Removed:** the action artifact kind, `action add`, `list` and `run`, `POST /artifacts/{id}/run`,
  `Trigger::Action`, `JobFilter.action` and `METOR_CI_ACTION_ID`. Wire changes. Published actions
  are dropped, not converted, and `run` on `artifact` grants must be recreated, as in D128.
- **Job tokens** may create an optional gate as a root job, which amends D31. It depends on the
  creating job unless told otherwise, so it always has a place in the graph.
- **ID tokens (plan 23):** an optional gate is its jobs' root, so the `trigger` claim becomes
  `gate` with the gate's name, and `created_by` is **whoever submitted**. Subjects change from
  `…:trigger:action:Deploy` to `…:trigger:gate:Deploy`; cloud trust policies naming the old one
  must be updated.
- **What is lost:** an action can be used while its job is still running, or after it fails. A
  gate opens once the jobs it depends on succeed.

## 5. Plans, blocks and the preview (D281, D284–D286, D295)

A new `InputKind::Stages { blocks, presets }`. Its value is always a graph:

```json
{"stages": [
  {"id": "s1", "block": "Flash", "args": {"bench": "bench-a"}, "after": []},
  {"id": "s2", "block": "Soak", "args": {"hours": 4}, "after": ["s1"]}
]}
```

- **A block** is a function in the program or a saved spec in the same project, both listed by the
  author. Its inputs are its settings form. Hardware is one of those inputs, with options the
  author fixes in code.
- **Edges mean order only.** A stage's top-level jobs depend on every top-level job of the stages
  in its `after`. Data moves between stages as artifacts.
- **A failed stage skips the stages after it** (D292), as `depends_on` does everywhere. Stages
  that don't need each other go side by side. On a bench whose runner takes one job at a time,
  they still run one by one.
- **Checked once, everywhere:** ids, unknown blocks, cycles and each stage's args go through one
  function in `metor-ci-types`, used by the GUI while editing and by the server on submit. Other
  rules go in the author's function, whose `fail("...")` message is shown in the builder.
- **Presets** are in code for now. They are plain plan values that name no program version, so
  user-saved presets can later store the same value and be rechecked on load.
- **Any input form can use it**, a spec's Run dialog included. On the command line it takes
  `-a plan=@plan.json` or `-a plan=preset:Nightly`.

### The preview

`POST /jobs/{id}/preview {args}`, and the same for a spec run, evaluates the program as
submitting would, creates nothing, and returns the jobs with each one's place in line. The dialog
asks again shortly after each edit.

```text
Flash   bench-a   5th in line · 1 running
Soak    bench-b   next in line
Thermal chamber   no online runner can take this
```

- **Without a queue,** a job waits for a runner. Its place is one more than the pending jobs that
  some matching online runner could also take. Runners claim oldest first, so those go before it.
- **With a queue,** its place is one more than the queue's entries.
- **It is an estimate.** Blocked jobs created earlier go ahead once they unblock, and several
  matching runners empty the line faster. A later stage's place is what it would be now, not when
  its turn comes, and is shown muted.
- It reuses `RunnerSelector::matches` on the server and stores nothing. Anyone who may submit or
  run may preview.

## 6. Asking again (D290)

- Replaying a run (D135) creates its stored jobs, gate included but without the submission's jobs, so
  the gate asks again. Re-running a finished gate by itself makes a new optional one with the
  same dependencies.
- Either way the form opens on the old submission, marked "from #412". Submitting is one click. An
  approval has nothing to prefill.
- If the old plan no longer passes the checks, the builder still opens it and marks the problems.
- **Limit:** re-running a script's job runs the script again, and its gates aren't linked to the
  old ones, so they open on their defaults. This repository's own pipeline is one of these.

## 7. The builder (D282, D283)

Canvas and list are two views of one plan, with a switch between them.

- **Adding a block** places it after the selected stage. With nothing selected it goes after
  **every** end stage, so adding three blocks in a row makes a sequence with no wiring.
- **Canvas:** a metor-gpui `GraphEditor` on plan 24's layout and routing.
  - Layout is automatic; people edit connections, not positions.
  - Drag from a stage's edge to another to connect. A connection that would make a cycle is
    refused while dragging.
  - Select and Delete removes a stage or connection. Removing a stage connects its
    predecessors to its successors.
  - Undo and redo.
- **List:** stages in topological order, with an editable "after" on each row. Every plan can be
  made from the list alone, which also serves keyboards and narrow screens (D213).
- **Side panel:** the selected stage's settings, with the Run dialog's controls (D226), and its
  place in line.
- **Presets** are a menu above both views. Loading one over an edited plan can be undone.
- All edits go through a pure `Plan` reducer, tested natively without a GPU.

## 8. Elsewhere in the GUI and CLI

- **The job page** shows an open required gate as its form, full width. Optional gates are header
  buttons that open the same form as a dialog.
- **The graph** draws an open gate in an "awaiting input" tone, dimmed when it is optional.
- **Home's Now** lists runs awaiting input first.
- **A submitted gate** shows who submitted, when, and the plan as a read-only graph.
- **CLI:** `gate create`, `gate list` and `gate submit ID -a NAME=VALUE [--preview]`. Declining is
  `job cancel`. `--follow` says when a job is awaiting input and links to it.

## 9. Left out

**To keep the state space small.** Each was in the first draft:

| Dropped | Instead |
|---|---|
| Per-gate decline behaviour | Cancel, and `optional` |
| Submitting the defaults on timeout | `timeout` only cancels |
| "Continue if this fails" per stage, which needed a second kind of dependency | stages side by side |
| Per-gate GitHub status | `optional` |
| A limit on the number of stages | `fail()` in the author's function |

**For later:**

- **Queues.** The intended direction is to let a queued job have `depends_on`, replacing D87.
  Until then a bench is kept to one job at a time by its own runner with
  `max_concurrent_jobs = 1`, and a queued job can't come before another stage.
- Follow-ons to a **failed** job, such as "re-run with debug". Optional gates would open when the
  job finishes instead of only when it succeeds. No need for it yet.
- User-saved presets, live bench status in pickers, data-carrying connections, chat
  notifications, and more than one approver.

## 10. Smaller decisions (D296–D299)

1. **A spec block is pinned** to its revision when the gate is created, so the form people see is
   the program that runs.
2. **Submitting needs no `run` right on a spec block.** The author chose the palette, as a spec
   fixes what a run creates (D137).
3. **Submissions are final.** To change one, cancel and run again, which prefills it.
4. **A required gate's jobs keep the run's ID token claims,** so a cloud role can't tell that
   someone approved. Deploys that need that use an optional gate.

## 11. Milestones

| # | Scope |
|---|---|
| G1 | Types: `Gate`, the state and its transitions, the `Stages` input and its checks, fixtures. |
| G2 | Starlark: `gate`, `stages`, `block`, `stage`, `plan.jobs()`, blocks from specs. |
| G3 | Server: opening, submitting, timeouts, optional gates, the `submit` right, prefill, the preview. Client and CLI. |
| G4 | GUI: the gate on the job page, graph and Home, with today's inputs, the **list** and places in line. HIL runs are usable from here. |
| G5 | Actions removed, this repository's Deploy moved to a gate, ID token claims, docs. |
| G6 | metor-gpui `GraphEditor` and the **canvas**. |

Error codes are allocated when built: `bad_gate` (1042) in G1, `gate_not_open` in G3. `bad_action` is
retired, never reused.

## Implementation notes

### G1 (types), as built

- **Modules:** `gate.rs` (`Gate`, `Prefill`, `Submission`) and `plan.rs` (`Plan`, `Stage`, `Block`,
  `Preset`, `Plan::check`, `palette_problem`).
- **On the wire,** a gate is created with `CreateJob.gate {program, entry, values, optional,
  timeout_secs}`, and `tasks` may be left out. `entry` is the function to call, `main` unless
  given. The server owns `inputs`, `prefill` and `submission`.
- **No `bad_plan` code.** A plan is an input's value, so its problems come back through
  `bad_args` like any other input's, one message naming each stage.
- **A stages value** may be the plan, its JSON text, or `preset:NAME`, so the CLI needs no code of
  its own for presets.
- **Limits:** 200 stages, and 64 KiB of `values`. Blocks can't take plans themselves.
- **`bad_gate`** refuses tasks, a queue, a runner selector or `allow_failure` on a gate, and a
  parent on an optional one.
- **A PUT may leave `gate` out,** like `created_by`, so minimal bodies stay valid.
- **`awaiting_input` joins the active states** in the CLI and GUI filters, in the cancel forms, and
  in `CANCELLABLE_RUN_JOBS`, which lists states by name and would have skipped open gates.

### G2 (Starlark), as built

- **`Program`** replaces the free functions `describe` and `run`: a source, an entry function
  (`main` unless `with_entry`) and the specs its blocks may run (`with_specs`). G3 evaluates a
  gate's submission with it.
- **Spec blocks:** evaluation does no I/O, so the caller supplies `Specs`, each with its program,
  inputs and pin. Without one, the block is described with no inputs and no pin, its settings
  aren't checked, and only a plan that uses it fails. Supplying it checks the presets and the
  default again.
- **A spec block's program** runs in its own module with its own step and heap limits, but shares
  the 2 s deadline and the `print` output of the whole evaluation. It gets the gate's `ctx` with
  itself as `ctx.spec`, so it has no `ctx.run`. Its `run()` metadata is dropped.
- **Functions are found by their top-level name** when the program is evaluated again, so lambdas,
  nested functions and names starting with `_` are refused. The name of a block's function stays
  inside the evaluator and isn't on the wire.
- **A stage that makes no jobs passes its order on:** in A, B, C with B empty, C still waits for A.
  So does one that makes only optional gates, which nothing can wait for.
- **Optional gates** are refused in `depends_on` and `children` where they are written.
- **Additions to §1:** `stages(default = ...)`, a preset's name or a list of `stage()`;
  `plan.stages`, so an author's function can apply its own rules; and `jobs(after = ...)` takes job
  ids too.
- **`stage()` settings** are keyword arguments, so a preset can't set an input named `id` or
  `after`. JSON plans can.
- **Queues (D294):** a job in a queue can't have dependents, so for now it only fits a last stage.
- **Size:** edges multiply where two wide stages meet, so they count toward the 16 MiB job limit
  before they are made.

### G3 (server, client, CLI), as built

- **Routes:** `POST /jobs/{id}/submit`, `/jobs/{id}/preview` and `/jobs/{id}/rerun` need the `submit`
  right. `POST /job_specs/{ref}/preview` needs `run`, as running does.
- **The `submit` right** is the one right on `job` that may carry a name. The built-in roles `user` and
  `admin` have it, and job and runner tokens don't.
- **A submission is one transaction** with the gate locked, so one of two submissions at once gets
  `gate_not_open` (3037, 409). A program error rolls back and leaves the gate open.
- **A gate's inputs** are read when it is created. `create_tree` reads each function once, however
  many gates call it. A block naming a missing spec refuses the gate.
- **Specs with a `stages` input** pin their blocks when saved and run with those revisions.
- **A deleted spec** fails only the plans that use its block, when they are submitted.
- **An optional gate made by a task** depends on the task's job unless it names other jobs. The CLI
  does the same with `METOR_CI_JOB_ID`.
- **Optional gates carry no `spec_run`,** so they don't count in a run's status and cancelling the run
  leaves an open one alone.
- **Re-running a gate** makes an optional one even if the old one was required, since the run it
  paused has moved on. It keeps the dependencies that still exist. A gate that was itself prefilled
  and never submitted passes its prefill on.
- **Re-running a run** matches its gates with the old run's by name and function, in order.
- **Timeouts** are checked in the reaper's sweep, so one can be late by the reaper's interval.
- **Deleting a job** deletes the unsubmitted optional gates that wait on it. Any other unfinished
  dependent still blocks the delete, and then nothing is deleted.
- **The preview** stores nothing. A job's place counts the pending jobs that some online runner it fits
  could also take, whatever their project, plus the jobs before it in the same preview. A job that
  starts later shows where it would stand now. A free queue slot shows the runner's line.
- **`SpecJob.stage`** (new, optional) names the stage a job came from, so the preview can show jobs
  under their stages.
- **CLI:** `gate create`, `list`, `submit` (`--preview`, `--prefilled`, `--follow`) and `rerun`, and
  `spec run --preview`. `-a plan=@FILE` reads a plan. `spec run --wait` doesn't wait for optional
  gates, and following a gate prints the command that submits it.
- **`bad_args` errors** in the CLI now name each wrong argument.
- **GUI:** only Re-run on a gate, through the new route, and `submit` in the role binding form.

### G4 (GUI), as built

- **Modules:** `plan_edit.rs` is the pure reducer, which the canvas will share. `views/form` holds
  the input form (moved out of the Run dialog) and the stage list. `views/preview.rs` is the
  preview, and `views/job/gate.rs` the gate on the job page.
- **One dialog for everything that runs:** specs, actions and gates share `RunDialog`, so a spec with
  a `stages` input gets the list and the preview too. Actions have no preview.
- **A gate's page** has a Gate tab where other jobs have Tasks, at the same URL, and no Timeline. Landing
  on an open gate goes to that tab once. Submitting goes to its graph.
- **Buttons:** a run's header offers all its open gates, and a job's those that depend on it or are its
  children. Required ones are filled. They open a dialog. An open gate's Cancel reads Decline.
- **The run graph holds its optional gates** and their jobs, through a second watch, since they carry
  no `spec_run`. They don't count in the run's state, progress or Jobs tab.
- **Stage settings open in the row** in the list, instead of a side panel, which wouldn't fit a dialog
  or a phone. The canvas gets the panel.
- **Adding a block selects it,** so its settings open and the next block follows it.
- **Undo** keeps 100 steps. Typing in one stage's settings is one step.
- **The preview** asks 350 ms after the last edit and then every 30 s, since the line moves. It is
  empty while a value doesn't pass. Each row in the list shows its stage's first job's place.
- **Tones:** an open gate uses the queued tone, and an optional one the idle tone, so metor-gpui needed
  no new one.
- **Home** lists open gates inside other jobs as their own rows, or under their run. Optional gates
  appear once submitted. The jobs list still shows them all.
- **A submitted plan** is drawn with the existing read-only `GraphView`.

### G5 (actions removed), as built

- **The migration** deletes published actions and tells watchers, and clears the `action` trigger from
  jobs, queue entries and the events watchers replay. Jobs that actions made stay, as plain root jobs.
- **Old `run` on `artifact` rights are let through and allow nothing.** Refusing them would fail every
  sign-in and call of anyone whose binding still has one.
- **ID tokens:** any job under an optional gate has `trigger: gate`, the gate's name and id, and
  `created_by` is whoever submitted, even when the gate came from a webhook's run.
- **No description:** actions had one, and gates don't. The inputs have theirs.
- **This repository's Deploy** is created by the `images` job with `gate create --optional --value
  sha=...`, so the commit is no longer substituted into the program.
- **The first rollout is by hand.** Until the runners have this version, their `metor-ci` has no `gate`
  command, so `images` pushes the images and then fails on it, with no Deploy button. Patch the server
  and the runners to that commit's tags with kubectl once. The next commit's gate works.

### After the first look at the GUI

- **A stage's settings slide** open under its row, and shut as another opens.
- **A single choice is a dropdown** in every form, not the sliding switch (amends D226).
- **"Submit", not "answer",** in the command, API, right and JSON names too, and wherever people
  read it. A gate with no inputs reads "approved".

### Forms (D300), as built

- **`form(function)` is the default of a function's one parameter** besides `ctx`, in `main`, a gate's
  function and a block's. It takes a struct, so a misspelled field fails instead of reading `None`.
- **Asking settles:** the form function runs with the values of the fields it last returned until they
  stay the same, at most 20 times. It starts from no values, so each result is a function of the
  arguments alone. One evaluation of the example takes about 0.1 ms.
- **On the wire:** `dynamic` on `JobSpec`, `Gate` and `Block`. The stored `inputs` of the first two are
  the opening form, for lists, and a dynamic block has none.
- **`POST /jobs/{id}/form` and `/job_specs/{ref}/form`** take the arguments so far and return the
  inputs, with those of every dynamic stage. They need the right that submitting or running does.
- **`Plan::check` skips dynamic stages**, as the GUI can't run the program. The evaluator checks them on
  submit, and checks presets and defaults when the program is saved.
- **The GUI sends only chosen values**, so an untouched field follows its default as others change.
  Dropdowns ask at once and typing waits 350 ms. Submitting while a reply is due waits for it, and
  then goes ahead only if no fields changed.
- **No `ctx` in a form function,** since a program is described before its `ctx` exists.
- **Spec blocks are pinned from the opening form only.** Pinning the rest would mean running the form
  for every choice.
- **`number()` limits** couldn't be read back by the command line or the native client, because
  starlark turns on serde_json's `arbitrary_precision`. Fixed here.

### G6 (canvas), as built

- **Editing is a mode of metor-gpui's `GraphView`,** `GraphView::editable()`, not a separate
  `GraphEditor`: it shares the layout, routing, zoom, selection and arrow keys. The view never changes
  its model. It emits `Selected`, `Connect` and `Delete`, and the app answers with a new model.
- **Connecting:** hovering a stage shows a port on each side. Dragging from the right one makes the
  other stage run after it, and from the left one before it. The stages it can't reach dim while
  dragging, and the line snaps to one it can.
- **Edges** select within 6 px. Where several share a line, clicking again goes to the next.
- **The view follows the plan:** it fits after each change until the user pans or zooms, but no further
  out than 60%, so labels stay readable. A plan that doesn't fit scrolls to the stage that gets selected.
  Zooming an empty canvas is forgotten: scrolling the page over it used to leave it zoomed far out.
- **The builder opens on the canvas,** or on the list in a narrow window. The choice isn't stored.
- **Keys** on the canvas: Delete or Backspace, Escape, arrows, Ctrl/Cmd+Z and with Shift.
- **A block added while a connection is selected** goes at the end, as with nothing selected.

The user's review of it changed the builder:

- **One bar and one sidebar.** The bar has a plus button, *Presets* and the Canvas/List switch. Settings
  are only in the sidebar, for both views, so list rows no longer open. It slides out beside the stages
  as a log does on the job page, only while a stage is selected, and is a sheet over them on a phone. Undo and redo are shortcuts only.
- **Right-clicking** a stage or connection offers to remove it, in both views. The sidebar's header has
  the same trash button.
- **A block with a required setting** opens a dialog, and the plan gets the stage once it is filled in.
  For a dynamic block the server is asked first, as part of the plan (`asked_plan`), and the dialog is
  skipped if nothing is required.
- **The list of jobs to be created is gone.** The preview is still asked for, for the author's own errors,
  which show beside Submit, and for each stage's place in line.
- **The place in line** is a pill in the sidebar's header and on list rows: *Next up*, *3 ahead* or *No
  runner*, with the rest in its tooltip. A spec or gate without stages no longer shows one.
- **The builder fills** the gate's page, and most of the Run dialog.
- **"Depends on"** replaces "Runs after", as a dropdown of switches.

And what it shares with the rest of the GUI:

- **Dropdowns** are one implementation, `views/dropdown.rs`.
- **Several choices** are a dropdown of rows with switches, as in metor-panel. `Pill::toggle`, the pill
  with a check mark, is gone: also from the jobs filter and the ID token claims.
- **Number fields** take only numbers. With both bounds they are metor-panel's scrubber: drag to change,
  click to type. It moved from metor-panel to metor-gpui. Up and down step any number.
- **`Modal::max_width`** is new. Cards stopped at 520 px, so the wide Run dialog ran past its card.
- **The wheel over a graph** only zooms it now, and no longer also scrolls what the graph sits in.

### Gates in the graph (D301, D302), as built

The gate's page, with its Gate tab, and the dialog behind the header's button are gone. What the notes
above say about the builder's bar, canvas and list now only holds for the Run dialog of a spec that
asks for stages, as its run doesn't exist yet.

- **The box** of an open gate holds its stages, edited as on the canvas. Its footer has the plus, *Presets*
  and *Submit*, with what is wrong on one line between them, whole in its tooltip.
- **A gate with other inputs, or none,** has *Submit…* or *Approve…*, which opens the side panel with the
  form and the button that submits it. An approval thus takes two clicks.
- **The side panel** shows the selected stage, else the gate whose box was clicked or whose link was
  followed. For a submitted gate it says who submitted what. Selecting a stage closes an open log.
- **In the Jobs tab** the gate's row opens by itself, with a line per stage and for each button.
- **Links to a gate** open the graph with its box in view, and `/tasks` and `/timeline` lead there too.
- **The graph holds still:** while a gate is open, its box stays where it is on the screen as the graph is
  laid out again, and nothing refits.
- **metor-gpui:** `GraphGroup` has `editable` and `footer`, and `GraphView` has `focus_on`. A connection
  can't leave its box.
- **Code:** `views/run_form.rs` is the form and submission that the Run dialog and gates share, and
  `views/side_panel.rs` the panel. `FamilyGraph` keeps a form for each open gate, so a plan being made
  lasts as long as the page.
