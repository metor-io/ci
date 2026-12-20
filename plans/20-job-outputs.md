# Plan 20: Job outputs

D23 deferred artifacts and left a placeholder, `artifacts: Vec<serde_json::Value>`, on
finished task states. This plan designs what jobs produce besides logs and state:

- **files**, such as tarballs, binaries and reports;
- **test reports**: JUnit results parsed into pass/fail counts and a list of every case;
- **annotations**: markdown cards a job puts on its page, Buildkite-style;
- **actions**: specs a job publishes for people to run later, such as "Deploy this build".

All four are one object type, `artifact`, with a kind.

Decisions: D182 (artifact object), D183 (storage), D184 (upload), D185 (retention), D186 (test
reports), D187 (annotations), D188 (actions), D189 (action rights), D190 (GUI), D191 (download
links), D202 (presigned uploads), D203 (no store configured), D204 (MinIO for dev and tests). Branch
`job-outputs` off `cli-contexts`, which contains `gui-polish`, so the `artifact` CLI gets
contexts and private CAs (plan 21).

## 1. The artifact object (D182)

`artifact` joins `objects` as a new `ObjectType`: versioned, evented and watchable like every
other type. An artifact belongs to a job, and to a task when a task made it.

```rust
pub struct Artifact {
    pub job: JobId,
    pub task: Option<TaskKey>,
    #[serde(flatten)]
    pub kind: ArtifactKind,
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactKind {
    File {
        /// Relative to the job's work directory, as uploaded.
        path: String,
        content_type: String,
        /// Server-owned, set when the bytes are stored.
        blob: BlobState,
    },
    TestReport {
        /// The file it was parsed from.
        path: String,
        format: TestFormat,          // junit
        counts: TestCounts,          // passed, failed, errored, skipped, duration
        blob: BlobState,             // the normalized cases (D186)
    },
    Annotation {
        context: String,             // [a-z0-9_.-]{1,64}, default "default"
        style: AnnotationStyle,      // info | success | warning | error
        body: String,                // CommonMark, at most 64 KiB
    },
    Action {
        label: String,
        description: Option<String>,
        program: String,             // Starlark, checked like a spec (D139)
        inputs: Vec<Input>,          // server-owned, read from `main` on create (D141)
    },
}

#[serde(tag = "state", rename_all = "snake_case")]
pub enum BlobState {
    /// Size and digest as declared on create; S3 rejects a PUT whose bytes differ (D202).
    Uploading { size: u64, sha256: String /* hex */ },
    Ready { size: u64, sha256: String },
    Expired { size: u64, sha256: String, expired_at: DateTime<Utc> },
}
```

- **Names:** the object's `name` is the path, the context or the label. Artifact names aren't
  unique, so the D19 index excludes `artifact` as it does `job`.
- **Uniqueness:** a partial unique index on `(job, context)` for annotations, so one context
  holds one card.
- **Mutability:** files and test reports change only by the server (blob state). Annotations
  change by `PUT`, which replaces body and style. Actions are immutable.
- **Project:** an artifact is in its job's project (D159), set by the server. The routes are
  flat by id, and `ArtifactFilter` takes `project` as the other filters do.
- **Filters:** `ArtifactFilter { job, task, kind, spec, spec_run, project }`, all watchable; `job`
  and `kind` take comma lists. `spec` and `spec_run` match every job's artifacts in a spec run,
  through `spec_run`, which the server copies from the job.
- **Deletion:** deleting a job deletes its artifacts in the same transaction, with their events,
  using an index on `payload->'job'`. Their keys are queued in `blob_deletions` in that
  transaction, and the artifact sweeper deletes the bytes.
- **Wire:** the D23 `artifacts` field leaves `TaskState`. Fixtures change.

## 2. Storage (D183, D203, D204)

