# Plan 11: Parents wait for their children

A job that spawns child jobs used to finish as soon as its own tasks did, so a parent showed
`succeeded` while its children were still building. Under D116–D118 a parent stays active until
its whole subtree is done, reports the subtree's result, and cancelling it cancels the subtree.
A waiting parent holds no runner slot.

Decisions: D116 (waiting, replaces D8), D117 (outcome), D118 (cancel cascade), D119 (plan shape).

## 1. The `waiting` state

```rust
JobState::Waiting {
    /// The runner that ran the job's tasks, for `ran_by` and run history (D78).
    runner_id: Option<RunnerId>,
    started_at: Option<DateTime<Utc>>,
    /// When the job's own tasks finished.
    tasks_finished_at: DateTime<Utc>,
    /// How the job's own tasks ended: `None` if they succeeded.
    failure: Option<JobFailure>,
}
```

Wire: `{"state": "waiting", "runner_id": 3, "started_at": "...", "tasks_finished_at": "...",
"failure": null}`. `JobStateKind::Waiting` (`"waiting"`) sits between `cancelling` and
`succeeded` in `ALL` and is **not** terminal.

- `owner()` is `None`, so:
  - the reaper ignores it (`REAPER_VICTIMS` and `owner()` list only claimed, running and
    cancelling);
  - the runner's actor sees the job as no longer owned, exits and frees its slot;
  - the job's token dies (`auth.rs` requires the job to be owned by the token's runner). That
    keeps D31 as it was: the token lives while the job's tasks do.
- `ran_by()` and `started_at()` read the fields above. `finished_at()` is `None`.
- `dep_outcome()` is already `Waiting` for every non-terminal state, so dependents stay blocked
  until the parent settles, and queue slots (D89) are released only when it settles.
- A job whose tasks end **cancelled** never waits: it was cancelled, and D118 has already
  cancelled its subtree.

`JobFailure` gains `ChildFailed` (`{"kind": "child_failed"}`).

## 2. Entering and leaving `waiting` (server)

Pure helpers on `Job` in `metor-ci-types` (so the runner's fake control plane and the tests can
use them):

- `Job::wait_for_children(&mut self)`: turns a just-derived `succeeded` or `failed{..}` into
  `waiting`, carrying `runner_id`, `started_at` and the failure, with `tasks_finished_at` = the
  derived `finished_at`.
- `Job::settle(&mut self, child_failed: bool, now)`: turns `waiting` into the final state.
  - Its own failure wins: `failed{that reason}`.
  - Otherwise, a failed or cancelled direct child gives `failed{child_failed}`.
  - Otherwise, `succeeded`.
  
  Direct children suffice: a grandchild's failure has already failed its own parent.

In `model/job.rs`, every path that makes a job terminal goes through one function,
`finished(tx, job)`. It works through a list of jobs that just became terminal. For each one:

1. `deps::propagate`. The jobs it skips are terminal too, so they join the list.
2. `release_slot`.
3. **Settle the parent.** Lock the parent (`NoKeyUpdate`) even if it isn't waiting, then count
   its non-terminal children. If it is `waiting` and has none left, `settle` it, write it, and
   add it to the list.

`update` and `reap` reconcile as before. When the result is terminal and not cancelled, they
check for non-terminal children (new SQL `NONTERMINAL_CHILDREN`, on the `objects_job_parent`
index) and call `wait_for_children` if there are any. A job that becomes terminal goes through
`finished`.

**Races** (Postgres default, read committed):
- A parent whose tasks end locks itself, then reads its children.
- A child that ends locks its parent, then reads its siblings.
- Both lock the parent row before reading, so whichever commits second sees the other's write.
  If the parent commits `waiting` first, the child then locks the new version and settles it.
  If the child commits first, the parent then reads it as terminal and finishes directly.
- Locking the parent after the child goes against the usual id order, like `lock_late` and
  `lock_many_unordered` do. A deadlock is retried by `with_retry`.

## 3. Cancel cascade (D118)

- **New transition:** a user or job token may move `waiting` straight to `cancelled`, the D51
  form for jobs no runner owns. The client's `jobs().cancel()` picks it.
- **Cascade:** when a PUT moves a job to `cancelled` or `cancelling`, `update` cancels its
  non-terminal subtree in the same transaction, as the server. Descendants come from a
  recursive query, new SQL `NONTERMINAL_DESCENDANTS`, capped like the dependents closure. They
  are locked in id order, and each gets the form its state needs:
  - `blocked`, `pending` or `waiting` become `cancelled`. Their pending tasks are cancelled by
    `reconcile`.
  - `claimed` or `running` become `cancelling` with their runner.
  - A job already `cancelling` is left alone.

  The cascaded jobs that become terminal go through `finished`, which unblocks their dependents
  and releases their slots.
- A cancelled `waiting` job ends `cancelled` at once and doesn't wait for its subtree to
  finish cancelling.
- **Transition rows** (`validate/update.rs`):
  - User and job token: `Waiting → Cancelled`.
  - Server: `Running | Cancelling → Waiting`.
  - Server: `Waiting → Succeeded | Failed{TaskFailed | RunnerError | RunnerLost | ChildFailed}`.
  - `ChildFailed` is reachable only from `waiting`.
  - The hint for 1103 `wrong_cancel_form` mentions waiting jobs. No new codes.

## 4. Runner, client, CLI

- **Runner:** a job that ends its run in `waiting` without a failure cleans up its workspace like
  a success. Logs say "waiting for child jobs".
