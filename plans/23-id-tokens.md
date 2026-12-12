# Plan 23: Job identity tokens

A running job can ask the server for a short-lived **OIDC ID token**, a JWT signed by the
server, and trade it with a cloud or secret store (AWS STS, GCP workload identity federation,
Entra federated credentials, Vault's `jwt` auth) for credentials. No long-lived cloud secret has
to live in metor-ci. The design follows GitHub Actions and Buildkite: tokens are minted on
demand, with a caller-chosen audience and a short lifetime, from an issuer whose discovery
documents and JWKS are public.

Decisions: D234 (plan shape), D235 (availability), D236 (delivery), D237 (signing), D238
(issuer), D239 (lifetime), D240 (claims), D241 (metadata), D242 (run args), D243 (subject), D244
(audience), D245 (audit), D246 (runners), D247 (deferred extras). Branch `id-tokens` off
`ui-polish`.

## 0. Background

How the systems we compared deliver tokens (researched 2026-12-06):

| | GitHub Actions | Buildkite | GitLab | CircleCI |
| --- | --- | --- | --- | --- |
| Delivery | On demand: request URL + job bearer token, `audience=` | On demand: `buildkite-agent oidc request-token` with the job's agent token | Pre-minted, declared per job under `id_tokens:` | Pre-minted env vars, plus `circleci run oidc get` |
| Gate | `permissions: id-token: write` | None; the trust policy decides | Declaration | None |
| Issuer | `token.actions.githubusercontent.com` (optionally `/<enterprise>`) | `agent.buildkite.com` | instance URL | `oidc.circleci.com/org/<uuid>` |
| Alg | RS256, several `kid`s for rotation | RS256 | RS256 | RS256 |
| `sub` | `repo:O/R:ref:…`, a per-repo/org list of claim keys; IDs by default since 2026-07 | `organization:…:pipeline:…:ref:…:commit:…:step:…`, or a single ID | `project_path:…:ref_type:…:ref:…`, customizable | `org/…/project/…/user/…` (V1–V3) |
| Default `aud` | owner URL | org URL | instance URL | org id |
| Lifetime | about 5 min | 5 min, `--lifetime` | job timeout | 1 h |

The known pitfalls, which this plan answers:

- **Over-broad trust policies** (`sub` like `repo:org/*`, or no condition at all). The default
  `sub` names the project and spec, and the docs show narrow policies.
- **Name reuse** (a deleted or renamed project whose name is taken again). Every named claim
  has an `_id` twin, and a sub template can use ids.
- **Audience confusion with a shared issuer.** The default audience is per project (D244).
- **Self-hosted runners can mint for any job they run.** Tokens name the runner and its scope
  (D246).

**What is different here.** GitHub can vouch for `ref:refs/heads/main` because GitHub decides
what code runs. In metor-ci, anyone who may create a job in a project runs arbitrary commands,
and metadata such as `git.branch` is written by the job's creator and its own token (D155). So
**claims come only from server-set provenance** (D240, D241): project, spec and run, the run's
args with the trigger that chose them, the root's trigger and creator, and the runner.

## 1. Availability and delivery (D235, D236)

- **Every job may request tokens**, as on Buildkite. There is no project or job switch;
  relying parties decide what to trust from the claims.
- **Only job N's own token** (a runner token attenuated with `job_scope(N)`, D30) may request
  a token for job N, and only while the job is claimed, running or cancelling. That is the
  window in which `job_scope(N)` is granted at all, so a token can't be minted for a finished
  or waiting job, or by a user, admin or runner token.
- **Endpoint:** `POST /api/v1/jobs/{id}/id_tokens`
  ```json
  { "audience": "sts.amazonaws.com", "lifetime_secs": 300, "task": "deploy" }
  ```
  All fields are optional. It answers 201:
  ```json
  { "token": "eyJ…", "jti": "…", "expires_at": "…" }
  ```
  `task` is the caller's own `METOR_CI_TASK_KEY`. It is self-reported (the job token is per
  job), so it goes into the audit record only, never into claims.