```toml
[server.artifacts]
bucket = "metor-ci"
endpoint = "https://s3.us-east-1.amazonaws.com"   # or MinIO, R2, Garage, …
# public_endpoint = "https://s3.example.com"       # what browsers and the CLI reach, if not endpoint
# runner_endpoint = "http://minio.ci.svc:9000"     # what runners and their tasks reach, if not endpoint
region = "us-east-1"
prefix = "artifacts/"
path_style = false                # true for most MinIO setups
# access_key_id = "…"             # else the standard AWS environment and instance metadata
# secret_access_key_path = "/etc/metor-ci/s3.secret"
max_artifact_bytes = 1073741824   # 1 GiB
retention_days = 30               # D185; 0 keeps them until their job is deleted
upload_url_secs = 3600
download_url_secs = 300
```

- **S3 only:** any S3-compatible store. There is no filesystem store, so every blob can be
  reached through a presigned URL.
- **Bytes skip the server:** the server holds the credentials and signs URLs. Runners, the CLI
  and the browser PUT and GET against S3 directly (D202, D191) and never see credentials. The
  server itself only HEADs, deletes and lists.
- **Keys:** `{prefix}{job}/{artifact id}`, so deleting a job's blobs is one prefix.
- **`public_endpoint`:** SigV4 signs the host, so URLs are signed for the host clients reach. A
  MinIO at `http://minio:9000` inside a cluster works for runners but not for a browser. The
  server's own calls use `endpoint`.
- **CORS:** the Tests tab fetches case lists from wasm, so the bucket needs a CORS rule allowing
  `GET` from the GUI's origin. Downloads are navigations and need none. `just s3-up` sets the
  rule, and the example README shows it.
- **TLS:** clients reach S3 with the same TLS setup as the server (D194), so a context's trusted
  CA, or `--ca-cert`, covers an S3 endpoint behind the same private CA. Trust on first use probes
  only the metor-ci server.
- **No store configured (D203):** files and test reports are disabled. Creating one fails with
  `artifacts_disabled`, and the runner writes one `system` log line for a task's declared globs
  and skips them. Annotations and actions have no bytes and still work.