- **Client:** `cancel` gains the `waiting` arm.
- **CLI:**
  - `waiting` gets an icon and a style.
  - `--state active` includes it.
  - `job_reason(ChildFailed)` reads "a child job failed".
  - `--wait` and `--follow` already keep going until a terminal state, and print the
    `waiting` transition.
  - The README's note on child jobs and runner slots becomes "a parent waits for its children
    without holding a slot".

## 5. GUI

- **Display:**
  - `waiting` uses the active tone, labelled "waiting".
  - `ACTIVE` (the jobs list's active section, queue and runner detail filters) gains it.
  - `job_duration` counts a waiting job as still running.
- **Job header:** "Waiting for child jobs" next to the pill. The failure reason
  `child_failed` reads "a child job failed".
- **Cancel:** the confirmation says child jobs are cancelled too. `cancel_effect` gains the
  waiting arm.
- **Tests:** a `TestAppContext` test shows a waiting parent in the active section, and a
  settled parent once its child finishes.

## 6. Tests

- **types:**
  - The transition rows: new rows allowed, `ChildFailed` refused from `running`.
  - `wait_for_children` and `settle` outcomes.
  - The golden wire for `waiting` and `child_failed`.
  - Fixture `objects/job_waiting.json`.
- **server** (`tests/children.rs`):
  - A parent goes `running → waiting → succeeded` when its child succeeds.
  - It ends `failed{child_failed}` when a child fails.
  - It ends `failed{task_failed}` when its own task fails, even if the child succeeds.
  - A grandchild keeps the root waiting.
  - A skipped child (dependency failed) settles the parent.
  - A dependent of the parent stays blocked until the parent settles.
  - A queued parent's slot is held while waiting.
  - Cancelling a running parent cancels its pending and running children.
  - Cancelling a waiting parent ends it at once.
  - The race: the child ending concurrently with the parent's last task, many times, never
    leaves the parent waiting.
  - The reaper ignores waiting jobs.
- **runner e2e:** a task that creates a child job; the parent goes waiting, the runner's slot
  frees (the child runs with `max_concurrent_jobs = 1`), and the parent then succeeds.
- **CLI snapshots:** a waiting job in the list and view fixtures.

## 7. Milestones

| # | Scope |
|---|---|
| C1 | Types: state, failure, helpers, transition rows, fixtures, wire tests |
| C2 | Server: `finished`, wait/settle, cascade, SQL, tests |
| C3 | Runner, client, CLI, README |
| C4 | GUI |

## Implementation notes

### C1–C4, as built

- **Waiting children include queue entries.** A parent waits for a child that is still a queue
  entry, not a job yet: `has_unfinished_children` also checks queues
  (`QUEUES_WITH_CHILD_ENTRY`). Removing such an entry with a queue PUT settles the parent if it
  was the last child. The cancel cascade drops the entries of every cancelled job's children.
- **`allow_failure` children.** `Job::fails_parent`: a child that failed with `allow_failure`
  doesn't fail its parent. A cancelled child always does, and a skipped one never does. The
  server reads the candidates with `UNSUCCESSFUL_CHILDREN` and decides in Rust, so the rule has
  one definition.
- **Depending on an ancestor is refused.** Under D116, a child that `depends_on` its parent
  (or any ancestor) can never run: the ancestor waits for it. `create` walks the parent chain,
  up to 1000 levels, and refuses with new code **1030 `depends_on_ancestor`** (422). The old
  model test that did this now uses an unrelated parent.
- **One path after a job finishes.** `model/children.rs` `finished` works through a list of
  jobs that became terminal:
  - `deps::propagate`, which now returns the dependents it skipped, so they join the list;
  - `release_slot`, moved here from `job.rs`;
  - settling the parent.

  `update`, `reap`, the cascade and queue entry removal all use it.
- **Lock order.** A settled parent's dependents, and the jobs a cascade finishes, are locked
  after higher ids. `propagate` takes a `late` flag that uses `lock_many_unordered`. A deadlock
  is retried by `with_retry`, like `lock_late`. Without the flag, the debug lock-order check
  fired in `db_parent_waits_for_its_child_then_succeeds`.
- **Cancel cascade trigger.** `update` cascades when a PUT moves a job into `cancelled` or
  `cancelling` from any other state. The cascaded jobs are written as the server, without
  validation: the D51 forms are applied directly by `children::cancelled`.
- **Job tokens.** A waiting job has no owner, so its token stops working (`auth.rs` requires
  an owner). D31 is unchanged.
- **Runner.** The workspace of a job that ends its run `waiting` with no failure is cleaned up
  like a success.
- **CLI.**
  - `◑ waiting for child jobs` in blue.
  - `--state active` includes `waiting`, and the list summary counts waiting jobs.
  - `failed (a child job failed)`.
  - Two new fixtures, #12 waiting and #13 `child_failed`, with snapshots.
- **GUI.**
  - `waiting` uses the active tone and is in `ACTIVE`, so it shows in the jobs list's active
    section and on queue pages.
  - The job header shows a note: "tasks done, waiting for child jobs" or "a child job failed".
  - The cancel confirmation mentions child jobs.
  - `job_duration` runs on while waiting.
  - The runners page still filters to the owned states, so a waiting job leaves its runner's
    list.
- **Tests:**
  - `server/tests/children.rs`, 6 tests: wait and settle, outcomes, grandchildren and skipped
    children, the cascade, a 20-round concurrent-finish race, and the ancestor refusal.
  - Runner e2e `db_e2e_waiting_parent_frees_its_slot`: one slot, and the child runs while the
    parent waits.
  - GUI `a_waiting_parent_stays_active_until_its_child_finishes`.
  - Type-level transition and outcome tests.
  - Updated `db_child_inherits_parent_slot`: the slot stays held while the parent waits.
- Full suite: 565 tests, 561 pass. The 4 failures are the known environment ones.