- **CLI:** `metor-ci oidc token [--audience A] [--lifetime 10m]` prints the JWT on stdout;
  `-o json` prints the whole response plus the decoded claims. It uses the task's
  `METOR_CI_API_URL`, `METOR_CI_JOB_ID`, `METOR_CI_TOKEN` and `METOR_CI_TASK_KEY`. **No new env
  vars**; outside a task it fails with `client_missing_env`.
- Usage, for the docs:
  ```sh
  aws sts assume-role-with-web-identity --role-arn "$ROLE" --role-session-name "job-$METOR_CI_JOB_ID" \
      --web-identity-token "$(metor-ci oidc token --audience sts.amazonaws.com)"
  ```

## 2. Signing key and issuer (D237, D238)

- **Key:** RSA-2048, PKCS#8 PEM, held by the server. It is **not** root-delegated: relying
  parties trust the issuer's JWKS over HTTPS, so the root key has no role.
  `metor-ci auth keygen --oidc --out /etc/metor-ci` writes `oidc.key` (0600).
- **`kid`** is the key's RFC 7638 JWK thumbprint, so it is stable and needs no config.
- **Config:**
  ```toml
  [server]
  public_url = "https://ci.example.com"       # the issuer; required for ID tokens

  [server.oidc]
  key_path = "/etc/metor-ci/oidc.key"
  previous_key_paths = ["/etc/metor-ci/oidc-2026.key"]   # still published, never used to sign
  max_lifetime_secs = 3600
  ```
  Without `[server.oidc]`, the discovery routes return 404 and requests get `id_tokens_disabled`.
  A key without `public_url` is a config error at startup.
- **Rotation:** generate a new key, move the old path to `previous_key_paths`, restart. Tokens
  already issued keep verifying, because the JWKS still lists the old key. Drop it after
  `max_lifetime_secs` plus the relying parties' JWKS cache time (an hour is plenty).
- **Discovery,** unauthenticated, outside `/api/v1` like `/hooks` and `/auth`:
  - `GET /.well-known/openid-configuration`: `issuer` (= `public_url`, no trailing slash),
    `jwks_uri`, `response_types_supported: ["id_token"]`, `subject_types_supported:
    ["public"]`, `id_token_signing_alg_values_supported: ["RS256"]`, `scopes_supported:
    ["openid"]`, and `claims_supported` (§3).
  - `GET /.well-known/jwks`: the current key, then the previous ones, each with `kid`, `alg`,
    `use: "sig"`.
  - Both are cacheable (`Cache-Control: max-age=300`).
- **Private servers:** `metor-ci oidc jwks [--key oidc.key …]` prints the JWKS from key files,
  or from the server when no key is given, for providers that take an uploaded JWKS (GCP,
  Vault). AWS and Entra fetch the issuer's documents themselves, so they need the server
  reachable from the internet.

## 3. Claims (D240–D242, D246)

Flat, snake_case, top-level. Every named thing has an `_id` twin, because names can be
reused. Claims that don't apply are **omitted** rather than null.

| Claim | Value |
| --- | --- |
| `iss` | `public_url` |
| `sub` | §4 |
| `aud` | §5 |
| `iat`, `nbf`, `exp` | `nbf = iat`; `exp = iat + lifetime` |
| `jti` | a UUIDv7, also the audit row's key |
| `project`, `project_id` | the job's project |
| `job_id`, `job_name` | the job (`job_name` is a display label, D19) |
| `parent_job_id`, `root_job_id` | the job's parent and the root of its tree |
| `trigger` | how the **root** started: `manual`, `webhook` or `action` |
| `trigger_name`, `trigger_id` | the webhook's name and id, or the action artifact's label and id |
| `created_by` | the root's `created_by` principal, as `session:<provider>:<subject>`, `token:<role>`, `webhook:<name>` |
| `spec`, `spec_id`, `spec_revision`, `run_number` | for jobs in a spec run (D169 membership) |
| `run_trigger` | the run's trigger: `manual`, `webhook`, or `job` (started by a job token) |
| `run_args` | the run's checked args, an object (D242) |
| `runner_name`, `runner_id` | the runner that owns the job |
| `runner_scope` | `global`, or `project` once plan 18 exists (D246) |

