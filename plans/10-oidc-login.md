# Plan 10: Sign-in through identity providers

Humans sign in to the GUI and the CLI through GitHub, Microsoft Entra ID or any OIDC provider,
and get a short-lived biscuit whose powers come from **role bindings**: rules that map a
provider's users and groups to a role and scoped rights. Minted tokens (D30) keep working
unchanged, and remain the way to bootstrap the first admin. The decisions are **D103–D115** in
`00-overview.md`. This file is the build plan. It stacks on plan 09 (branch `oidc` on
`queues-and-webhooks`).

Starting point:
- The server holds only `root.pub` and never mints (D56). Every token is root-signed, except job
  tokens, which runners attenuate (D31).
- `POLICY` allows by `role(admin|user|runner)` only. D13 left per-object policies for later.
- The GUI keeps a pasted token in `localStorage` and sends it as `Bearer` and in the WebSocket
  subprotocol (D67, D77). There is no revocation (D32).

---

## 1. Keys: the delegated session key (D104)

The server gets its own Ed25519 **session key**, and the root key vouches for it with a
**delegation certificate**. The server still never sees `root.key`.

```sh
metor-ci auth keygen --session --out /etc/metor-ci          # session.key (0600) + session.pub
metor-ci auth delegate --root-key root.key --session-pub session.pub \
    --max-role user --ttl 365d > /etc/metor-ci/session.cert
```

- **The certificate is a biscuit**, signed by the root key, with an authority block of:
  ```
  delegation("ed25519/<session pub hex>");
  max_role("user");                 // or "admin"
  check if time($t), $t <= <exp>;
  ```
  Reusing biscuit means no second signature format. `metor_ci_auth::Delegation::{issue, verify}`
  produce and check it. `verify` returns `{session_pub, max_role, expires_at}`.
- **Config:**
  ```toml
  [server]
  session_key_path  = "/etc/metor-ci/session.key"
  session_cert_path = "/etc/metor-ci/session.cert"
  public_url = "https://ci.example.com"   # redirect URIs are {public_url}/auth/{provider}/callback
  session_ttl_hours = 12                  # D113
  ```
  All are optional. Without the key and certificate, sign-in is off: providers can still be
  configured, and `/auth/providers` returns an empty list with `sign_in: false`.
- **At startup** the server verifies the certificate against `root.pub` and checks that it names
  `session.key`'s public half. An invalid or expired certificate is a startup error
  (`delegation_invalid`). When it has under 14 days left, `/healthz` reports `degraded` with
  `"delegation": "expiring"`, and the log warns once a day.
- **Session tokens** are built with `Biscuit::builder().root_key_id(1)` and signed by the session
  key. Root-signed tokens keep id `None` or 0. `VerifiedToken::verify` takes a `TrustedKeys
  {root, session: Option<(PublicKey, Delegation)>}` and selects the key with biscuit's
  `Fn(Option<u32>)` provider. The key id is unsigned metadata, but a token presenting the wrong
  id simply fails signature verification.
- **The cap is enforced at verify time**, not only at minting. A token verified by the session
  key whose authority exceeds the certificate's `max_role` is `grant_exceeds_delegation` (401).
  A leaked session key therefore can't mint admin tokens under a `user` certificate. A session
  token also needs a `session(id)` fact (§4); `verify` reports it as `session_id`.
- **Rotation:** generate a new key, delegate it, and restart. Tokens signed by the old key stop
  verifying at once, so everyone signs in again. A grace window with two session keys is
  deferred.

## 2. Grants and the policy (D105)

```rust
/// What a role binding or a provider's default grants.
pub struct Grant {
    pub role: Option<GrantRole>,          // admin | user; never runner
    #[serde(default)] pub rights: Vec<Right>,
}
pub struct Right {
    pub op: Operation,                    // create | read | update | delete | watch | logs_read
    pub resource: ResourceKind,           // job | runner | queue | webhook
    #[serde(default)] pub name: Option<String>,   // glob: `*` and `?`; named resources only
}
```
- `Operation`, `ResourceKind` and their datalog strings move from `metor-ci-auth` into
  `metor-ci-types` (`auth_vocab.rs`), so grants can be wire types. `metor-ci-auth` re-exports
  them.
- **Validation** (`validate_grant`, 1027 `bad_right`):
  - `name` is rejected on `job`, because job names are labels (D19).
  - `logs_append` is not grantable.
  - `identity_provider` and `role_binding` are not valid rights resources, so only `role: admin`
    can manage access. Without this a binding could grant itself more.
  - A glob may use `[A-Za-z0-9._*?-]` only.
- **The grant becomes authority facts in the session token:**
  ```
  role("user");                                   // when set
  right("queue", "update", "^bench-.*$");          // glob compiled to an anchored regex
  right("job", "create", ".*");                    // no name: any
  ```
