# Plan 20: Job outputs

D23 deferred artifacts and left a placeholder, `artifacts: Vec<serde_json::Value>`, on
finished task states. This plan designs what jobs produce besides logs and state:

- **files**, such as tarballs, binaries and reports;
- **test reports**: JUnit results parsed into pass/fail counts and a list of every case;
- **annotations**: markdown cards a job puts on its page, Buildkite-style;
- **offers**: specs a job publishes for people to run later, such as "Deploy this build".

All four are one object type, `artifact`, with a kind.

Decisions: D182 (artifact object), D183 (storage), D184 (upload), D185 (retention), D186 (test
reports), D187 (annotations), D188 (offers), D189 (offer rights), D190 (GUI), D191 (download links). Branch
`job-outputs` off `gui-polish`.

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
    Offer {
        label: String,
        description: Option<String>,
        program: String,             // Starlark, checked like a spec (D139)
        inputs: Vec<Input>,          // server-owned, read from `main` on create (D141)
    },
}

#[serde(tag = "state", rename_all = "snake_case")]
pub enum BlobState {
    Uploading,
    Ready { size: u64, digest: String /* sha256 */ },
    Expired { size: u64, digest: String, expired_at: DateTime<Utc> },
}
```

- **Names:** the object's `name` is the path, the context or the label. Artifact names aren't
  unique, so the D19 index excludes `artifact` as it does `job`.
- **Uniqueness:** a partial unique index on `(job, context)` for annotations, so one context
  holds one card.
- **Mutability:** files and test reports change only by the server (blob state). Annotations
  change by `PUT`, which replaces body and style. Offers are immutable.
- **Project:** an artifact is in its job's project (D159), set by the server. The routes are
  flat by id, and `ArtifactFilter` takes `project` as the other filters do.
- **Filters:** `ArtifactFilter { job, task, kind, run, project }`, all watchable. `run` matches artifacts
  of every job in a spec run, through the job's `spec_run`.
- **Deletion:** deleting a job deletes its artifacts in the same transaction, with their events,
  using an index on `payload->'job'`. Their bytes are deleted after commit; a sweep in the
  reaper removes blobs whose object is gone.
- **Wire:** the D23 `artifacts` field leaves `TaskState`. Fixtures change.

## 2. Storage (D183)

```toml
[server.artifacts]
store = "filesystem"          # or "s3"
dir = "/var/lib/metor-ci/artifacts"
# store = "s3"
# bucket = "metor-ci"
# endpoint = "https://s3.us-east-1.amazonaws.com"   # or MinIO, R2, …
# region = "us-east-1"
# prefix = "artifacts/"
max_artifact_bytes = 1073741824   # 1 GiB
retention_days = 30               # D185; 0 keeps them until their job is deleted
```

- **Backends:** the `object_store` crate, which has local filesystem and S3 implementations
  behind one API. S3 credentials come from the standard AWS environment and instance metadata.
- **Keys:** `{prefix}{job}/{artifact id}`, so deleting a job's blobs is one prefix.
- **Streaming:** uploads and downloads stream through the server. Runners, the CLI and the GUI
  never see store credentials or store URLs.
- Without a `[server.artifacts]` block, the filesystem store under the server's data directory
  is used, so the example setup needs no config.

## 3. Upload (D184)

**Endpoints:**

| Endpoint | What |
|---|---|
| `POST /artifacts` | Create any kind. Files and test reports start `uploading`. |
| `PUT /artifacts/{id}/blob` | Stream the bytes. The server computes size and digest and sets `ready`. |
| `GET /artifacts/{id}/blob` | Download with the bearer token, with `Content-Type` and `Content-Disposition`. 410 when expired. The CLI uses this. |
| `POST /artifacts/{id}/link` | A short-lived signed download URL (D191), for the browser. |
| `GET /dl/{signed}` | Download through a signed URL. Outside `/api/v1`, no bearer. |
| `PUT /artifacts/{id}` | Annotations only: replace body and style. |
| `DELETE /artifacts/{id}` | Admins, or `delete` on jobs. |

**Rights:** a job token may create artifacts of every kind on its own job and update its own
annotations. Everyone with `read` reads them. Uploads are rejected once a blob is `ready`.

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
`meta` does. Client methods: `Api<Artifact>::upload`, `download` and `list`.

## 4. Signed download links (D191)

A browser can't attach the bearer token to a plain link or an `<a download>`, and fetching a
file into memory doesn't scale to large ones. So the GUI asks for a signed URL and lets the
browser download it natively.

- **`POST /artifacts/{id}/link`** needs `read` and a `ready` blob. It answers
  `{url: "/dl/{signed}", expires_at}`.
- **The signed part** is the artifact id, the expiry and an HMAC-SHA256 over both, base64url:
  `{id}.{expires}.{mac}`. Links last **5 minutes** (`download_link_secs` in `[server.artifacts]`).
- **The key** is 32 random bytes the server generates on first start and keeps in a new
  one-row `server_secrets` table, so links survive restarts and work on any replica. It doesn't
  depend on the session key, which is optional (plan 10).
- **`GET /dl/{signed}`** checks the MAC in constant time and the expiry, then streams the blob
  with `Content-Disposition: attachment` and `Cache-Control: private, no-store`. A bad or expired
  link is 403 (`download_link_invalid`); an expired blob is 410.
- **What a link grants:** one artifact's bytes until it expires, to whoever holds the URL. Links
  aren't recorded and can't be revoked; the short lifetime is the limit. Range requests work, so
  a resumed download within the window succeeds.
- **No other use:** links can't list, read objects or reach anything else, and `/dl/` serves
  nothing but blobs.

## 5. Retention (D185)

- Artifacts are deleted with their job (§1).
- **Expiry:** files and test reports older than `retention_days` have their bytes deleted by the
  reaper. Their objects stay, moved to `BlobState::Expired`, so pages still list them, greyed,
  with their size.
- Annotations and offers have no bytes and live as long as their job.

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
metor-ci annotate --style warning --context clippy < clippy.md
metor-ci annotate "Deployed to **staging**: https://staging.example"
metor-ci annotate --context clippy --remove
```