- **Trigger means the root's.** A child created by a job token has whatever trust its root
  had, since its content came from the root's code. A run started by a job token
  (`run_trigger: job`) inherits that job's root trigger too.
- **Run args are only as trusted as `run_trigger`.** A webhook's `args` program computes them
  from a verified delivery, but a manual run's args are whatever the user typed. The docs say
  to pair every `run_args` condition with `run_trigger` (or `trigger_name`).
- **Metadata is never a claim (D241).** A job can write its own, so it could widen its own trust.
- **Runners (D246):** a runner can mint for any job it claims, and plan 18 isn't built yet, so
  any global runner can claim any project's job. The docs say to require `runner_name` (or,
  after plan 18, `runner_scope: project`) for sensitive roles.

Example:

```json
{
  "iss": "https://ci.example.com",
  "sub": "project:ci:spec:deploy:trigger:webhook:github-push",
  "aud": "https://ci.example.com/projects/ci",
  "iat": 1765000000, "nbf": 1765000000, "exp": 1765000300,
  "jti": "019aeb2c-…",
  "project": "ci", "project_id": 12,
  "job_id": 4411, "job_name": "deploy prod", "parent_job_id": 4402, "root_job_id": 4400,
  "trigger": "webhook", "trigger_name": "github-push", "trigger_id": 7,
  "created_by": "webhook:github-push",
  "spec": "deploy", "spec_id": 340, "spec_revision": 9, "run_number": 182,
  "run_trigger": "webhook", "run_args": { "branch": "main", "sha": "9f31820…" },
  "runner_name": "k8s-a", "runner_id": 3, "runner_scope": "global"
}
```

## 4. Subject (D243)

- **Default:** `project:<project>:spec:<spec>:trigger:<trigger>[:<trigger_name>]`. Jobs outside
  a run use `spec:none`.
  - `project:ci:spec:deploy:trigger:webhook:github-push`
  - `project:ci:spec:none:trigger:manual`