- **`POLICY` gains two rules.** Rights are additive to the role, and existing roles change
  nothing:
  ```
  allow if right($r, $op, $re), resource($r), operation($op), object_name($n), $n.matches($re);
  allow if right($r, $op, ".*"), resource($r), operation($op);
  ```
  The second rule covers unnamed targets: jobs, lists, and creates without a name. The
  validator-side rules that refine a role (D86's "users may only remove queue entries") key off
  `Actor`, and a session with only `right(queue, update, …)` is treated like an admin for that
  queue's config. §5 lists how each handler maps rights to an `Actor` capability.
- **`max_role` and rights.** A `user` certificate refuses `role("admin")`. It allows rights,
  which can't reach access objects (above). Whether a `user` certificate should also refuse
  `delete` rights is an open question for review.

## 3. Identity providers and role bindings (D103, D106, D107)

Two new object types in `objects`. Both are versioned, evented, watchable and addressable by
name (D19). The wire names are `identity_provider` and `role_binding`, and the routes are
`/api/v1/identity_providers` and `/api/v1/role_bindings`.

```rust
pub struct IdentityProvider {
    pub kind: ProviderKind,
    pub display_name: String,              // the sign-in button: "Sign in with Corp Entra"
    pub client_id: String,
    #[serde(default)] pub enabled: bool,   // default true
    #[serde(default)] pub default_grant: Option<Grant>,   // D108
    #[serde(default)] pub secret_set_at: Option<DateTime<Utc>>,   // server-set, like webhooks
    #[serde(default)] pub extra_scopes: Vec<String>,
}
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any OIDC provider with discovery: Google, Okta, Keycloak, Cognito, ...
    Oidc { issuer: String, #[serde(default)] groups_claim: Option<String> },
    /// Entra ID, single tenant: issuer https://login.microsoftonline.com/{tenant}/v2.0
    Entra { tenant: String },
    /// OAuth2 plus the REST API. `api_url` for GitHub Enterprise Server.
    Github { #[serde(default)] api_url: Option<String> },
}
pub struct IdentityProviderDerived { pub callback_url: String }   // shown when registering the app

pub struct RoleBinding {
    pub provider: Ref<IdentityProvider>,   // stored as the id
    pub subject: Subject,
    #[serde(default)] pub when: Option<String>,   // minijinja; narrows only (D107)
    pub grant: Grant,
    #[serde(default)] pub description: Option<String>,
}
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    /// The provider's stable id: OIDC `sub`, Entra `oid`, GitHub numeric user id.
    User { id: String },
    /// Matches only when the provider marks the email verified.
    Email { email: String },
    /// Entra group object id, OIDC `groups_claim` value, GitHub `org` or `org/team` slug.
    Group { id: String },
}
```
- **Client secrets** go in an `identity_provider_secrets` table, write-only over
  `PUT`/`DELETE /identity_providers/{ref}/secret`, exactly like D94. Login with no secret set is
  `provider_secret_missing`.
- **Admin only** for writes. Everyone may read both types, as with webhooks (D99). Reads never
  include the secret.
- A provider can't be deleted while bindings reference it (409 `provider_in_use`). Deleting a
  provider revokes its sessions.
- **The `when` context** is the normalized claims (§4.3). It uses the same renderer as D92 with
  strict undefined. An evaluation error makes that binding not match and is logged with the
  binding id.
- The renderer's validator rejects a `when` that doesn't parse (1024 `template_syntax`, reused).

## 4. Signing in (D108–D111)

### 4.1 Endpoints (outside `/api/v1`, like `/hooks`)

| Route | Auth | What it does |
| --- | --- | --- |
| `GET /api/v1/auth/providers` | none | `{sign_in: bool, providers: [{name, display_name, kind}]}`, enabled ones only, for the sign-in page |
| `GET /auth/{provider}/login?return_to=…` | none | Creates a `login_attempts` row (state, nonce, PKCE verifier, return_to, 10 min), then 302s to the provider |
| `GET /auth/{provider}/callback?code&state` | none | Exchanges the code, verifies, resolves claims and the grant, creates a session, mints, and 302s to `return_to#token=…` |
| `GET /api/v1/sessions` | token | Admins see all sessions (filter by provider or subject); others see their own |
| `DELETE /api/v1/sessions/{id}` | token | Revokes: admins any, a session itself |
| `DELETE /api/v1/sessions/self` | session token | Sign out |

- **`return_to`** must be either a path on `public_url` (the GUI) or
  `http://127.0.0.1:{port}/…` (the CLI loopback, §6). Anything else is a 400, which closes the
  open redirect.
- **The token travels in the URL fragment**, so it never reaches server logs or `Referer`. The
  GUI reads it, clears the fragment with `history.replaceState` and stores it like a pasted
  token (D109).
- **Failures:**
  - A failed login redirects to `return_to#error=<code>&message=…`, and the GUI shows it on the
    sign-in page.
  - `login_failed` (2014) covers a bad state, nonce, code or ID-token signature.
  - `login_no_access` (2015) means nothing matched and there was no default grant.
  - Every attempt that gets as far as claims is recorded in `login_attempts`: outcome, provider,
    subject, display name, groups. Admins can build a binding from a denied attempt
    (`metor-ci identity-provider attempts`, GUI "Recent sign-ins"). These rows are pruned with
    `delivery_retention_hours`.

### 4.2 Provider adapters (`metor-ci-server/src/oidc/`)

The `openidconnect` 4 crate, and its `oauth2` re-export for GitHub, behind one enum dispatch.
There are no traits: `match provider.kind`.

| Kind | Flow | Claims → `Identity` |
| --- | --- | --- |
| `oidc` | Discovery (cached 1h per issuer), auth code + PKCE + nonce, ID-token verification with JWKS | `sub`; `email` if `email_verified`; `name`/`preferred_username`; groups from `groups_claim` (string or array) |
| `entra` | `oidc` with issuer `…/{tenant}/v2.0`; `tid` must equal the configured tenant | `oid` as the id (stable across apps, unlike `sub`); `groups` (object ids); on overage (`_claim_names.groups`), `POST graph.microsoft.com/v1.0/me/getMemberObjects` with the access token (needs the `GroupMember.Read.All` delegated permission; `extra_scopes` carries it) (D111) |
| `github` | OAuth2 code + PKCE (no ID token) against `github.com/login/oauth` (or `api_url`'s host), scopes `read:user user:email read:org` | `GET /user` → id, login, name; `/user/emails` → primary verified email; `/user/orgs` → `org`; `/user/teams` → `org/team` slugs. Paged, capped at 500 groups |

```rust
/// Who signed in, normalized across providers. Also the `when` context.
pub struct Identity {
    pub subject: String,               // the stable id
    pub email: Option<String>,         // verified only
    pub name: String,                  // display: name, else login/preferred_username, else subject
    pub groups: Vec<String>,
    pub claims: serde_json::Value,     // raw ID-token claims (oidc/entra) or the /user object (github)
}
```

### 4.3 Resolving the grant

1. Load the enabled provider and its bindings in the callback's read transaction.
2. A binding matches if its subject matches (`User` by id, `Email` by verified email
   case-insensitively, `Group` by membership) **and** its `when`, if any, evaluates true over
   `{subject, email, name, groups, claims}`.
3. The effective grant is the provider's `default_grant` (if any) joined with every matching
   binding. Role: admin beats user. Rights: union, deduplicated.
4. An empty grant (no role and no rights) is `login_no_access`.
5. Check the result against the certificate's `max_role` before minting. A grant beyond the cap
   is `grant_exceeds_delegation`, the attempt is recorded, and the login page says so.

### 4.4 The session token

Authority block, signed by the session key with `root_key_id(1)`:
```
session(<session id>);
identity("<provider name>", "<subject>");
role("user");  right(...);   // from the grant
check if time($t), $t <= <now + session_ttl>;
```
`VerifiedToken` gains `session_id: Option<i64>` and `identity: Option<(String, String)>`. The
datalog facts are what's trusted; the `sessions` row is only for liveness.

## 5. Sessions, revocation and actors (D109, D110)

- **The `sessions` table** sits outside `objects`, like deliveries:
  `id (seq), provider_id, subject, name, email, grant jsonb, created_at, expires_at,
  revoked_at, last_seen_at`.
  - `last_seen_at` is touched at most once a minute.
  - Rows are pruned 7 days after `expires_at`.
- **Liveness check:** `Authed` looks the session up on every request that carries `session(id)`,
  through a per-process cache of 30 s. Revocation `NOTIFY`s on the existing channel (op
  `session_revoked`), so every replica drops the cache entry at once and the 30 s only matters
  if a notification is lost. A revoked or missing row is `session_revoked` (2013, 401), which
  the GUI already handles like an expired token.
- **Mapping changes apply at the next sign-in** (D109). Admins revoke a session to force one.
  `role-binding update`/`delete` print how many live sessions came from the old version, with a
  `--revoke-sessions` flag.
- **Actor:** `Actor::Session { id: SessionId, grant: Grant }`.
  - Handlers that gate on `Actor::Admin` today (queue config, webhook writes, runner delete)
    accept a session whose grant has `role: admin`.
  - Otherwise the policy decides through rights, and handlers with validator-side rules check
    `actor.may(op, resource, name)`. That is one method on `Actor`, so `Admin`, `User` and
    `Session` share one code path.
- **`created_by` (D110):** `Job` and `QueueEntry` gain a server-set, immutable
  `created_by: Option<Principal>`, defaulted for old payloads:
  ```rust
  #[serde(tag = "kind", rename_all = "snake_case")]
  pub enum Principal {
      Token { role: String },                            // minted admin/user tokens
      Runner { id: RunnerId },
      Job { id: JobId },
      Webhook { id: WebhookId },
      Session { provider: String, subject: String, name: String },
  }
  ```
  A popped job copies its entry's `created_by`. This is a wire change: fixtures gain
  `"created_by": null` and the snapshots are re-accepted. `JobFilter` gains `created_by_subject`.
- `GET /api/v1/whoami` (the caller info) gains `identity` and `session_expires_at`.

## 6. Client and CLI

- **Client:**
  - `auth_providers()`, `identity_providers()`, `role_bindings()`, `sessions()`.
  - `Api<IdentityProvider>::{set_secret, clear_secret, attempts}`.
  - `Client::login_url(provider, return_to)`.
- **`metor-ci auth`:**
  - `keygen --session`.
  - `delegate --root-key --session-pub --max-role --ttl`.
  - `inspect` learns certificates and session tokens.
  - `login [PROVIDER]` (D112): picks a provider (prompting if there are several), binds
    `127.0.0.1:0`, opens the browser at `/auth/{p}/login?return_to=http://127.0.0.1:{port}/done`,
    and waits up to 5 min. The loopback page is a tiny HTML that posts the fragment back to the
    listener. The token is saved to `$XDG_STATE_HOME/metor-ci/session.token` (0600).
  - `logout`: revokes, then deletes the file.
  - **Token lookup order** (unchanged first two): `METOR_CI_TOKEN`, then `[cli] token_path`,
    then the session file. `auth login` warns when an earlier source is set, because it would
    win.
- `metor-ci identity-provider {list,get,create,update,delete,secret set|clear,attempts,watch}`.
  `create` prints the callback URL to register with the provider.
- `metor-ci role-binding {list,get,create,update,delete,test,watch}`. `test --provider P
  --identity file.json` runs §4.3 locally against a pasted identity, or one copied from an
  attempt (`--from-attempt ID`), and prints which bindings match and the resulting grant.
- `metor-ci session {list,revoke}`.

## 7. GUI

- **Sign-in page:**
  - Provider buttons from `/api/v1/auth/providers`, above the existing paste-a-token form, which
    stays for minted tokens.
  - Clicking navigates to `/auth/{p}/login?return_to=/login`. On return the page reads
    `#token=` or `#error=`.
- **Expiry:** a 401 `session_revoked` or `token_expired` on a session token returns to sign-in
  with "Your session ended" and remembers the route to come back to.
- **Sidebar:** an **Access** entry (admins see it; others get a read-only view) with tabs
  **Providers | Role bindings | Sessions | Sign-ins**.
  - **Providers:** a list, then a detail page with the callback URL (copyable), secret status,
    and a set/clear-secret dialog. Create and edit are forms that switch fields by kind.
  - **Role bindings:** a list grouped by provider. The editor form has a subject picker (kind
    plus id; group and user suggestions come from recent sign-ins), a `when` field validated
    with the shared renderer, and a grant editor (role select plus rows of op × resource × name).
  - **Sessions:** a table (who, provider, grant summary, created, expires, last seen) with a
    revoke action.
  - **Sign-ins:** recent attempts with outcomes, and "Create binding from this" on denied ones.
- **Job header:** "by {name}" from `created_by`.
- **Settings › Connection** shows the identity and the session expiry for session tokens.

## 8. Error codes (allocated in `00-overview.md`)

| Code | Name | HTTP |
| --- | --- | --- |
| 1027 | bad_right | 422 |
| 1028 | bad_subject | 422 |
| 1029 | bad_provider | 422 |
| 2011 | delegation_invalid | — (startup), 401 |
| 2012 | grant_exceeds_delegation | 401 |
| 2013 | session_revoked | 401 |
| 2014 | login_failed | 401 |
| 2015 | login_no_access | 403 |
| 3018 | provider_in_use | 409 |
| 3019 | provider_secret_missing | 409 |
| 3022 | provider_unreachable | 502 |
| 5110 | login_timeout | — |
| 5111 | browser_open_failed | — |

## 9. Tests

- **Auth crate:**
  - delegation issue/verify round trip, with expiry and a mismatched key
  - session tokens verify only by key id 1
  - a session token beyond `max_role` is refused
  - root tokens with key id 1 fail
  - `right` facts: glob to regex and anchoring, named vs unnamed targets
  - a right can't widen a job-token block
- **Types:**
  - validators for grants, subjects and providers
  - fixtures for the new objects, `Principal` and `created_by`
  - the `when` context
- **Server:**
  - **A mock IdP** (`testing::MockIdp`, axum on a random port) serves discovery, JWKS (RSA, via
    `openidconnect`'s `CoreRsaPrivateSigningKey`), the token endpoint, and GitHub-shaped
    `/user*` routes. Tests drive login → callback with `reqwest` without following redirects.
  - **Login cases:** state, nonce and PKCE mismatches; replayed state; wrong tenant; unverified
    email; Entra overage via a mock Graph route; the default grant; no access; over the cap.
  - **Sessions:** revocation through `NOTIFY` across two `AppState`s on one database; expiry; a
    deleted provider revokes its sessions.
  - **`created_by`:** set on create, enqueue and pop.
  - **Policy:** rights end to end (a right-holder updates queue `bench-1` but not `prod`).
- **CLI:**
  - `role-binding test` output snapshots
  - `auth login` against `MockIdp`, with the browser step replaced by a GET from the test
- **GUI:** `TestAppContext` tests for the sign-in page with providers, the fragment handoff,
  binding form validation, and the sessions table.

## 10. Milestones

1. **O1 auth:**
   - `Delegation`
   - `TrustedKeys`
   - session minting (`SessionSpec::mint`)
   - `right` facts and the policy rules
   - the vocab move to types
   - `auth keygen --session`, `auth delegate`, `auth inspect`
2. **O2 types:**
   - `IdentityProvider`, `RoleBinding`, `Grant`, `Subject`, `Identity`, `Principal`
   - `created_by` on `Job` and `QueueEntry`
   - the sessions and attempts API types
   - validators, codes, fixtures and an exchange scenario
3. **O3 server objects:**
   - provider and binding CRUD
   - the secrets table
   - the `sessions` and `login_attempts` tables (one migration)
   - `Authed` with `TrustedKeys` and the liveness cache
   - `Actor::Session`, `actor.may`
   - `created_by` stamping
   - the sessions API
4. **O4 sign-in:**
   - the `oidc/` adapters
   - the `/auth` routes
   - grant resolution
   - `MockIdp` and the login tests
5. **O5 client and CLI:** the commands in §6, including `auth login`/`logout`.
6. **O6 GUI:** the sign-in page, the Access section, and `created_by` in the job header.

## Implementation notes

Choices made without a decision, for review:
- **Delegation format:** the certificate is itself a biscuit (`delegation`, `max_role`, a time
  check), not a new format.
- **Rights under a `user` certificate:** rights are allowed, but they can never target
  `identity_provider` or `role_binding`, so a session can't grant itself more. Refusing
  `delete` rights under a `user` certificate is left open.
- **Globs:** compiled to anchored regexes for biscuit's `.matches()`, with a restricted
  character set so no regex syntax leaks through.
- **Entra subject:** keyed by `oid`, not `sub`. Entra's `sub` is per-application, so it would
  change if the app registration were replaced.
- **GitHub groups:** keyed by slug (`org`, `org/team`). Slugs can be renamed. Numeric ids are
  stable but unreadable in the UI.
- **Liveness cache:** 30 s per process, invalidated through `NOTIFY` on revoke.
- **CLI token lookup:** the session file comes last, so existing `token_path` setups don't
  change.
- **Pending login state:** stored in a `login_attempts` table rather than a signed cookie, so it
  works across replicas and doubles as the sign-in history.
- **Sidebar:** an **Access** entry. D70 reserved "Settings" for connection and appearance.

### O1 (auth), as built

- **`metor-ci-types/src/grant.rs`** holds `Operation`, `ResourceKind`, `GrantRole`, `Grant` and
  `Right`, not a separate `auth_vocab.rs`. `metor-ci-auth` re-exports `Operation` and
  `ResourceKind`, so existing imports are unchanged.
  - `ResourceKind` gains `IdentityProvider` and `RoleBinding` now, with `is_named` and
    `is_access`.
  - `Right::pattern` escapes every non-alphanumeric character except `_`.
- **Moved up from O2:** `Grant`, `Right` and `validate_grant` (1027 `bad_right`), because minting
  needs them.
- **`Delegation`:**
  - `new(key, max_role, now, ttl)`, `issue(&root)`, `verify(cert, &root_pub, now)`,
    `check_key(&session_kp)`.
  - Verification runs an authorizer with `time(now)`, so an expired certificate fails there.
  - The certificate has no `role`, so `VerifiedToken::verify` rejects it as a bearer token.
- **`TrustedKeys { root, session: Option<Delegation> }`:** `VerifiedToken::verify` now takes it.
  `TrustedKeys::root(pk)` covers the root-only case.
- **Verifying session tokens** (key id `SESSION_KEY_ID` = 1):
  - They need exactly one `session` and one `identity` fact, may carry at most one role, and
    never `runner`.
  - `role("admin")` under a `user` certificate is `grant_exceeds_delegation`, and so is any
    `right` on an access resource.
- **`VerifiedToken`:**
  - `role` becomes `Option<Role>`: root-signed tokens still need exactly one, and a session
    token may carry rights only.
  - New field `session: Option<SessionClaims {id, provider, subject}>`.
- **`SessionSpec::mint`:**
  - It checks the key against the delegation, refuses empty or invalid grants (`mint_invalid`),
    and applies the cap.
  - The expiry is `min(now + ttl, delegation.expires_at)`.
- **Two `POLICY` rules,** as in §2. Rights in appended blocks grant nothing; there's a test.
- **`TokenInfo`:**
  - `role` becomes optional.
  - New fields: `session`, `rights` (printed as `resource op pattern`) and `delegation`
    (`(key, max_role)`).
  - `auth inspect` prints a certificate or a session token in its own layout.
- **Interim server change:** `AppState.root` becomes `keys: Arc<TrustedKeys>`, with no session key
  until O3. `Authed::role()` maps a role-less token to `User`, a placeholder until
  `Actor::Session` arrives in O3.
- **CLI:**
  - `auth keygen --session` writes `session.key` and `session.pub` (`write_session`).
  - `auth delegate --session-pub --max-role admin|user [--ttl 365d] [--private-key]` prints the
    certificate to stdout.

### O2 (types), as built

- **`identity.rs`:**
  - `IdentityProvider`, with `kind` **flattened** on the wire (`{"kind":"entra","tenant":…}`),
    and `ProviderKind`.
  - `RoleBinding`, `Subject` with `matches(&Identity)`, and `Identity`.
  - `GrantResolution`, `BindingMatch` and `MatchOutcome`.
- **`IdentityProviderDerived` is only `{secret_set}`.** The callback URL needs the server's public
  URL, which objects don't know. `ServerInfo` gains `public_url`, and clients build
  `{public_url}{IdentityProvider::callback_path(name)}`.
- **`principal.rs`:** `Principal` (token, runner, job, webhook, session) with `label()`.
  `Job.created_by` and `QueueEntry.created_by` are `Option<Principal>`. They stay `null` until O3
  stamps them, and every fixture now carries the field.
- **New ids:** `IdentityProviderId`, `RoleBindingId`, `SessionId`, `LoginAttemptId`.
  `ObjectType` gains `IdentityProvider` and `RoleBinding` (`/identity_providers`,
  `/role_bindings`).
- **`api/access.rs`:**
  - creates: `CreateIdentityProvider` (with `into_parts`), `CreateRoleBinding` (`provider` by id
    or name)
  - filters: `IdentityProviderFilter`, `RoleBindingFilter` (`provider` is an id),
    `SessionFilter` (`all` includes revoked and expired sessions)
  - sign-in page: `AuthProviders`, `ProviderButton`
  - sessions and attempts: `Session`, `SessionList`, `LoginAttempt`, `LoginOutcome` (including
    `pending` for a redirect that never came back), `LoginAttemptList`
- **`CallerInfo::Session`** carries `{session_id, provider, subject, name, grant}`.
- **Validators** (`validate/access.rs`), returning `AccessUpdate`:
  - **Providers:** https URLs, with plain http only for localhost, `[::1]` and `127.0.0.1`.
    Tenants are GUIDs or domains. Scopes are printable ASCII. `default_grant` goes through
    `validate_grant`.
  - **Bindings:** subjects are 1–256 characters, and emails need an `@`. The grant may not be
    empty. `when` must compile (template feature). The provider can't change on update.
  - **Codes:** 1028 `bad_subject`, 1029 `bad_provider`.
- **`template.rs`:**
  - `WhenExpr` compiles and evaluates a binding's `when` over an `Identity`.
    `GrantResolution::resolve` implements §4.3.
  - minijinja's strict mode treats a missing top-level attribute (`claims.nope`) as falsy, not as
    an error. Only deeper access (`claims.nope.x`) errors. Both fail closed: the binding doesn't
    apply.
- **New fixtures:**
  - `objects/identity_provider`, `objects/role_binding`
  - `write/create_identity_provider`, `write/create_role_binding`
  - `list/sessions_page`, `list/login_attempts_page`
  - `info/auth_providers`, `info/caller_session`
  - `job_running`, `job_popped` and `queue` now carry non-null principals.
- **Moved to O3:** the exchange scenario, which needs the server routes.
- **Server changes needed to compile:**
  - `DbObjectType` variants (the enum values arrive in O3's migration)
  - watch filters for both types (`RoleBindingFilter.provider` matches the payload's
    `provider`)
  - `public_url: None` in `/info`
  - `created_by: None` placeholders

### O3 (server), as built

- **Migrations:**
  - `000005_access_types` adds the two `object_type` values on their own, because Postgres
    won't let an index name an enum value committed in the same transaction.
  - `000006_sign_in` creates `identity_provider_secrets`, `sessions` (ids from `session_seq`;
    the grant column is `granted`, since `grant` is reserved), `login_attempts` (also holding a
    pending redirect's state, nonce and PKCE verifier for O4) and `objects_binding_provider`.
  - Every table cascades from its provider row, so deleting a provider ends its sessions.
- **Config:** `session_key_path`, `session_cert_path`, `public_url` and `session_ttl_hours`
  (default 12).
  - `finalize` requires the key and certificate together, and `public_url` whenever sign-in is
    on. It also strips trailing slashes from `public_url`.
  - `load_signer` verifies the certificate against `root.pub` and checks it names the key. Both
    failures are startup errors.
- **App state:**
  - `serve_on` takes a `Trust {root, signer}`.
  - `AppState` gains `signer: Option<Arc<SessionSigner>>`; `keys.session` is the signer's
    delegation.
  - The test server always enables sign-in, with an admin-capped certificate valid for 30 days,
    and `public_url` set to its URL. `TestServer::sign_in(provider, identity, grant)` starts a
    session the way the O4 callback will.
- **`model/session.rs`:**
  - `SessionSigner::start` takes an id from `session_seq`, mints, then inserts the row.
  - `live` reads the row on every session request, and touches `last_seen_at` at most once a
    minute off the request path.
  - `list`, `revoke`, `prune` (sessions a week after they end, attempts after
    `delivery_retention_hours`).
- **Liveness deviates from §5:** there is no 30 s cache or `NOTIFY`. Each session request does
  one primary-key read joined to its provider. A revoke takes effect on the very next request,
  and a cache can come later if the read ever shows up.
- **`Authed`:**
  - `session: Option<Session>` is checked against the token's identity.
  - `principal()` feeds `created_by`.
  - `caller()` reports `CallerInfo::Session`.
- **No `Actor::Session` (deviates from §5):** sessions map onto the existing actors: role admin
  becomes `Admin`, anything else `User`. `Authed::actor_for(op, resource, name)` returns `Admin`
  when a right covers that one object (`Grant::rights_cover`, a glob matcher with the same
  semantics as the policy's regex).
  - The queue, webhook and runner PUT handlers use `actor_for`, so `update queue bench-*`
    changes those queues' config.
  - Validators are unchanged.
- **`created_by`:**
  - `model::job::Origin {trigger, created_by}` replaces the `trigger` argument (`create_with`,
    `create_in`).
  - `POST /jobs` records `authed.principal()` and webhooks record `Principal::Webhook`. Queue
    entries carry it, and pops copy it.
  - `stamp_job_update` keeps the stored `created_by` when a PUT omits it, so minimal PUT bodies
    stay valid.
- **Routes:**
  - `/api/v1/auth/providers` is unauthenticated. `sign_in` is true only with a signer and a
    `public_url`.
  - `/identity_providers[/{ref}[/secret|/attempts|/watch]]`; attempts are admin only.
  - `/role_bindings[/{ref}[/watch]]`.
  - `/sessions`: admins list all, sessions list their own, other tokens get an empty list.
  - `DELETE /sessions/{id}`: admins revoke any session, the owner their own.
  - `DELETE /sessions/self`: 400 for minted tokens.
- **Responses:**
  - Deleting a referenced provider is 409 `provider_in_use` (3018).
  - A binding naming an unknown provider is 422 `bad_provider` at `/provider`.
  - An ended session is 401 `session_revoked` (2013).
- **`/healthz`:** reports `delegation: none|ok|expiring`. `expiring` (under 14 days) makes the
  status `degraded`.
- **`/info`:** returns `public_url`.
- **Tests:**
  - **Exchange 14 (`14-access`):** provider CRUD, the write-only secret, the sign-in page, a
    binding stored by provider id, rights refused on access objects, and `provider_in_use`.
  - **Exchange fixtures:** every job now shows `created_by: {"kind":"token","role":"user"}`.
  - **`tests/access.rs`:** CRUD and validation, sessions (identity, `created_by`, listing,
    revoke, sign-out, provider deletion), rights end to end, and `healthz`.
- **Example config:** sign-in keys are listed as comments.

### O4 (sign-in), as built

- **`src/oidc.rs`, one module, not a directory:** `Flows`, in `AppState.oidc`, holds a reqwest
  client (redirects off, 15 s timeout, `metor-ci/<version>` user agent) and a one-hour discovery
  cache per issuer. `openidconnect` 4.1 and `oauth2` 5 run without default features, through a
  closure adapter over the workspace's reqwest 0.13, so there is one reqwest.
- **`Flows::begin`:** a fresh state, nonce (OIDC kinds) and S256 PKCE challenge for every kind,
  GitHub included.
- **`Flows::finish` per kind:**
  - **Common to OIDC kinds:** after `openidconnect` verifies the ID token (signature via JWKS,
    issuer, audience, expiry, nonce), its payload is read as plain JSON for the claims the core
    types don't model.
  - **Generic OIDC:** `sub`. `email` only when `email_verified` is `true` (or `"true"`). Groups
    from the top-level `groups_claim`. **No userinfo call** (deviates from §4.2): everything
    used comes from the ID token.
  - **Entra:**
    - The issuer is `{authority}/{tenant}/v2.0`, and `tid` must equal the tenant. The subject
      is `oid`.
    - `email` counts only with `xms_edov: true`, Entra's verified-email optional claim.
      Otherwise Entra users match by id or group, not by email.
    - On overage (`_claim_names.groups`) the groups come from
      `POST {graph}/v1.0/me/getMemberObjects` with the access token.
    - **Kind changes (amend O2):** `ProviderKind::Entra` gains optional `authority` and
      `graph_url` for sovereign clouds (which also lets tests point it at the mock). The
      tenant must be a GUID, because a domain or `common` makes discovery report a different
      issuer.
  - **GitHub:**
    - The web and API roots come from `api_url` (`https://ghe.example.com/api/v3` means web
      `https://ghe.example.com`).
    - The subject is the numeric user id. The name is `name`, else `login`.
    - The email is the primary verified one.
    - Groups are `org` plus `org/team` from `/user/orgs` and `/user/teams`, in pages of 100,
      capped at 500.
- **`model/signin.rs`:**
  - **`begin`** stores a `pending` attempt with the state, nonce, verifier and `return_to`.
  - **`finish`** takes the attempt atomically: a `FOR UPDATE` CTE clears the secrets, matches
    only pending attempts under 10 minutes old, and is scoped to the provider. It then
    exchanges the code, resolves the grant through `GrantResolution::resolve`, checks the cap,
    starts the session and records the outcome with the identity.
  - **Refusals and failures:**
    - `no_access` (2015) and `exceeds_delegation` (2012) record the identity.
    - Provider and exchange errors record `failed {code, message}`.
    - A provider's `?error=` is `login_failed` (2014), carrying `error_description`.
- **`return_to`:**
  - Allowed: a path on this server (`/`, but not `//`), or `http://` on a loopback host with a
    port and no user info. Default `/login`.
  - Anything else is a 400 JSON error before any redirect.
  - The outcome travels as `#token=…` or `#error=MCI-…&message=…`.
- **`/auth/{provider}/login`:** errors such as a disabled provider, no secret (`3019`) or
  sign-in being off redirect back with an error fragment.
- **`/auth/{provider}/callback`:** a state that is unknown, replayed or expired has nowhere safe
  to go, so it gets a small 400 HTML page with a link to `/login`.
- **`testing::MockIdp`:**
  - It serves discovery at any `…/.well-known/openid-configuration`, with the issuer taken
    from the path prefix.
  - `/authorize` signs in at once and redirects. `/token` checks client auth and PKCE and
    signs RS256 ID tokens with an embedded test-only key (`testing/mock_idp_key.pem`).
  - It also serves `/jwks`, GitHub's `/login/oauth/*` and `/api/v3/user*`, and Graph's
    `getMemberObjects`.
  - It ships in the library because other crates' tests use `testing`; it is never
    reachable from `serve`.
- **`tests/signin.rs`:**
  - generic OIDC with a group binding, the no-access attempt record, and the loopback
    `return_to`
  - verified and unverified email
  - Entra with a wrong tenant, and overage via Graph
  - GitHub teams with a default grant
  - open-redirect refusal, the missing secret, replay, and a provider declining
  - **Not covered end to end:** `exceeds_delegation`, because the test server's certificate is
    admin-capped. The cap itself is tested in `metor-ci-auth`.

### O5 (client and CLI), as built

- **Client:**
  - `identity_providers()`, `role_bindings()`, `root_url()`.
  - `login_url(provider, return_to)`.
  - `auth_providers()` (no token), `sessions(filter, page)`, `revoke_session(id)`,
    `sign_out()`.
  - `Api<IdentityProvider>::{set_secret, clear_secret, attempts}`.
  - `hook_url` now goes through `root_url`.
- **`auth login [PROVIDER] [--no-browser]`:**
  - It asks `/auth/providers` and picks the provider: the one named, the only one, a prompt on
    a terminal, or a usage error that lists the names.
  - It binds `127.0.0.1:0` and prints the URL to stderr in every output format (otherwise
    piped use couldn't sign in), then opens the browser with `open`, `xdg-open` or `start`. A
    browser that fails to open is a warning, not an error, so 5111 `browser_open_failed` is
    never registered.
  - The listener serves `/done`, a page whose script posts `location.hash` to `/result` and
    clears it from the address bar, and takes the first result that carries `token` or
    `error`. It gives up after 5 minutes (5110 `login_timeout`, exit 5).
  - A refusal comes back as the server's own error (code and message from the fragment), so
    exit codes match the API's.
  - On success it saves the token to `$XDG_STATE_HOME/metor-ci/session.token` (0600), confirms
    it through `/info`, and warns if another token takes precedence.
- **Token lookup (refines §6):** `--token-file`, then `$METOR_CI_TOKEN`, then a *configured*
  `token_path`, then the session file, then the default token path. A plain `auth login` takes
  effect unless `token_path` is set explicitly. `Source::Session` reports "auth login".
- **`auth logout`:** signs the session file's token out (a 401 counts as already done) and
  deletes the file.
- **`identity-provider`:**
  - `list`, `get` (with the callback URL from `/info`'s `public_url`).
  - `create`/`update -f` (validated locally; `update` keeps `secret_set_at`).
  - `enable [--off]`, `delete`, `secret set [--stdin]|clear`, `attempts`.
- **`role-binding`:**
  - `list [--provider]`, `get`, `create`/`update -f` (`update` pins the provider and warns
    that live sessions keep their grant), `delete`.
  - `test PROVIDER (-f identity.json | --attempt ID)` resolves locally with
    `GrantResolution::resolve` and exits 1 when the grant is empty. Attempts keep no claims,
    so a `when` that reads `claims` fails when testing from an attempt.
- **`session list [--provider --subject --all --limit]`, `session revoke IDS…`.**
- **No `watch` (deviates from §6):** neither `identity-provider` nor `role-binding` gets
  `watch`. Both change rarely and the GUI watches them.
- **Test:** the e2e `sign_in_end_to_end`:
  - providers and bindings from files, the secret over stdin, and `role-binding test` (match
    and refusal)
  - `auth login` against `MockIdp`, with the test as the browser (three redirects, then a POST
    of the fragment to the listener)
  - the session used by `session list` and `auth inspect`, then `auth logout` revoking it

### O6 (GUI), as built

- **Sign-in page:**
  - It fetches `/auth/providers` with an anonymous client and shows a button per enabled
    provider above the paste-a-token form.
  - A button leaves the app (`platform::open`, which is `location.assign`) for
    `login_url(provider, <current path>)`.
  - `Handoff::take` reads `#token=` or `#error=` from the location, and the page clears the
    fragment with `history.replaceState`. A token goes through the usual `/info` check; an
    error shows in words (2015 and 2012 get their own sentences).
  - `Root::new` signs out an existing session when a handoff arrives, so the new token wins.
- **Session expiry:** `Session::expire` sets `notice` ("Your session ended. Sign in again.") when
  the expired token was a session, and the sign-in page shows it.
- **Session state:** `Session::is_admin` also counts sessions with the admin role, and
  `is_session` reports a session token.
- **Navigation:** routes `/access`, `/access/bindings`, `/access/sessions` and
  `/access/providers/{name}`, an **Access** sidebar entry (lock icon), and `g a`.
- **Access page (deviates from §7):**
  - Tabs **Identity providers | Role bindings | Sessions**, as buttons.
  - Sign-ins live on each provider's page rather than in a fourth tab, because attempts are
    per provider.
  - Lists are plain rows rather than metor-gpui `Table`s, since they are short.
  - Admins get **Add provider**, **Add binding**, and Edit/Delete on bindings.
  - Sessions list with Revoke: everything for admins, your own otherwise.
- **Provider page:**
  - Kind, button label, issuer, tenant or API, client id, the callback URL (from `/info`'s
    `public_url`, selectable), secret status, and the default grant.
  - Admin actions: Enable/Disable, Set/Replace secret, Delete. Deleting is refused with a
    message while bindings still use the provider.
  - The provider's bindings, with Add.
  - Recent sign-ins, admin only, with a Refresh button and **Bind** on `no access` attempts.
    Bind opens the binding form for that user id.
- **Forms** (`views/access/forms.rs`, each an entity rendered as a `Modal`, emitting
  `FormEvent::{Saved, Closed}`):
  - **`BindingForm`:**
    - Fields: name, fixed when editing. Provider as buttons, fixed when editing. Subject kind
      (Group / User id / Email) plus a value. `when`.
    - Role selector: No role / User / Admin.
    - Rights rows: an operation and a resource selector each, plus an optional name glob.
      The selectors only offer the resources rights may target.
    - Description.
    - It validates locally with `validate_role_binding_create` before saving.
  - **`ProviderForm`:** kind selector, name, button label, issuer, tenant or API URL by kind,
    groups claim (OIDC), client id, and an optional secret that is set right after create.
    Saving opens the new provider's page.
  - **`SecretForm`:** one field.
- **Job header:** shows **Created by** from `created_by` ("Ada · github" for sessions,
  `Principal::label` otherwise).
- **Tests:**
  - `signing_in_through_a_provider`: the login page lists GitHub, the button opens the login
    URL, and a `#token=` handoff signs in with a session and clears the fragment.
  - `role_bindings_are_made_on_the_access_page`: the form creates a binding with a scoped
    right.
  - A route round-trip covers the new paths.
- **Not checked in a real browser yet** (CLAUDE.md: GUI changes are checked by the user).

### After O6: GitHub logins, Sign out, provider icons

From trying sign-in against real GitHub:

- **GitHub logins in user bindings.** Binding the login `sphw` as a user id never matched,
  because GitHub's subject is the numeric id. `Subject::User` gained an optional `login`; `id`
  now defaults to empty and is serialized as before, so the fixtures are unchanged.
  - A binding may give `login` without `id`. Before the transaction, the create and PUT
    handlers (`http/access.rs` `resolve_login`) look it up with an unauthenticated
    `GET {api}/users/{login}` (`Flows::github_user`) and store GitHub's id and spelling.
    Matching uses only the id, so a renamed login can't be taken over.
  - A login is checked against GitHub's rules (`validate_subject`) before it goes into a URL.
    An unknown login, a malformed one, or a login on a non-GitHub provider is 422
    `bad_subject` at `/subject/login`. GitHub being unreachable or rate limited is 502
    `provider_unreachable`. No new codes.
  - When both are given, the id is kept and the login isn't re-checked. The GUI sends both
    only when the login field still shows the binding's stored login; a changed login is sent
    alone, so it is looked up again.
  - GUI: the subject kind is "User". For a GitHub provider, digits are an id and anything
    else a login, with a hint under the field. Lists show `user sphw (83453)`.
  - `MockIdp` serves `/api/v3/users/{login}` for its one GitHub user.
- **Sign out.** Settings' token row has **Sign out** in place of **Clear**. For a provider
  session it calls `DELETE /sessions/self` first, then forgets the token. A failure other than
  401 is reported on the sign-in page. A pasted token is only forgotten, as before.
- **Provider icons.** Sign-in buttons lead with a glyph from the bundled Nerd Font
  (`glyph_button`): Octicons' GitHub mark (U+F408), the Material Design Microsoft logo
  (U+F0372) for Entra ID, and Font Awesome's key (U+F084) for other OIDC providers. The glyph
  pins `BUNDLED_FAMILY`, so it survives a different UI font. No new assets.
- **Binding dialog width.** The form body was 520 px inside a `Modal` capped at 520 px
  including 16 px padding, so it overflowed. It is 480 px, like the provider form.
- **Sign-in page.** When the server offers providers, the card shows only their buttons and a
  "Use a token or another server" link. The link reveals the token and server fields, with
  "Back to sign-in options" to return. With no providers, the token form is the page as before.
  The card shows "Loading…" until `/auth/providers` answers, so the token form doesn't flash
  first; a failed request counts as no providers.