- **Signing:** `object_store`'s signer signs only the host, which can't pin the length and
  checksum D202 needs. The crate is chosen in O1 (aws-sdk-s3's presigning or rusty-s3), checked
  against MinIO that a PUT with different bytes is rejected.

**Dev and tests (D204):** MinIO, like Postgres, comes from `nix develop`.

- `just s3-up` starts MinIO on `127.0.0.1:54330` with its data in `.dev/minio`, and creates the
  `metor-ci` bucket and its CORS rule with `mc`.
- Tests that need S3 read `TEST_S3_ENDPOINT`, `TEST_S3_ACCESS_KEY` and `TEST_S3_SECRET_KEY`,
  which the dev shell sets as it sets `DATABASE_URL`. They aren't the `AWS_*` names, so a
  developer's real credentials aren't shadowed. Each test uses its own prefix.
- CI's test task starts MinIO as a child of the task shell, as it does Postgres.
- The example setup starts it too, and `example/k8s` gains a MinIO deployment.

## 3. Upload (D184)

**Endpoints:**

| Endpoint | What |
|---|---|
| `POST /artifacts` | Create any kind. Files and test reports declare `size` and `sha256` and start `uploading`. An annotation with a context its job already has replaces that one (200). |
| `POST /artifacts/{id}/upload` | A presigned PUT for an uploading artifact: `{url, headers, expires_at}`. |
| `POST /artifacts/{id}/complete` | After the PUT. The server HEADs the object, checks its size and checksum, and sets `ready`. Missing or different bytes are 409 (`artifact_upload_mismatch`). |
| `POST /artifacts/{id}/link` | A presigned download URL (§4), for the CLI and the browser. |
| `PUT /artifacts/{id}` | Annotations only: replace body and style. |
| `DELETE /artifacts/{id}` | Admins, or `delete` on jobs. |
| `GET /artifacts/{id}/watch` | One artifact's events, as the other `{id}/watch` routes give. The job page follows the action that made its job with it. Added after the fact: the GUI called it before the server served it, and in a browser the missing route meant endless reconnects that queued every other socket. |

**Rights:** a job token may create artifacts of every kind on its own job and update its own
annotations. Everyone with `read` reads them. `complete` is rejected once a blob is `ready`.

**Presigned uploads (D202):**

- The PUT URL signs `Content-Length`, `Content-Type` and `x-amz-checksum-sha256`, so S3 itself
  rejects bytes that differ from what was declared. A declared size over `max_artifact_bytes`
  fails on create (`bad_artifact`).
- URLs last `upload_url_secs` (1 hour). An upload that's never completed is deleted, object and
  bytes, by the reaper an hour after its URL expires.
- The PUT carries no bearer token.

**Declared globs.** `CreateTask` gains `artifacts: Vec<String>` and `junit: Vec<String>`, and
Starlark's `task()` gains `artifacts = []` and `junit = []`. Globs are relative to the job's
work directory and may not leave it.

- When the task's process exits, whatever its result, the runner expands the globs, uploads each
  match as a file, and parses and uploads each `junit` match as a test report (§6).
- This happens **before** the task's terminal PUT, so a finished task has its outputs.
- Upload failures are written to the task's `system` log stream and don't change the task's
  result.

**The CLI, from inside a task:**

```sh
metor-ci artifact upload dist/*.tar.gz            # files of the current task
metor-ci artifact upload --junit target/nextest/ci/junit.xml
metor-ci artifact list [--job ID] [--task KEY]
metor-ci artifact download ID|PATH [-o DIR]       # PATH looked up in the current job
```

`upload` defaults to the current job and task (`METOR_CI_JOB_ID`, `METOR_CI_TASK_KEY`), as
`meta` does. Client methods: `Api<Artifact>::upload` (create, PUT, complete), `download` (link,
GET) and `list`.

## 4. Download links (D191)

A browser can't attach the bearer token to a plain link or an `<a download>`, and fetching a
file into memory doesn't scale to large ones. So every download, from the CLI or the GUI, starts
by asking the server for a presigned S3 GET.

- **`POST /artifacts/{id}/link`** needs `read` and a `ready` blob. It answers `{url,
  expires_at}`, signed for `public_endpoint`. An expired blob is 410.
- The URL signs `response-content-disposition: attachment; filename="…"` and
  `response-content-type`, so the browser saves the file under its own name.
- Links last `download_url_secs` (**5 minutes**).
- **What a link grants:** one object's bytes until it expires, to whoever holds the URL. Links
  aren't recorded and can't be revoked; the short lifetime is the limit. S3 serves range
  requests, so a resumed download within the window succeeds.

## 5. Retention (D185)

- Artifacts are deleted with their job (§1).
- **Expiry:** files and test reports older than `retention_days` have their bytes deleted by the
  reaper. Their objects stay, moved to `BlobState::Expired`, so pages still list them, greyed,
  with their size.
- Annotations and actions have no bytes and live as long as their job.

## 6. Test reports (D186)

The runner and the CLI parse JUnit XML; the server never parses XML.

- **Parsing:** `metor-ci-types::tests` (native only, behind a `junit` feature) reads JUnit's
  common dialects (Ant, Maven Surefire, pytest, cargo-nextest, jest) into:

  ```rust
  pub struct TestCase {
      pub suite: String,
      pub name: String,
      pub classname: Option<String>,
      pub status: TestStatus,         // passed | failed | errored | skipped
      pub duration_ms: Option<u64>,
      pub message: Option<String>,
      /// stdout, stderr and the failure text, for cases that didn't pass.
      pub output: Option<String>,
  }
  ```

- **Storage:** the report's object holds the counts. **Every case** goes to the store as the
  report's blob: a JSON array of `TestCase`, with `output` capped at 16 KiB per case. The raw XML
  is not kept unless it's also declared as a file.
- **Counts on jobs:** the GUI sums the counts of a job's reports, so no job field is needed.
- Other formats (TAP, nextest's JSON) can parse into the same `TestCase` later, with a new
  `TestFormat`.

## 7. Annotations (D187)

```sh
metor-ci annotate --style warning --card clippy < clippy.md
metor-ci annotate "Deployed to **staging**: https://staging.example"
metor-ci annotate --card clippy --remove
```

- They attach to the task's **job**. Writing an existing context replaces its card.
- **Where they show:** on the one page for runs and jobs (D192), a run as subject shows every
  job's annotations, each labelled with its job. A job as subject shows its own, and a root job
  also shows its family's, labelled the same way.
- **Rendering:** CommonMark (headings, emphasis, lists, code, tables, links) through
  `pulldown-cmark` into gpui elements, in a new metor-gpui `Markdown` element. Raw HTML is shown
  as text. Links open in a new tab. Cards are styled by `style` with the state palette's tones.

## 8. Actions (D188, D189)

*Actions were replaced by optional gates in plan 26 (D291) and removed.*

A task publishes a spec for people to run later, as a button on the job's pages.

```sh
metor-ci action add --label "Deploy" --description "Ship this build to staging" -f deploy.star
```

- **Checked on create** like a saved spec (D139, D141): the server reads `main`'s inputs and
  stores them on the action, and a bad program fails the upload.
- **An action, not a gate:** nothing waits on it. It can be run any number of times while its job
  exists.
- **Running it:** `POST /artifacts/{id}/run` with args, checked against the inputs. The program is
  evaluated as a spec is, and its jobs are created as **plain root jobs** in the publishing job's project with a new
  trigger,
  `Trigger::Action { artifact_id }`, and `created_by` the user who ran it. There is no spec run
  and no run number. `JobFilter` gains `action`, so the publishing job's page lists the jobs each
  action made. This is a wire change.
- **Rights (D189):** `run` on resource `artifact`, with a glob on the action's label (D105
  grants), so a binding can limit `Deploy*` to a group. The `admin` and `user` roles have it by
  default, as for specs (D137). Job tokens cannot run actions.
- The program can see the publishing job through a builtin context value, `ctx.action.job`, the way
  webhook runs see their delivery.

## 9. GUI (D190)

- **Tabs:** Graph | Tasks | Timeline | **Artifacts** | **Tests** (D175's switch). What they
  show follows the page's subject (D192):
  - **A run:** every job's outputs, each labelled with its job.
  - **A job:** its own outputs, with a toggle to include its whole family.
- **Artifacts tab:**
  - Files grouped by task, with path, size, age and a download button.
  - Expired files are greyed.
  - Test reports also appear here, as their source file.
- **Tests tab:**
  - Totals as a bar.
  - Failed and errored cases first, each expandable to its message and output, with a link to the
    task's log.
  - Then a searchable, sortable table of every case (name, suite, status, duration), loaded from
    the case lists, fetched through download links when the tab opens (the fetch that needs the
    bucket's CORS rule, §2).
- **Annotations:** cards under the header, newest context last, collapsible when there are many.
- **Actions:** buttons in the header beside Re-run, and in the job's row menu (D181). Each opens
  the Run dialog built from its inputs (D143), and goes to the new job.
- **Pills:**
  - Task rows show `3 files` and `120 passed · 2 failed` pills.
  - Job and run rows show the test totals as a status pill when there are reports.
- **Downloads:** the download button asks for a link (§4) and opens it, so the browser
  downloads straight from S3. The link is fetched on click, never rendered ahead, so a page
  left open doesn't hold stale links.

## 10. Error codes

Allocated with `just gen-errors` when built, from the next free code in each range:

- **validation (1xxx):** `bad_artifact` (paths, globs, contexts, sizes) and `bad_action`;
- **server (3xxx):** `artifact_store_failed`, `artifact_not_ready` (409), `artifact_expired`
  (410), `blob_already_uploaded` (409), `artifact_upload_mismatch` (409) and
  `artifacts_disabled` (501);
- **runner (4xxx):** `artifact_upload_failed` and `test_report_parse_failed`.

## 11. Milestones

| # | Scope |
|---|---|
In build order. O1 and O2 land together, since the types can't be tested without the server.
Files and test results then work end to end, CLI to GUI, before annotations and actions.

| # | Scope |
|---|---|
| O1 | Types: `Artifact`, kinds, filters, codes, fixtures; D23 field removed. Storage config, the S3 store and presigning. `just s3-up`, MinIO in CI's test task. |
| O2 | Server: CRUD, presigned uploads and `complete`, download links, rights, job deletion cascade, reaper expiry, abandoned uploads and sweep. Client. MinIO in `example/k8s`. |
| O3 | Runner globs and the `artifact` CLI; JUnit parsing and test reports. This repository's CI declares nextest's JUnit output (a `ci` profile in `.config/nextest.toml`) and the `dist/` bundle, so the GUI has real data. |
| O4 | GUI: Artifacts and Tests tabs, pills, downloads. |
| O5 | Annotations: `annotate` CLI, metor-gpui `Markdown`, cards. |
| O6 | Actions: `action add`, run endpoint, `Trigger::Action`, the `action` right, dialog. |

## Implementation notes

- **Choices made while planning:** blob keys by job, `max_artifact_bytes`, uploading before the
  terminal PUT and logging upload failures without failing the task, the `(job, context)` unique
  index, the 16 KiB cap on case output, `ctx.action.job`, the 5-minute download links, and the
  family toggle on the Artifacts and Tests tabs.
- **S3 only.** The first draft also had a filesystem store, with bytes streamed through the
  server and HMAC-signed `/dl/` links keyed by a `server_secrets` table. The user dropped the
  filesystem store so every blob can use presigned URLs (D183, D191, D202), which removed the
  links, the table and `download_link_invalid`.
- **Choices made for S3:** `public_endpoint`, explicit credential keys beside the AWS
  environment, the 1-hour upload URLs, a separate `complete` call, reaping abandoned uploads,
  501 for `artifacts_disabled`, MinIO's port 54330, the `TEST_S3_*` variables, and reusing the
  context's CA for S3.
- **After plan 19's one page (D192):** the user chose how outputs follow the page's subject: a
  run shows every job's, a job its own with the family toggle. The milestones were reordered so
  the GUI tabs come before annotations and actions, and our own CI became O3's first user.
- **Actions were first called offers.** The user renamed them before building (D188): offer
  read oddly, and action fits every use (deploys, publishing docs, a rerun with debug).

### O1 and O2 (types, store, server, client), as built

- **Signing: rusty-s3.** It is sans-IO and signs extra headers, so the upload URL covers
  `content-length`, `content-type` and `x-amz-checksum-sha256`. Checked against MinIO: other
  bytes of the same length fail the checksum, another length or checksum header fails the
  signature, and a PUT without the checksum header is refused. The server's own requests (HEAD
  with checksum mode, DELETE) are signed the same way and sent with reqwest.
- **Upload URLs have their own endpoint,** `POST /artifacts/{id}/upload`, rather than riding on
  the create response. Creating stays the generic `Api::create`, and a client whose URL expired
  can ask again.
- **`complete` on a ready artifact returns it** instead of `blob_already_uploaded`, so a client
  can retry it after a lost response. `blob_already_uploaded` is what `/upload` answers then.
- **`runner_endpoint`.** Kubernetes needs URLs for two hosts: browsers on the node reach MinIO
  through the Ingress, runners through the cluster service. URLs asked for with runner and job
  tokens are signed for `runner_endpoint`, everyone else's for `public_endpoint`; both default
  to `endpoint`.
- **Credentials** are `access_key_id` with `secret_access_key_path`, or `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`. Instance metadata and web identity (IRSA) are
  not supported yet; they would need the AWS credential chain.
- **Byte deletion goes through a queue.** Deleting an artifact, its job, or expiring it inserts
  its key, without the store's prefix, into `blob_deletions` in the same transaction; the
  sweeper deletes the bytes and the row. So nothing lists the bucket, and no orphan sweep is
  needed.
- **The sweeper** is its own task (`tasks/artifacts.rs`), every `sweep_interval_secs` (300) under
  an advisory lock: expiry, uploads still `uploading` an hour after their URL expired, then queued
  deletions, 500 at a time.
- **Rights.** The job-token block gains `create` and `update` on `artifact` with
  `object_parent({job})`, and the policy a matching rule; the server names the artifact's job as
  `object_parent`. Job tokens minted by older runners lack it until those runners are upgraded.
  Users and plain runner tokens read artifacts but don't write them. Deleting one is authorized
  as deleting its job.
- **Names:** `BlobState` says `sha256` rather than `digest`, and the filter `spec`/`spec_run`
  as `JobFilter` does, rather than `run`. The artifact carries the job's `spec_run`.
- **The action kind** waits for O6, with its wire change.
- **Codes:** `bad_artifact` 1037; `artifact_store_failed` 3029 (502), `artifact_not_ready` 3030,
  `artifact_expired` 3031, `blob_already_uploaded` 3032, `artifact_upload_mismatch` 3033,
  `artifacts_disabled` 3034 (501); and `client_store_failed` 5013 for a store refusing a
  transfer.
- **CORS:** MinIO applies one server-wide setting, `MINIO_API_CORS_ALLOW_ORIGIN`, which allows
  every origin by default, so `just s3-up` sets no bucket rule. A store such as AWS S3 needs one
  for the Tests tab.
- **Kubernetes:** MinIO is built by Nix (`.#minio-image`) like the other images, its bucket is
  made by a `postStart` hook, and an Ingress sends `/metor-ci-artifacts` to it so presigned
  URLs for `http://127.0.0.1` work from the node. Not yet deployed or built here: the manifests
  and the image were only evaluated.
- **D23's field** is gone from `TaskState`; stored payloads that still carry it parse, since
  unknown fields are ignored.


### O3 (runner globs, the `artifact` CLI, JUnit, our CI), as built

- **Task fields.** `Task` and `CreateTask` gain `artifacts` and `junit`, omitted from the wire
  when empty, so existing fixtures and snapshots don't change. They're immutable after create,
  carried by the GUI's rerun, and checked on create: at most 32 per list (`MAX_TASK_GLOBS`),
  each a relative path with no empty, `.` or `..` part and a valid glob (`bad_artifact`).
  Starlark's `task()` and `.ci/metor_ci.py`'s `task()` take both.
- **Expansion** uses the `glob` crate under the escaped work directory, with `*` stopping at
  `/` and `**` crossing it. Only regular files count, each once. A match that resolves outside
  the work directory through a symlink is skipped. A glob that matches nothing, and each skip,
  is a line in the task's `system` log.
- **When:** after the process exits, before the log's final flush and the terminal PUT, in the
  future that used to only flush the log. Uploads are skipped while the runner aborts. A
  task that failed to spawn has no outputs.
- **Authentication:** the runner uploads with the job token through `Client::with_token`, since
  runner tokens can't write artifacts. `ControlPlane` gains `upload_file` and `upload_report`.
- **Failures** are logged as `MCI-4010: uploading dist/x failed: …` and
  `MCI-4011: junit.xml isn't a JUnit report: …`, and never change the task's result. When the
  server answers `artifacts_disabled`, the runner says so once and uploads nothing more.
- **Uploads stream.** `Api<Artifact>::upload_file` (native only, `client/src/upload.rs`)
  hashes the file, then streams it as the PUT body. The content type comes from the extension
  (html, txt, json, svg, wasm, gz and so on), else `application/octet-stream`, so downloads
  open well. `upload_report` uploads the JSON case list. `client_file_failed` (5014) is a local
  file that can't be read.
- **JUnit** lives in `metor-ci-types::test_report` rather than `tests`, which reads as a test
  module. `TestCase`, `TestStatus` and `TestReport` are always built, for the GUI's Tests tab;
  `TestReport::parse_junit` is behind the `junit` feature (roxmltree). It takes the root's
  `time` as the duration, else the sum of its suites'. nextest's `<flakyFailure>` and
  `<rerunFailure>` don't fail a case. Output keeps its last 16 KiB.
- **CLI:** `metor-ci artifact upload [--junit] [--job] [--task] PATHS…`, `list [--job] [--task]
  [--kind]`, `get ID` and `download ID|PATH [--job] [-d DIR | --stdout]`.
  - `download` takes `-d`/`--dir` rather than the plan's `-o`, which is the global output
    format.
  - Uploads are named relative to `$METOR_CI_WORKDIR` when inside it, as the runner names
    them; else as given when relative and below the current directory; else by file name.
  - `list` without a job, outside a task, lists the current project's.
  - A path given to `download` is looked up among the job's files and test reports.
- **Our CI:** the test task runs nextest's `ci` profile, which writes JUnit, and declares
  `src/target/nextest/ci/junit.xml`: nextest's store is the workspace's own `target/nextest`,
  not CARGO_TARGET_DIR, so the report is in the checkout. (The first version copied it from
  the shared target dir, where it never was.) The `web` task declares `src/dist/**/*`.
- **Tests:** unit tests for parsing, globs, names and validation. The fake control plane records
  uploads with the number of PUTs before them, to check they precede the terminal PUT.
  `db_e2e_outputs_reach_the_store` runs a real runner, server and MinIO: declared globs and a
  failing task, plus `artifact upload` and `download` from inside the task with its job token.

### O4 (GUI tabs, pills, downloads), as built

- **One store per page.** The page opens one live `Store<Artifact>`: a run's by `spec` and
  `spec_run`, else the family's by job ids (the subject alone until the family loads). It is
  reopened when the family's members change. The tabs filter it to the subject, so switching
  subjects fetches nothing. `ArtifactFilter` gained a client-side `Matches`.
- **Tabs:** Artifacts and Tests on jobs (`/jobs/{id}/artifacts`, `/jobs/{id}/tests`) and on the
  run (local state, like its Graph and Jobs). On a job they keep the side panel log, so a
  failed case's Log link opens its task's log beside the tab (`/jobs/{id}/tests/tasks/{key}`).
- **"Family" means the job and its child jobs, all the way down.** The toggle reads "Include
  child jobs" and shows only when the job has children. Outputs spanning jobs (a run, or the
  toggle on) are labelled `#id name › task`.
- **Artifacts tab:** groups by job and task, each row with the path, a counts pill for test
  reports, size, age and Download. Uploading rows show a pill and expired ones are dimmed,
  neither with a button. Annotations are left for O5.
- **Tests tab:**
  - The totals bar puts failed and errored together in the failure tone.
  - Up to 100 failed and errored cases are listed first, each expanding to its message and
    output; any more are in the table.
  - The table (status, name, suite, duration, from) sorts failures first and searches name,
    suite and classname.
  - Cases are fetched per report on first view and kept, since a ready report never changes.
    An expired report, or one whose cases fail to load (a store without CORS), says so above
    the table.
- **Downloads** fetch the link on click and assign it to `window.location`. The
  `attachment` disposition makes that a download without leaving the page, and unlike
  `window.open` after an `await`, popup blockers don't stop it.
- **Pills:**
  - Task rows on the Tasks tab show `N files` and the test totals.
  - The job header shows the job's own totals, and the run header the run's.
  - The run's Jobs tab rows show each job's totals, children included.
  - The narrow job list beside the tabs, Home and the jobs list don't show them yet: those need
    artifact queries for every listed job.
- `example/jobs/outputs.toml` makes a file, a JUnit report with a failure and a skip, and a
  CLI upload, so the tabs have data in the example setup.
- **Tests:** `the_job_page_shows_artifacts_and_tests` runs against MinIO. It covers the listing,
  a download opening a signed URL, cases loaded from the store with failures first, and the
  task row's pills. The look is for the user to check in a browser.

### O5 (annotations), as built

- **The flag is `--card NAME`,** not the plan's `--context`: `--context` is the global flag that
  picks a CLI server context (plan 21). The user chose `--card`. The API field stays `context`.
  `metor-ci annotate [BODY] [--style info|success|warning|error] [--card NAME] [--remove]
  [--job ID]` reads the body from stdin when it's omitted and stdin isn't a terminal. A card
  written inside a task records the task. `--remove` of a card that doesn't exist warns and
  succeeds, so scripts can clear a card that may not be there.
- **Removing a card from a task.** Job tokens can't delete their job, so `DELETE` of an
  annotation is also allowed with `update` on its job's artifacts, the right a job token has.
  Files and test reports still need the right to delete the job.
- **Markdown lives in metor-gpui** (`markdown.rs`, `Markdown::parse` then `render`), on
  `sphw/gpui-markdown` in metor, branched off `origin/main`. Main's metor-gpui was branch commit
  `8f36370dc`; the five later commits metor-ci relies on (`MetaPill`, draggable scrollbars,
  `ProgressBar`, row menus, side-tab lead and indent) were cherry-picked onto it before
  Markdown. metor-panel builds with them.
  - The user picked writing it on pulldown-cmark over Zed's `markdown` crate (tree-sitter,
    settings, theme and ui: too heavy for the wasm bundle), gpui-component's `TextView` (a
    whole kit with its own theme) and Zorite's `gpui-markdown` (GPL-3.0).
  - GFM tables, strikethrough and task lists. Bare URLs aren't autolinked (`<https://…>` is),
    as in plain CommonMark.
  - Raw HTML shows as text and images as their alt text, so nothing is fetched. Only `http`,
    `https` and `mailto` links open, through `cx.open_url` (a new tab on the web): a
    `javascript:` URL opened from the app's origin would run there. Containers deeper than 12
    flatten, so a hostile body can't overflow the stack.
  - Overlapping spans (bold in a link) become disjoint segments with merged styles, which
    gpui's text runs need. Text without links is selectable; `SelectableText` gained font
    family overrides for inline code. Text with links isn't, since a press opens the link.