- **Per-project template:** `Project.id_token_sub: Option<Vec<String>>`, a list of claim keys
  from §3, joined as `key:value` pairs in the order given (as GitHub's `include_claim_keys`).
  - Allowed keys: the scalar claims of §3 except `iss`, `aud`, the times and `jti`, plus
    `run_args.<name>`.
  - A key whose claim is absent renders as `<key>:none`.
  - `:` inside a value is escaped as `%3A`, and `%` as `%25`.
  - Example: `["project_id", "spec_id", "run_trigger", "run_args.branch"]` gives
    `project_id:12:spec_id:340:run_trigger:webhook:run_args.branch:main`, which an AWS trust
    policy can match exactly. This matters because AWS conditions only see `aud` and `sub`.
  - Validated on save (`bad_sub_template`). Admins set it, as other project edits. It is a
    **wire change to `Project`**, and it applies to tokens minted afterwards.
- The sub renderer lives in `metor-ci-types` (pure), so the CLI and GUI can preview a template
  against an example job.

## 5. Audience and lifetime (D239, D244)

- **One audience per token.** The default is `{public_url}/projects/{project}`; a request may name
  any other non-empty string of up to 256 printable characters (`bad_audience`).
- **Lifetime:** 300 s by default; a request may ask for 60 s up to `max_lifetime_secs` (default
  3600). Anything else is `bad_lifetime`. The token may outlive its job; relying parties check
  `exp`, not the job.

## 6. Audit (D245)

- An **`id_tokens` table** outside `objects`: `jti uuid PK, job_id bigint REFERENCES objects ON
  DELETE CASCADE, task text NULL, audience text, sub text, issued_at, expires_at`. It holds
  **never the token**, is deleted with the job, and isn't evented.
- `GET /api/v1/jobs/{id}/id_tokens` lists them for anyone who can read the job. `job get` prints
  a short "ID tokens" section when there are any.

## 7. GUI

- **Job page:** an "ID tokens" block in the job's property list (D233 style): audience, task,
  issued, expiry, and the `sub`, with click to copy. Hidden when empty.
- **Project settings:** an "ID tokens" card showing the issuer URL, the default audience and the
  current `sub` format, with an admin editor for the template (claim keys as `Toggle` pills in
  order, D209) and a live preview rendered against the project's latest job.

## 8. Error codes

Allocated with `just gen-errors`, from the next free code in each range:

- **validation (1xxx, 422):** `bad_audience`, `bad_lifetime`, `bad_sub_template`;
- **auth (2xxx):** `id_token_forbidden` (403: not job N's token), `oidc_key_invalid` (startup);
- **server (3xxx):** `id_tokens_disabled` (501), `id_token_job_inactive` (409: the job isn't
  claimed, running or cancelling).

## 9. Tests

- Types: sub rendering and escaping, template validation, claim building from fixture jobs (plain,
  child, spec run, webhook run, action); golden fixtures for the request, the response,
  `Project.id_token_sub` and the discovery documents.
- Auth: kid thumbprints against RFC 7638's example; sign, then verify against the JWKS with
  `jsonwebtoken`; previous keys in the JWKS.
- Server (`#[sqlx::test]`): only the owning job's token can mint; finished, waiting and pending
  jobs are refused; a user, admin, runner, or another job's token is refused; defaults and
  limits; audit rows and cascade delete; discovery routes; disabled without config.
- Runner e2e: a task runs `metor-ci oidc token` and the test verifies the JWT's claims.

## 10. Milestones

| # | Scope |
|---|---|
| I1 | Types and auth: claim struct and builder, sub renderer, `Project.id_token_sub`, request/response types, codes, fixtures. Key loading, `kid`, JWKS, signing; `auth keygen --oidc`. |
| I2 | Server: `[server.oidc]` config, discovery routes, mint endpoint, `id_tokens` table and list, tests. Client methods. |
| I3 | CLI: `oidc token`, `oidc jwks`, project template edit, `job get` section; runner e2e. `example/` gains a key, config and a README section with AWS, GCP and Vault trust examples. |
| I4 | GUI: job page block, project settings card and template editor. |

## 11. Open questions (deferred, D247)

- **Log redaction** of minted tokens, as Buildkite does. It needs a redaction mechanism the runner
  doesn't have yet.
- **AWS session tags** (`https://aws.amazon.com/tags`) for ABAC and CloudTrail.
- **Cloud helpers:** a GCP `external_account` credential file whose source runs `metor-ci oidc
  token`, and an AWS `credential_process` command around `AssumeRoleWithWebIdentity`.
- **Gating:** if "every job may request" proves too open, a per-project switch or audience
  allowlist can be added without breaking tokens.
- **Plan 18** makes `runner_scope: project` meaningful.

## Implementation notes

- **Choices made while planning:** the trigger and `created_by` claims describe the **root**
  job; `task` is audit-only because it is self-reported; claims that don't apply are omitted, not
  null; `kid` is the JWK thumbprint; the minting endpoint is a `POST` creating an `id_tokens`
  record, which keeps D2's CRUD shape.

### I1 (types, auth, `auth keygen --oidc`), as built

- **Types** (`metor_ci_types::id_token`): `IdTokenClaims`, with the spec-run claims as a flattened
  `Option<RunClaims>` so they come and go together; `RootTrigger`, `RunTriggerKind` (from
  `RunTrigger`), `RunnerScope`; `subject(template)` and `default_subject()`;
  `default_audience(issuer, project)`; `OidcDiscovery::new(issuer)`, `Jwks`, `Jwk`; the constants
  `SUB_CLAIM_KEYS`, `CLAIMS_SUPPORTED` and the lifetime and audience limits. API bodies are
  `CreateIdToken`, `IssuedIdToken`, `IdTokenRecord` and `IdTokenList`; routes `ID_TOKENS`,
  `OPENID_CONFIGURATION`, `JWKS` and `id_tokens_path`.
- **Subject templates:** a templated value is the claim's JSON scalar (strings bare, numbers and
  booleans as JSON); a `run_args.<name>` key needs a Starlark identifier. Validation is
  `validate_sub_template` (checked on project create and update) and `validate_id_token_request`.
- **`created_by`** renders ids, not names: `webhook:7`, `runner:3`, `job:42`, `token:<role>`,
  `session:<provider>:<subject>` (`Principal::claim`). The webhook's name is in `trigger_name`.
- **`Project.id_token_sub`** is also accepted on `CreateProject`. The project fixture pins
  `"derived": null`, which is how unit-derived objects already serialize.
- **Auth** (`metor_ci_auth::{OidcKey, OidcKeys, write_oidc, decode_id_token,
  verify_id_token}`): RSA through **aws-lc-rs**, already in the tree through rustls, which has
  key generation, PKCS#8 and constant-time signing (the `rsa` crate has the Marvin advisory).
  PEM is encoded by hand (base64). Keys under 2048 bits are refused; PKCS#1 PEM is read as well.
  `verify_id_token` checks alg, kid, signature, `exp` and `nbf` with 60 s of leeway; it is for
  tests and the CLI, since relying parties do their own.
- **Codes:** 1039 `bad_audience`, 1040 `bad_lifetime`, 1041 `bad_sub_template`, 2016
  `id_token_forbidden`, 2017 `oidc_key_invalid`, 3035 `id_tokens_disabled`, 3036
  `id_token_job_inactive`.
- **CLI:** `auth keygen --oidc` writes `oidc.key` (0600, no `.pub`) and prints its kid.

### I2 (server and client), as built

- **Config:** `[server.oidc]` is `IdTokenConfig {key_path, previous_key_paths,
  max_lifetime_secs}`; `finalize` refuses it without `public_url` or with a cap under 60 s.
  `ServerConfig::load_id_token_issuer` loads the keys in `serve_on` (like the artifact store), so
  tests configure it through `spawn_test_server_with`. `AppState.id_tokens` holds the
  `model::id_token::Issuer`.
- **Minting** (`model::id_token::issue`): the caller must be job N's token (`Authed.job_scope ==
  N`, which `Authed` only grants while N's runner owns it), else 403 `id_token_forbidden`.
  `id_token_job_inactive` covers the race where the job finishes between the two reads. The
  issuer check comes first, so a server without a key answers 501 to everyone.
- **Claims from the server's records:** the root is found by walking `parent`; a deleted
  ancestor stops the walk and the oldest remaining one counts as the root. A root's trigger
  comes from its `trigger` field: a webhook run's jobs already carry the delivery (plan 14), so
  no spec-run lookup is needed for it. `runner_scope` is always `global` until plan 18.
- **jti** is a UUIDv7 string (`uuid` crate), stored as `text`: no sqlx `uuid` feature needed.
  The `id_tokens` table is migration 16, with an index on `(job_id, issued_at)`.
- **Routes:** `/.well-known/openid-configuration` and `/.well-known/jwks` sit at the root beside
  `/hooks`, with `Cache-Control: public, max-age=300`, and are 404 without a key.
  `/jobs/{id}/id_tokens` is mounted flat and under projects, like the other job routes.
- **Client:** `jobs().id_token(id, &req)`, `jobs().id_tokens(id)`, and `Client::{jwks,
  openid_configuration}` (unauthenticated, at the server root).
- **Tests** (`metor-ci-server/tests/id_tokens.rs`): discovery and JWKS; who may mint; request
  validation; the claims of a webhook-run job, its child and a plain manual job, each checked by
  verifying the JWT against the served JWKS; project templates; the audit list; the server
  without a key.

### I3 (CLI, runner e2e, example and docs), as built

- **`metor-ci oidc`** (a new top-level noun):
  - `oidc token [--audience] [--lifetime 10m]` prints the JWT in pretty and raw output, so
    `$(metor-ci oidc token)` works, and `-o json` adds `jti`, `expires_at` and the decoded
    claims. It needs a job: `$METOR_CI_JOB_ID` or a job token's scope. It sends
    `$METOR_CI_TASK_KEY` as the audit's `task`.
  - `oidc list [--job]` shows the audit list.
  - `oidc jwks [--key PATH…]` prints the key set from key files, or else from the server.
- **Projects:** `project update [P] [--description] [--id-token-sub K,…|--default-sub]`, the
  first project update command; `project create --id-token-sub`. `project get` shows the
  subject as "token sub".
- **`job get`** appends an "ID tokens" table in pretty output when the job has any. It is best
  effort, so an older server only loses the section.
- **Tests:** a snapshot of the token list; the runner e2e `db_e2e_tasks_get_id_tokens`, which runs
  `metor-ci oidc token` in a task and verifies the JWT against the served JWKS; and subject
  templates in the CLI's project e2e.
- **Docs:** `docs/id-tokens.md` covers setup, rotation, the claims and subjects, what to trust,
  and AWS, GCP, Azure and Vault examples. `example/README.md` §9 and a commented
  `[server.oidc]` in `example/config.toml` point to it. The cloud examples follow each
  provider's documentation but haven't been run against the real services.

### I4 (GUI), as built

- **Job page:** the header's metadata section gains "ID tokens" rows in the property list's
  style (`metadata::LABEL_WIDTH` is now public). Each row shows the audience, then a muted
  "task · issued · expires" line. Hovering shows the `sub`, and clicking copies it. Rows are
  newest first, up to 5, with "and N older" pointing to `metor-ci oidc list`. Hidden when
  empty, and when the server has no list.
- **Refresh:** the audit list isn't evented, so `JobPage` fetches it again when the job's
  version changes and, while the job is active, every 10 s from the page's existing 1 s tick.
  After a job finishes, one fetch at its final version is the last.
- **Project settings:** an "ID tokens" card. Its state comes from `GET
  /.well-known/openid-configuration`: when the server has no key it reads "This server doesn't
  issue ID tokens". Otherwise it shows the issuer and the default audience. Admins get the
  template as a comma-separated field, `Toggle` pills for `SUB_CLAIM_KEYS` that add or remove
  keys in click order, and Save, enabled when the template changed and is valid. An empty field
  saves `null`, the default subject. Non-admins see the saved template.
  - **Preview deviation:** the preview renders against fixed example values (a job of run #12 of
    spec `deploy`, started by webhook `push` with `branch = main`), not the project's latest
    job. Rebuilding real claims in the browser would duplicate the server's root walk, and a
    project with no jobs would show nothing. Validation errors show in place of the preview.
- **Fix:** `common::disabled_button`, previously unused, layered a second hover over
  `button`'s, which gpui rejects with a panic. It now builds on a frame without hover.
- **Test:** `id_tokens_show_on_the_job_and_project_pages` mints tokens with a job token. It sees
  the first token, and then a second one minted mid-run once the list refreshes. It then edits
  and saves a template on the settings page and checks the preview.

### I5 (a private server's public issuer, D248), as built

- **Config:** `[server.oidc] issuer`, optional. It overrides `public_url` as the issuer, so a
  server the internet can't reach can still issue tokens that AWS and Azure verify. With it set,
  `public_url` isn't required for ID tokens. It's validated like `public_url` (`http(s)://`,
  trailing slashes trimmed). `IdTokenConfig::new(key_path)` gives the defaults, and the tests
  now use it.
- **What follows the issuer:** the tokens' `iss`, the server's own discovery document (whose
  `jwks_uri` is `{issuer}/.well-known/jwks`), the GUI card, and the default audience,
  `{issuer}/projects/{p}`, which amends D240's `{public_url}/…` only when the override is set.
- **`metor-ci oidc export --out DIR [--issuer URL] [--key PATH…]`** writes
  `DIR/.well-known/openid-configuration` and `DIR/.well-known/jwks`. With no flags it copies the
  running server's documents. With `--key` it reads key files, and clap requires `--issuer` with
  it. Raw output lists the files; pretty output adds the kids and a reminder to upload before
  signing with a new key.
- **Docs:** `docs/id-tokens.md` gains "A private server": S3 hosting, the public-read scope,
  `aws s3 sync --content-type application/json`, the STS VPC endpoint, and rotation with a
  separate issuer. The AWS section notes how the provider and condition keys change, and the
  Vault section notes `jwks_url` in place of discovery.
- **Tests:** `db_an_issuer_override_names_the_tokens` (discovery, `iss`, default audience), and an
  offline export in the CLI's `auth_keygen_mint_inspect_roundtrip`.