- They attach to the task's **job**. Writing an existing context replaces its card.
- **Where they show:** a job page shows its own annotations. The run page and the root job's page
  show every annotation in the run or family, each labelled with its job.
- **Rendering:** CommonMark (headings, emphasis, lists, code, tables, links) through
  `pulldown-cmark` into gpui elements, in a new metor-gpui `Markdown` element. Raw HTML is shown
  as text. Links open in a new tab. Cards are styled by `style` with the state palette's tones.

## 8. Offers (D188, D189)

A task publishes a spec for people to run later, as a button on the job's pages.

```sh
metor-ci spec offer --label "Deploy" --description "Ship this build to staging" -f deploy.star
```

- **Checked on create** like a saved spec (D139, D141): the server reads `main`'s inputs and
  stores them on the offer, and a bad program fails the upload.
- **An action, not a gate:** nothing waits on it. It can be run any number of times while its job
  exists.
- **Running it:** `POST /artifacts/{id}/run` with args, checked against the inputs. The program is
  evaluated as a spec is, and its jobs are created as **plain root jobs** in the offering job's project with a new
  trigger,
  `Trigger::Offer { artifact_id }`, and `created_by` the user who ran it. There is no spec run
  and no run number. `JobFilter` gains `offer`, so the offering job's page lists the jobs each
  offer made. This is a wire change.
- **Rights (D189):** a new op `run` on resource `offer`, with a glob on the label (D105 grants),
  so a binding can limit `deploy*` to a group. The `admin` and `user` roles have it by default,
  as for specs (D137). Job tokens cannot run offers.
- The program can see the offering job through a builtin context value, `ctx.offer.job`, the way
  webhook runs see their delivery.

## 9. GUI (D190)

- **Tabs:** Graph | Tasks | Timeline | **Artifacts** | **Tests** (D175's switch). Artifacts and
  Tests show for the subject job (plan 19 D173), with a toggle to include the whole family.
- **Artifacts tab:**
  - Files grouped by task, with path, size, age and a download button.
  - Expired files are greyed.
  - Test reports also appear here, as their source file.
- **Tests tab:**
  - Totals as a bar.
  - Failed and errored cases first, each expandable to its message and output, with a link to the
    task's log.
  - Then a searchable, sortable table of every case (name, suite, status, duration), loaded from
    the blobs when the tab opens.
- **Annotations:** cards under the header, newest context last, collapsible when there are many.
- **Offers:** buttons in the header beside Re-run, and in the job's row menu (D181). Each opens
  the Run dialog built from its inputs (D143), and goes to the new job.
- **Pills:**
  - Task rows show `3 files` and `120 passed · 2 failed` pills.
  - Job and run rows show the test totals as a status pill when there are reports.
- **Downloads:** the download button asks for a signed link (§4) and opens it, so the browser
  streams the file to disk itself. The link is fetched on click, never rendered ahead, so a page
  left open doesn't hold stale links.

## 10. Error codes

Allocated with `just gen-errors` when built, from the next free code in each range:

- **validation (1xxx):** `bad_artifact` (paths, globs, contexts, sizes) and `bad_offer`;
- **server (3xxx):** `artifact_store_failed`, `artifact_not_ready` (409), `artifact_expired`
  (410), `blob_already_uploaded` (409) and `download_link_invalid` (403);
- **runner (4xxx):** `artifact_upload_failed` and `test_report_parse_failed`.

## 11. Milestones

| # | Scope |
|---|---|
| O1 | Types: `Artifact`, kinds, filters, codes, fixtures; D23 field removed. Storage config and `object_store` backends. |
| O2 | Server: CRUD, blob upload and download, signed links and `server_secrets`, rights, job deletion cascade, reaper expiry and sweep. Client. |
| O3 | Runner globs and the `artifact` CLI; JUnit parsing and test reports. |
| O4 | Annotations: `annotate` CLI, metor-gpui `Markdown`, cards on job and run pages. |
| O5 | Offers: `spec offer`, run endpoint, `Trigger::Offer`, the `offer` right, dialog. |
| O6 | GUI: Artifacts and Tests tabs, pills, downloads. |

## Implementation notes

- **Choices made while planning:** `object_store` for both backends, blob keys by job, the
  default filesystem store, `max_artifact_bytes`, uploading before the terminal PUT and logging
  upload failures without failing the task, the `(job, context)` unique index, the 16 KiB cap
  on case output, `ctx.offer.job`, the HMAC link format, its 5-minute default and the
  `server_secrets` key, and the family toggle on the Artifacts and Tests tabs.