- **Cards** are parsed once per version when the page's artifact store changes, and drawn under
  the header in creation order: a tinted card with a left bar in the style's tone (warning is
  the palette's yellow, as for metadata), the card's name, and the job's label when it's
  another job's. More than four collapse to three behind "Show N more".
- **Tests:** parsing, link filtering, nesting and segments in metor-gpui, plus a render test in a
  gpui window. In metor-ci, a GUI test covers a root job showing its child's card, replacement
  and removal. The runner e2e test runs `annotate` from stdin with a style, and `--remove`, as
  the task's job token. The server rights test covers a task removing its own job's card and
  not another's.

### O6 (actions), as built

- **The right is `run` on `artifact`, by label,** not a new `action` resource: the user chose it,
  since resource kinds are object types and actions are artifacts. The server names the label
  as the target's name. Grant validation, the session check and the policy allow `run` on
  `artifact` beside `job_spec`, and only there may an unnamed resource's right carry a glob.
  The binding form offers `artifact`. Job tokens' attenuation block never allowed `run`, so they
  can't run actions.
- **The same label replaces the action** (the user's choice), as a card's name does: a unique
  index on job and label, migration 15, and `create` answering 200.
- **`ArtifactKind::Action { label, description, program, inputs }`.** `inputs` are read by
  `describe` before the create transaction, so a bad program fails with `spec_invalid`, as a
  spec's does. `bad_action` (1038) covers the label (1-64 characters), the description (at
  most 1000) and the program's size, and running an artifact that isn't an action. Actions are
  immutable; adding again replaces them.
