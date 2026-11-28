# Plan 09: Queues and webhooks

The two first-class controllers from DESIGN.md. Both create or gate jobs on top of the
existing primitives and add no execution path: runners still claim `pending` jobs (D9), and
every write goes through `db::Tx` (D63). The decisions are **D83–D102** in `00-overview.md`.
This file is the build plan.

Starting point:
- `ObjectType::{Webhook, Queue}` and the `object_type` enum values are reserved.
- `Job.queue: Option<QueueId>` is on the wire (`"queue": null` in every fixture), rejected
  when non-null with `unsupported_field` (1016).
- The GUI sidebar shows both disabled (D70).

---

## 1. Queues

### 1.1 Types (`metor-ci-types`)

`queue.rs`:
```rust
/// A FIFO of job specs that admits at most `concurrency` jobs at a time (D83, D84).
pub struct Queue {
    #[serde(default = "one")] pub concurrency: u32,   // 1..=1024
    #[serde(default)] pub paused: bool,
    #[serde(default)] pub entries: Vec<QueueEntry>,   // waiting, in pop order
    #[serde(default)] pub active: Vec<JobId>,         // server-owned
}
pub struct QueueEntry {
    pub id: QueueEntryId,            // the seq of the write that enqueued it (D85)
    pub job: CreateJob,              // validated at enqueue; `queue` normalized to the id
    pub trigger: Option<Trigger>,    // carried to the popped job (D97)
    #[serde(default)] pub enqueued_at: DateTime<Utc>,   // server-stamped (D28)
}
impl Spec for Queue { const TYPE = ObjectType::Queue; type Id = QueueId; type Derived = (); }
```
- `ids.rs`: `QueueId` loses "reserved". Add `QueueEntryId` and `WebhookId`.
- `Queue::next_pops(&self) -> usize`: pure, `if paused {0} else min(entries, concurrency - active)`
  (saturating).
- `Job` gains three server-set, immutable fields, defaulted so old payloads decode:
  `queue_entry: Option<QueueEntryId>`, `enqueued_at: Option<DateTime<Utc>>`, and
  `trigger: Option<Trigger>` (§2.1).
- `CreateJob.queue: Option<Ref<Queue>>`. `Queue` implements `Resource` (plan 02 §3).
- `Actor::Webhook(WebhookId)` (D99).

Validation (`validate/`):
- `validate_job_spec`: when `queue` is set, `depends_on` must be empty
  (`queue_with_depends_on` 1022, D87). `unsupported_field` no longer fires for `queue`.
- `validate_job_create`: `Actor::Webhook` is treated like `User`, except a `parent` gives
  `webhook_parent` (1025).
- `validate_queue_create(name, &Queue)`: addressable name, `concurrency` in range
  (`bad_concurrency` 1023), and `entries` and `active` empty (`server_owned_field` 1110).
- `validate_queue_update(old, new, actor) -> QueueUpdate { NoOp, Change }` (D86):
  - `active` must be unchanged (1110).
  - `new.entries` must be a sub-multiset of `old.entries` by id, with unchanged contents.
    Anything else gives `queue_edit_not_allowed` (1109).
  - Admin: may also reorder entries and change `concurrency`/`paused`.
  - User: may only remove entries, keeping the relative order.
  - Job(n): may only remove entries whose `job.parent == Some(n)`.
  - Runner, Webhook: 1107.

### 1.2 Server (`model/queue.rs`)

**Lock order (D87).** A queue's id is always below the ids of the jobs that reference it, so
locking the queue before the job keeps plan 03 §4.3's rule. Jobs with a queue never have
dependencies, so `deps::propagate` never reaches them.

**Create `POST /jobs` with `queue`** (in `model::job::create`):
1. Resolve `Ref<Queue>` to an id with an unlocked read; unknown gives `unknown_queue` (1021).
   Validate as today.
2. Lock `{parent} ∪ {queue}` in ascending id order: the parent `FOR SHARE`, the queue
   `FOR NO KEY UPDATE`.
3. **Inherit (D88):** if the actor is `Job(n)`, job n is non-terminal and has `queue == Q`,
   insert the job directly (pending) and don't touch the queue. Answer 201.
4. If `next_pops() > 0` with an empty `entries`: insert the job (pending, `queue = Q`), push
   its id to `active` and update the queue. Answer 201.
5. Otherwise append `QueueEntry { id: <seq of this queue update> }` and update the queue.
   Answer **202** `Enqueued { queue_id, entry_id, position }`. Enqueuing into a paused queue
   is allowed. `Tx::update` hands out the seq, so the entry id is known after the write; the
   row is written with the id in place (the seq is reserved first through the existing
   `next_seq`).

**Release and pop (D89)**: `queue::release(tx, &mut Object<Queue>, job_id)` removes the job
from `active`, then calls `queue::pop`. `pop` takes `next_pops()` entries off the front and,
for each, inserts the job with `state = pending`, `queue = Q`, `queue_entry`, `enqueued_at`,
`trigger` and the entry's `parent` (not revalidated, D89), and pushes it to `active`. Then one
queue update. Callers:
- `model::job::update`, when `became_terminal` for a job in `active`.
- `model::job::reap`.
- A cancel PUT `pending → cancelled` (same path: it's terminal).
- `model::queue::update`, after a removal, a concurrency raise or an unpause.

**Locking the queue in `job::update` without serializing every task PUT.** Read the job
unlocked; `queue` is immutable. If it has a queue *and* the PUT may finish it, lock the queue
first. "May finish" (`Job::would_finish`, pure) means reconciling the body would make the job
terminal. If reconcile
still makes the job terminal without the queue locked, lock it late. That's a debug-assert
case, covered by the 40P01 retry. The reaper always locks the queue first.

**Queue CRUD**: `create`, `update` (validate, apply, then pop), `delete` (`FOR UPDATE`; entries
or active jobs give `queue_busy` 3016 with `{entries, active}`), `get` (by id or name), `list`.

**Lists and watch**: `QueueFilter { name }`. `JobFilter.queue: Option<QueueId>`: queue is
immutable, so it's a fixed criterion in `WatchFilter::matches_fixed` and needs no
old-or-new handling.

**Migration `m2026xxxx_000003_queues_webhooks`**: an expression index
`objects ((payload->>'queue')::bigint) WHERE type = 'job' AND payload->>'queue' IS NOT NULL`,
plus §2.3's tables.

### 1.3 Auth

- `ResourceKind` gains `Queue` and `Webhook`.
- Policy additions:
  ```
  allow if role("user"), resource("queue"), operation("update");          // validator: remove entries only
  allow if role("runner"), job_scope($j), resource("queue"), operation("update");   // own children only
  ```
- Reads and watches are already granted to every role. Create and delete stay admin-only via
  `allow if role("admin")`.

### 1.4 Client and CLI

- `jobs().create()` returns `CreateJobOutcome { Created(Object<Job>), Enqueued(Enqueued) }`.
- `queues()` gives the same CRUD and watch as `runners()`.
- `queues().remove_entry(ref, entry)` is a `retry_on_conflict` PUT.
- `jobs().await_entry(queue, entry)` watches jobs with `queue = Q` from `as_of` for the job
  whose `queue_entry == entry`. It also watches the queue and resolves to `Removed` when the
  entry disappears without a job.

| Command | Notes |
|---|---|
| `queue list\|get\|watch` | Pretty: name, concurrency, active/limit, waiting, paused |
| `queue create NAME [--concurrency N] [--paused]` | admin |
| `queue update NAME [--concurrency N] [--pause\|--resume]` | admin |
| `queue remove NAME ENTRY...` | users; job tokens for their own children |
| `queue move NAME ENTRY --to POS` | admin reorder |
| `queue delete NAME` | admin; 409 while busy |
| `job run\|create --queue NAME` | prints the entry and its position when enqueued. `--follow`/`--wait` wait through the queue, then the job; a removed entry exits 21 (cancelled) |
| `job list --queue NAME` | |

Exit codes and output formats follow plan 04.

### 1.5 GUI

- **Sidebar**: Queues enabled. Routes are `/queues` and `/queues/{name}`.
- **List**: a table with name, concurrency, active/limit, waiting count and a paused pill.
  It's live from list+watch.
- **Detail**:
  - The header shows config, with admin actions for pause/resume, edit concurrency and delete.
  - *Active* lists the jobs in `active`, live through a `JobFilter{queue}` store.
  - *Waiting* lists entries in order: position, job name, enqueued by (parent link), and
    waiting time. Users get remove; admins also get move up/down.
  - *Recent* shows finished jobs from the queue.
- **Job page**: a popped job's header shows "queue: name" (a link) and its time in the queue
  (`created_at − enqueued_at`).

---

## 2. Webhooks

### 2.1 Types (`metor-ci-types`)

`webhook.rs`:
```rust
pub struct Webhook {
    pub job: CreateJob,                    // the template (D91)
    #[serde(default)] pub when: Option<String>,
    #[serde(default)] pub verify: Verify,
    #[serde(default)] pub body_format: BodyFormat,
    #[serde(default)] pub secret_set_at: Option<DateTime<Utc>>,  // server-owned (D94)
}
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verify { #[default] None, Token { header: String },
                  HmacSha256 { header: String, prefix: Option<String> }, Github, Gitlab }
#[serde(rename_all = "snake_case")]
pub enum BodyFormat { #[default] Auto, Json, Form, Text }
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger { Webhook { webhook_id: WebhookId, delivery_id: DeliveryId } }
```
`Verify::header()` resolves the presets: `github` is `x-hub-signature-256` with `sha256=`,
and `gitlab` is `x-gitlab-token`. API types:
- `Delivery { id, webhook_id, received_at, headers, body: Option<String>, body_encoding: utf8|base64, outcome, job_id, entry_id }`
- `DeliveryOutcome { Created, Enqueued, Skipped, Rejected{code}, RenderFailed{message}, Invalid{violations} }`
- `HookResponse`
- `SetSecret { secret }`

**Renderer** (`template` feature, minijinja, D101), as `WebhookTemplate`:
- `WebhookTemplate::new(&Webhook) -> Result<Self, ValidationError>` compiles every string
  leaf and `when` up front. Errors give `template_syntax` (1024) with the JSON pointer of the
  leaf.
- Templated leaves are the job and task `name`, every `cmds` entry, `env_vars` values, string
  values and keys in `runner_selector`, and `queue` when given by name.
- Literal (D91) are task ids, task `depends_on` and env var names.
- `parent` set gives 1025.
- Strict undefined behavior. Filters are minijinja's built-ins plus `shell_quote`/`sh`
  (POSIX single-quote escaping).
- `render(&self, &Context) -> Result<Option<CreateJob>, RenderError>`: `None` when `when` is
  false. It is pure, so the CLI and the GUI use the same code.
- `Context::new(body: Value, query, headers, webhook, delivery)`.
- `BodyFormat::parse(content_type, bytes) -> Result<Value, _>`:
  - `auto` picks by Content-Type: JSON for `application/json` and `*+json`, form for
    `application/x-www-form-urlencoded`, text otherwise.
  - `form` decodes to a map. A repeated key becomes a list, and GitHub's `payload=` form field
    is *not* auto-unwrapped (`body.payload | fromjson` covers it; the server registers a
    `fromjson` filter).

Validation: `validate_webhook_create/update(name, &Webhook, actor)` checks the addressable
name, compiles the template, runs `validate_job_spec` on the template with its strings
treated as opaque, and requires `secret_set_at` to be server-owned (1110).

### 2.2 Receiving (`POST /hooks/{name}`, `http/hooks.rs`)

The route sits outside `/api/v1` and outside the `Authed` extractor, under the same body
limit (`max_body_bytes`; anything larger gives 3014 and no record).

1. Load the webhook by name, or answer 404 (not recorded).
2. **Verify** (D93):
   - Load the secret. A non-`none` mode with no secret gives `webhook_secret_missing` (2010).
   - `token`: constant-time comparison of the header against the secret.
   - `hmac_sha256`: HMAC-SHA256 of the raw body, hex, after stripping the prefix, compared in
     constant time.
   - A failure gives `webhook_signature_invalid` (2009), and the delivery is recorded as
     `rejected` with headers and **no body** (D95).
3. Parse the body according to `body_format`. A parse failure gives 400 `bad_request`,
   recorded as `rejected`.
4. Insert the delivery row first (its id goes into the context), then render.
   - `None` gives 200 `skipped`.
   - A render error gives 422 `webhook_render_failed` (3017), recorded as `render_failed`.
5. Create the job through `model::job::create` as `Actor::Webhook(id)` with
   `trigger = Webhook{..}`. A missing job name defaults to the webhook's name. A queued job
   enqueues normally (§1.2), and the entry carries the trigger.
   - Validation failure gives 422 with the 1xxx codes, recorded as `invalid`.
   - Success gives 201 `{delivery_id, job_id}` or `{delivery_id, entry_id}`.

Steps 4–5 share one transaction, and the delivery row's outcome is updated before commit.
Rejections and failures are recorded in their own short transaction. Stored headers always
drop the verify header plus `authorization` and `cookie`.

### 2.3 Storage

```sql
CREATE TABLE webhook_secrets (
  webhook_id bigint PRIMARY KEY REFERENCES objects(id) ON DELETE CASCADE,
  secret     bytea NOT NULL,
  set_at     timestamptz NOT NULL DEFAULT now());
CREATE TABLE webhook_deliveries (
  id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  webhook_id  bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
  received_at timestamptz NOT NULL DEFAULT now(),
  headers     jsonb NOT NULL,
  body        bytea,                -- null for rejected deliveries
  outcome     jsonb NOT NULL,
  job_id      bigint,               -- not a FK: jobs may be deleted
  entry_id    bigint);
CREATE INDEX webhook_deliveries_by_hook ON webhook_deliveries (webhook_id, id DESC);
CREATE INDEX webhook_deliveries_age ON webhook_deliveries (received_at);
```
- Secrets are stored in plaintext, because HMAC needs the key. The DB is already
  trust-critical, since it can create jobs.
- `PUT /webhooks/{ref}/secret` writes the row and stamps `secret_set_at` on the webhook (a
  normal versioned update, so watchers see it) in one transaction. `DELETE` clears both.
- **Pruner**: `tasks/prune.rs` gains a batch delete of deliveries older than
  `delivery_retention_hours` (new `[server]` key, default 168), under the existing advisory
  lock.

### 2.4 API

- `/api/v1/webhooks` provides CRUD and watch, with `WebhookFilter { name }`.
- `PUT`/`DELETE /webhooks/{ref}/secret` (admin; never readable).
- `GET /webhooks/{ref}/deliveries` lists deliveries newest first, paged, without bodies.
- `GET /webhooks/{ref}/deliveries/{id}` returns one delivery with its body.
- `JobFilter.webhook: Option<WebhookId>` is a fixed criterion on `trigger.webhook_id`.
- Auth: admin-only writes, and reads for every role (job tokens included, which is how a task
  fetches its payload).

### 2.5 Runner

`env.rs`: a job with `trigger = Webhook{webhook_id, delivery_id}` adds `METOR_CI_WEBHOOK_ID`
and `METOR_CI_WEBHOOK_DELIVERY` to the injected layer (D97). Nothing else changes, because
queues are invisible to the runner.

### 2.6 Client and CLI

`webhooks()` provides CRUD and watch, plus `set_secret`, `clear_secret`, `deliveries(ref, page)`
and `delivery(ref, id)`.

| Command | Notes |
|---|---|
| `webhook list\|get\|watch` | Pretty: name, verify, secret set, last delivery and outcome |
| `webhook create -f FILE` / `update -f FILE` | JSON or TOML. Compiles the template locally first; warns on `verify = none` and on `cmds` that interpolate without `sh` |
| `webhook secret set NAME [--generate\|--stdin]` | `--generate` prints 32 random bytes as hex once |
| `webhook secret clear NAME` | |
| `webhook deliveries NAME [--limit]` / `webhook delivery NAME ID [--body]` | |
| `webhook test NAME -f payload [--header k=v]... [--query k=v]... [--send]` | Without `--send` it renders locally and prints the job, or "skipped". With `--send` it POSTs to `/hooks/NAME`, signing with `--secret` when given |
| `webhook delete NAME` | |
| `job list --webhook NAME` | |

### 2.7 GUI

- **Sidebar**: Webhooks enabled. Routes are `/webhooks` and `/webhooks/{name}`.
- **List**: name, verify mode (with a warning pill for `none`), secret set, last delivery time
  and outcome.
- **Detail**:
  - The header shows the full hook URL to copy (from the page origin), the verify mode,
    secret status and admin delete.
  - Tabs: **Deliveries**, **Template** and **Jobs**.
    - *Deliveries*: outcome pills, links to the created job or entry, and a side panel with
      headers and a JSON tree of the body.
    - *Template*: read-only, syntax-highlighted.
    - *Jobs*: a `JobFilter{webhook}` table.
  - Deliveries have no watch, so the tab refreshes when opened and has a refresh button.
- **Job page**: the header shows "triggered by webhook name · delivery #id" (links).

---

## 3. Error codes (allocated in `00-overview.md`)

| Code | Name | HTTP |
|---|---|---|
| 1021 | `unknown_queue` | 422 |
| 1022 | `queue_with_depends_on` | 422 |
| 1023 | `bad_concurrency` | 422 |
| 1024 | `template_syntax` | 422 |
| 1025 | `webhook_parent` | 422 |
| 1109 | `queue_edit_not_allowed` | 403 |
| 1110 | `server_owned_field` | 422 |
| 2009 | `webhook_signature_invalid` | 401 |
| 2010 | `webhook_secret_missing` | 401 |
| 3016 | `queue_busy` | 409 |
| 3017 | `webhook_render_failed` | 422 |

Run `just gen-errors` afterwards. 1016's help text drops the "(e.g. queue)" example; the code
stays registered.

---

## 4. Tests

- **types**:
  - queue update validation, table-driven (actor × edit kind)
  - `next_pops`
  - `would_finish` agrees with reconcile (the skip cascade, allow_failure, and cancel cases)
  - renderer: every leaf class, literal identifiers, strict undefined, `sh` quoting (the
    `$(…)`, quote and newline cases), and `when`
  - body parsing for each format
  - HMAC against GitHub's documented test vector
- **wire fixtures**: `objects/queue.json`, `objects/webhook.json`, `delivery.json`,
  `job_popped.json`, `job_webhook.json`, plus `"queue_entry"`, `"enqueued_at"` and `"trigger"`
  as nulls in the existing job fixtures. New exchange scenarios: 13 enqueue/pop, 14 queue
  delete busy, 15 hook deliver/skip/reject.
- **server**:
  - `enqueue_when_full_202_then_pops_on_finish`, `fifo_order`
  - `concurrency_2`, `lower_concurrency_drains`, `pause_holds_unpause_pops`
  - `reaper_release_pops`, `cancel_pending_popped_releases`
  - `child_inherits_slot_no_deadlock`, `queued_with_depends_on_422`
  - `user_removes_entry`, `user_reorder_403`, `job_token_removes_own_child_only`
  - `delete_busy_409`
  - `enqueue_race_x200` (concurrent enqueues and finishes: `active.len() <= concurrency`
    always, every entry popped exactly once)
  - `lock_order_no_40p01` under the D54-style stress test
- **hooks**:
  - `github_hmac_ok`, `bad_sig_401_recorded_without_body`, `secret_missing_2010`
  - `gitlab_token`, `when_false_skips`, `render_undefined_422`
  - `rendered_invalid_422_violations`, `webhook_job_into_queue_carries_trigger`
  - `secret_never_in_events_or_get`, `verify_header_not_stored`
  - `deliveries_pruned`, `webhook_delete_cascades`
- **runner e2e**: a webhook job sees `METOR_CI_WEBHOOK_DELIVERY` and fetches its body with the
  job token.
- **CLI**: snapshots for the queue/webhook tables and `webhook test` output.
- **GUI**: reducer tests for queue entries, and `TestAppContext` tests for the queue detail
  (waiting order live) and webhook deliveries against `spawn_test_server`.

---

## 5. Milestones

Each one ends with `just check` and `just test` green.

1. **Q1 Types**: `Queue`, the new `Job` fields, `Ref<Queue>`, validators, `would_finish`,
   codes, fixtures.
2. **Q2 Server**: migration, `model::queue`, the job create/update/reap hooks, routes, policy,
   tests.
3. **Q3 Client and CLI** for queues.
4. **Q4 GUI** for queues, with the job header link.
5. **W1 Types**: `Webhook`, `Trigger`, the `template` feature renderer, body parsing,
   validators, fixtures.
6. **W2 Server**: tables, `/hooks/{name}`, secrets, delivery API, pruner, runner env, tests.
7. **W3 Client and CLI**, including `webhook test`.
8. **W4 GUI** for webhooks, with the job header link.
9. **Example**: `example/jobs/bench.toml` (two jobs into a `bench` queue with concurrency 1)
   and `example/webhooks/github-push.toml` (runs build-ci on pushes to main), plus README
   steps.

---

## Implementation notes

Choices made while finalizing the plan, beneath the level of the D-decisions:

- An entry id is the seq of its enqueue write, so it's globally unique without a new
  sequence.
- `QueueEntry` has no separate `enqueued_by`. The entry's `job.parent` serves for job-token
  removal scope.
- Template identifiers (task ids, task `depends_on`, env names) stay literal. Templating them
  would let a payload break the DAG or reach into the reserved `METOR_CI_*` space.
- The `github`/`gitlab` presets are `Verify` variants rather than CLI sugar, so the GUI can
  show them by name.
- A webhook job with no `name` takes the webhook's name.
- The `would_finish` pre-lock keeps runner task PUTs from serializing on the queue row.
- Unknown hook names get 404 without a record, so the deliveries table can't be filled through
  names that don't exist.

### Q1 (types), as built

- `Queue::pops_available`, `admits_directly`, `is_idle` and `position` hold the pop arithmetic.
  `QueueDerived { waiting }` gives lists the entry count.
- `Job::would_finish` (planned as `may_finish`) clones and reconciles the body. That's exact
  rather than conservative, because reconcile is deterministic and stamping doesn't change its
  outcome. So the late-lock fallback in §1.2 should never trigger.
- `Ref<R>` serializes as a JSON number (id) or string (name), so `CreateJob.queue` accepts
  both. `CreateJob::into_parts` stores only an id: the server resolves a name to `Ref::Id`
  first, and an unresolved name leaves `queue` empty. The CLI's local validation therefore
  can't apply the `depends_on` rule to a queue given by name; the server still does.
- Queue names are immutable, like runner names (`immutable_field`).
- `Trigger`, `WebhookId` and `DeliveryId` landed in Q1, so the job wire format changes once
  (`trigger` is null until W2).
- Registered codes: 1021–1023, 1109, 1110 and 3016. 1024, 1025, 2009, 2010 and 3017 are
  allocated in the overview and get registered with W1/W2.
- Until Q2, `model::job::create` rejects a non-null `queue` with `unsupported_field`, as
  before, so the server never creates a job that claims a queue it didn't admit it to.
- Fixtures: `objects/{queue,job_popped}.json` and
  `write/{create_queue,create_queue_min,create_job_queued,enqueued}.json`. Every job fixture
  and CLI JSON snapshot gained `queue_entry`, `enqueued_at` and `trigger` as nulls.

### Q2 (server), as built

- `model::queue` holds CRUD, plus `lock`, `lock_late`, `release` and `settle`. `settle` pops
  every entry that fits and writes the queue once. Every path that changes slots goes through
  it: create's direct admission excepted, which pushes onto `active` itself.
- `Tx::update_at_seq` builds the new spec from the seq the write takes, which is how an entry
  gets its id without a separate sequence.
- `ObjectQueries::find_ref`/`get_ref` look an object up by id or name for any `Resource`.
  Runners use them too.
- `model::job::create` returns `Created::{Job, Enqueued}`; `POST /jobs` answers 201 or 202.
  The request is stored in the entry as sent, with `parent` filled and `queue` normalized to
  the id.
- Lock order:
  - `create` locks the parent and queue in ascending id order.
  - `update` decides from the body (`put.spec.queue` plus `would_finish`), so a PUT that can't
    finish a job takes no queue lock. A body whose `queue` differs from the stored one fails
    validation as an immutable-field change.
  - `reap` reads the job unlocked to learn its queue, then locks queue and job in that order.
- A job whose queue was deleted (possible for an inheriting child, D88) finishes normally:
  `release` finds no queue and does nothing.
- Inheritance applies only to `Actor::Job(n)` with job n non-terminal and in the same queue,
  so grandchildren inherit through their parent.
- The job-token block now allows `operation("update"), resource("queue")`. Job tokens
  attenuated before this change can't edit queues until they're re-minted (24h at most).
- Migration `m20261128_000003_job_queue`: partial expression index `objects_job_queue`.
- Exchange scenario 13 covers create, admit, enqueue, busy delete, cancel, and the pop.
  `db_queue_non_null_422` became `db_unknown_queue_422`.
- The client still decodes only a 201 from `POST /jobs`. Q3 adds `CreateJobOutcome`.

### Q3 (client and CLI), as built

- The generic `Api::create` still decodes only a created object. `Api<Job>::submit` reads the
  status and returns `CreateJobOutcome::{Created, Enqueued}`. The CLI and anything that may
  name a queue use `submit`. Existing callers of `create` are unchanged.
- `Api<Job>::find_popped(queue, entry)` and `Api<Queue>::{remove_entries, await_entry}`.
  `await_entry` GETs the queue and watches it from that version; once the entry is gone it
  looks for the popped job (`EntryOutcome::{Popped, Removed}`). A deleted queue counts as
  gone.
- CLI:
  - `queue list|get|create|update|remove|move|delete|watch`, `job run --queue` (conflicts
    with `--depends-on`), `job list --queue`, and a `queue` line on `job get`.
  - Raw output of an enqueued job is `entry:<id>`, so a script that captures a job id fails
    loudly instead of misreading it. JSON prints the `Enqueued` body.
  - `--wait`/`-F` on an enqueued job shows a spinner until the pop, then follows the job. A
    removed entry exits 21 (cancelled). Ctrl-C detaches, or with `--cancel-on-interrupt`
    removes the entry.
  - `queue move` clamps the target position to the end of the queue.

### Q4 (GUI), as built

- The sidebar's Queues entry is live, with routes `/queues` and `/queues/{name}` and the `g q`
  chord. `/queues/{id}` works too, which the job header uses because a job knows only its
  queue's id.
- The list is a `Table` of name, active/limit, waiting count and a state pill: `paused` uses
  the queued tone, since metor-gpui has no warning tone, and otherwise `running` or `idle`.
- Detail page:
  - Header: admin controls for pause/resume, concurrency −/+ and delete (with confirmation).
  - Cards: slots and creation time; the waiting entries in order, each with Remove and, for
    admins, ↑/↓; the running jobs (`JobFilter{queue, state: active}`, so inheriting children
    show too); and recent finished jobs, paged.
  - Writes go through the client's `retry_on_conflict`/`remove_entries`. Errors show on the
    page, and a busy delete explains why.
- The job header shows `Queue #id · waited …` for jobs in a queue.
- `job_rows` moved from the runner page into `views::common` for reuse.
- Not yet checked in a real browser; `TestAppContext` covers the list and the detail page's
  live entries, removal and pop.

### W1 (types), as built

- New dependencies: `minijinja` 3.1 (features `serde`, `json`) and `form_urlencoded`, behind
  `metor-ci-types`'s `template` feature. The server enables it now. minijinja 3 converts serde
  values with `Value::from(Serde(x))`.
- `Webhook` uses `WebhookDerived { secret_set }`. `Verify` has `scheme()`, which expands the
  presets and lowercases the header, and `header()`, the header never stored with a delivery.
- `WebhookTemplate::new` compiles every templated leaf and `when`; `render` evaluates `when`,
  then renders each leaf. Rendering walks the serialized `CreateJob`, so tag values such as
  `"kind": "exact"` are rendered too: identity unless they contain template syntax.
- Filters are minijinja's built-ins plus `shell_quote` (alias `sh`) and `fromjson`, which
  unwraps GitHub's form-encoded `payload=`.
- `BodyFormat::parse` lives in the `template` module. A form key that repeats becomes a list.
- `validate_webhook_create`/`update` are behind the `template` feature, since they compile
  the template. Template job-spec violations are reported under `/job`.
- Allocated one more code than the overview listed: 1026 `bad_header_name`, for custom verify
  headers. 3017 `webhook_render_failed` is registered now, because `RenderError` carries it
  for the CLI's local dry run.
- `Actor::Webhook` may create root jobs only; a template `parent` fails with
  `webhook_parent`. It can't update jobs or queues (`role_not_allowed`).
- API types `CreateWebhook`, `WebhookFilter`, `SetSecret` (its `Debug` hides the secret),
  `Delivery`, `DeliveryOutcome`, `DeliveryList` and `HookResponse`, plus `JobFilter.webhook`.

### W2 (server), as built

- New dependencies: `hmac`, `sha2`, `subtle`, `hex`, `base64` and `form_urlencoded` on the
  server. Codes 2009 and 2010 are registered.
- Migration `m20261128_000004_webhooks`: `webhook_secrets`, `webhook_deliveries` (ids from
  `webhook_delivery_seq`) and the partial index `objects_job_webhook`. Both tables
  cascade-delete with their webhook.
- `model::webhook::deliver`:
  - Takes the delivery id from the sequence before rendering, so templates see
    `delivery.id`.
  - Order: verify → parse → `when`/render → `job::create_in` with `Actor::Webhook` and the
    trigger, plus the delivery row in the same transaction. Every failure after the name
    lookup is recorded in its own statement. A failure to record is logged and never hides
    the sender's error.
  - Body parse failures are recorded *with* the body (they passed verification); verification
    failures without.
  - Headers stored and shown to templates drop the verify header, `authorization` and
    `cookie`.
- `job::create` became `create_in(&mut Tx, actor, req, trigger)` plus a committing wrapper.
  `trigger` lands on the job, or on its queue entry when enqueued.
- A rendered job with no `name` takes the webhook's name.
- `PUT`/`DELETE /webhooks/{ref}/secret` write the secret table and stamp `secret_set_at`
  (a normal versioned update) in one transaction. Secrets are 1–1024 bytes.
- The delivery list is paged with `PageParams` (newest first, `after` cursor) and leaves
  bodies out. A single read returns the body, base64-encoded when it isn't UTF-8.
- Every role may read webhooks and deliveries; writes need admin, via the policy's default
  deny.
- The pruner removes deliveries past `delivery_retention_hours` (default 168) after the event
  prune, under the same advisory lock.
- The runner injects `METOR_CI_WEBHOOK_ID` and `METOR_CI_WEBHOOK_DELIVERY` from
  `Job.trigger`.
- No exchange scenario for `/hooks`: the exchange harness only covers `/api/v1`. The
  delivery flow is covered by `tests/webhooks.rs`, including GitHub's published HMAC vector
  (unit test).

### W3 (client and CLI), as built

- Client: `webhooks()`, `Api<Webhook>::{set_secret, clear_secret, deliveries, delivery,
  deliver}`, and `Client::hook_url(name)`. `deliver` posts to `/hooks/{name}` without the
  bearer token, as an outside service would, with the query passed separately.
- CLI: `webhook list|get|create -f|update -f|delete|secret set|secret clear|deliveries|
  delivery|test|watch`, and `job list --webhook`.
  - `create` and `update` read the same file format (`CreateWebhook`, JSON or TOML), and run
    the server's validation locally first. They warn on `verify = none` and on any `cmds`
    whose `{{ … }}` doesn't end in `| sh` or `| shell_quote`. `update` refuses a file that
    names a different webhook.
  - `secret set` prompts on a terminal, or takes `--stdin` or `--generate` (32 random bytes
    as hex, printed once; raw output is the bare secret).
  - `test` renders locally with the shared renderer and validates the rendered job, printing
    it (or `skipped`). The context uses delivery id 0 and the verify header is withheld,
    as on the server. `--send` posts for real; `--secret` signs (HMAC) or sets the token
    header for the webhook's verify mode.
  - `delivery --body` prints only the stored body.
- Exit codes: a local render failure exits 7 (like a 422), a payload that doesn't parse
  exits 2.

### W4 (GUI), as built

- The sidebar's Webhooks entry is live, with routes `/webhooks` and `/webhooks/{name}` (an id
  works too) and the `g w` chord.
- The list shows name, a verify pill (failure tone for "open to anyone" or "no secret", since
  such a webhook either accepts everyone or rejects everything), and `when`.
- Detail page:
  - Header with admin delete.
  - A card with the hook URL from the client's `hook_url` (correct even when the API isn't
    same-origin), selectable for copying; the verify mode; when the secret was set, or the
    CLI command to set one; and `when`.
  - Three tabs via the segmented selector:
    - *Deliveries*: loaded on open and on Refresh, paged with Load more. Rows show outcome
      pills and job links. Selecting a row opens a side card with the outcome detail
      (render error, violations), headers and the body: a JSON tree when it parses, text
      otherwise.
    - *Template*: read-only pretty JSON.
    - *Jobs*: a paged `JobFilter{webhook}` store.
- The job header shows `Trigger: webhook #id · delivery N` for webhook jobs.
- Not yet checked in a real browser; a `TestAppContext` test covers the list, the delivery
  order, Refresh and the side panel's body.