- **Running:** `POST /artifacts/{id}/run` takes `{args}` and answers 201 `{jobs, printed}`. The
  program runs as a spec's does, in the transaction that creates its jobs through the spec
  run's `create_tree`, with `trigger: action`, `created_by` the caller and no spec run. `ctx` is
  `{action: {id, label, job}, trigger}`, and a `run(..., metadata)`'s metadata is dropped.
  `JobFilter.action` lists the jobs an action made, with an index (migration 15), in the hub's
  watch filter and in the GUI's matcher. The runner sets `METOR_CI_ACTION_ID` for them.
- **CLI:** `metor-ci action add --label L [--description D] -f FILE|-`, `action list [--job]`,
  `action run ID [-a NAME=VALUE]`.
- **GUI:**
  - The job header has a button per action of the job, before Re-run.
  - The Artifacts tab lists the actions first, each with Run and the last five jobs it made.
  - A job an action made names it in its header (`action Deploy · from #42`), linking to the
    publishing job's Artifacts tab.
  - The Run dialog (`views/specs/run_dialog.rs`) now runs a spec or an action. An action's run
    goes to the first job it made.
  - The job's row menu doesn't list actions yet: menus are built without the job's artifacts.
- **Tests:**
  - The server test covers a bad program, label replacement, inputs, rights (job token, runner,
    user), argument checks, the root job with its trigger and `ctx.action.job`, the `action`
    filter, and running a card.
  - Policy and grant validation cases.
  - A GUI test runs an action through the dialog and lands on its job.
  - The runner e2e test publishes an action with `action add` from a task.
