# Plan 21: CLI contexts and private CAs

metor-ci is often hosted behind a certificate authority the client machine doesn't trust: an
internal CA, a cluster's own issuer, or a self-signed certificate. Today the CLI can't talk to
such a server at all, and it remembers only one server. This plan adds:

- **contexts**: named servers in the config file, each with its URL, token, project and
  trusted CA, selected like kubectl's;
- **trust on first use**: `auth login` and `auth save-token` show a certificate they can't
  verify and offer to trust its CA, saving it into the context;
- a CA setting for scripts (`--ca-cert`, `METOR_CI_CA_CERT`) and for runners (`ca_cert`).

Decisions: D193 (what is trusted), D194 (one TLS setup), D195 (contexts), D196 (tokens in the
config), D197 (login and contexts), D198 (migration), D199 (context commands), D200 (scripted
trust), D201 (runners). Branch `cli-contexts` off `gui-polish`.

## 1. What is trusted (D193)

When the server's certificate fails verification because its issuer is unknown, the CLI
fetches the chain the server presents and offers its **top certificate** (the CA, or the
certificate itself when it is self-signed):

```
! https://ci.internal:8443 presents a certificate this machine doesn't trust
  CA       CN=Internal Root CA, O=Example
  valid    2025-01-01 to 2035-01-01
  sha256   4F:2A:…:91
◆ Trust this CA for ci.internal?
```

Accepting saves the CA's PEM into the context. From then on the context's connections trust it
**in addition to the OS trust store**, and hostnames are still checked, so renewals under the
same CA keep working and a move to a public certificate needs nothing.

A later connection that fails verification is an error naming the context and the presented
CA's fingerprint, with a hint to run `auth login` again, which shows the saved and presented
fingerprints side by side before asking.

## 2. One TLS setup for HTTP and watches (D194)

Today plain requests trust the OS store (reqwest's rustls-platform-verifier) while watches and
log tails trust only the bundled Mozilla roots (tokio-tungstenite's webpki-roots), so even a CA
installed in the OS store breaks `job follow` and `watch`.

`metor-ci-client` builds **one rustls `ClientConfig`** per client: rustls-platform-verifier
with the extra CAs as additional roots. reqwest takes it with `tls_backend_preconfigured`
(`use_preconfigured_tls`), and the websocket connects through it with tungstenite's rustls
`Connector`. `ClientBuilder::ca_certs(pem)` adds CAs. `tls::probe(url, extra)` connects without
sending a request and reports either success or the presented chain with the verification
error, for the prompt.

## 3. Contexts (D195)

```toml
[cli]
context = "prod"        # the current context
output = "table"
color = "auto"

[cli.contexts.prod]
api_url = "https://ci.internal:8443"
token = "En0K…"         # or token_path = "~/keys/prod.token"
project = "web"
ca_cert_pem = """
-----BEGIN CERTIFICATE-----
…
-----END CERTIFICATE-----
"""
ca_fingerprint = "sha256:4F2A…91"   # or ca_cert = "~/certs/prod.pem"
```

Contexts sit under `[cli]` so the server and runner, which share the file in the example setup
and reject unknown keys in their own blocks, never see them.

Resolution, for each command:

| Setting | Order |
| --- | --- |
| context | `--context`, `METOR_CI_CONTEXT`, else the context whose `api_url` equals `--api-url`/`METOR_CI_API_URL` when one is given, else `[cli] context` |
| api_url | `--api-url`/`METOR_CI_API_URL`, the context's, `http://127.0.0.1:8420` |
| token | `--token-file`, `METOR_CI_TOKEN`, the context's `token` or `token_path` |
| project | `--project`, `METOR_CI_PROJECT`, the context's, `default` |
| CA | `--ca-cert`, `METOR_CI_CA_CERT`, the context's `ca_cert_pem` or `ca_cert` |

A context's token and CA are used only against its own `api_url`: `--context prod --api-url
https://elsewhere` is a usage error, so a token never goes to a server it wasn't issued by.

## 4. Tokens in the config (D196)

The config file holds tokens, so the CLI writes it with mode **0600** (creating
`$XDG_CONFIG_HOME/metor-ci/config.toml` when no file is in use) and warns when a file holding a
token is readable by group or others. Writes go to **whichever config file is in use**
(`--config`, `METOR_CI_CONFIG`, else the XDG file), through `toml_edit`, so comments and the
other blocks survive.

## 5. Login and contexts (D197)

`auth login` and `auth save-token` take `--context NAME` and `--api-url`. The context is
`--context`, else the current context when no URL is given, else the URL's host (with its port
when not the default). They create or update it, store the token, and make it current.
Before anything else they probe the URL's TLS and run §1's prompt when it fails.

## 6. Migration (D198)

On the first run that loads a config file with the old `[cli]` keys (`api_url`, `token_path`,
`project`) and no contexts, they become a context named `default` and are removed from `[cli]`,
which gets `context = "default"`. A saved session token (`$XDG_STATE_HOME/metor-ci/session.token`)
or the old default token file (`$XDG_CONFIG_HOME/metor-ci/token`) moves into it as `token`,
the session first, as before, and the file is deleted. A configured `token_path` stays a
`token_path`. Without a config file, a saved token alone creates the XDG file.

## 7. Context commands (D199)

- `context list`: name, URL, project and CA fingerprint, the current one marked.
- `context use NAME`: makes it current.
- `context show [NAME]`: its settings, the token redacted to its kind and expiry.
- `context remove NAME [--sign-out]`: deletes it, after ending its session on the server with
  `--sign-out`.

## 8. Scripted trust (D200)

- `--ca-cert PATH` and `METOR_CI_CA_CERT` name a PEM file for one invocation.
- `auth login --trust-ca sha256:…` and `auth save-token --trust-ca …` accept the presented CA
  without a prompt when its fingerprint matches, and fail when it doesn't.
- Without a terminal and without `--trust-ca`, an untrusted certificate is an error that
  prints the fingerprint to pass.

## 9. Runners (D201)

`[runner]` takes `ca_cert` (a PEM path) or `ca_cert_pem`. The runner trusts it for its own
connections and passes `METOR_CI_CA_CERT` into tasks (writing the inline form to a file in the
runner's work directory), so the CLI inside a job reaches the server too.

## 10. Error codes

| Code | Name | When |
| --- | --- | --- |
| 5011 | `client_untrusted_cert` | the server's certificate isn't trusted |
| 5012 | `client_bad_ca` | a configured CA isn't a valid PEM certificate |
| 5111 | `cert_not_trusted` | the user declined the prompt, or `--trust-ca` didn't match |
| 5206 | `context_not_found` | `--context` or `[cli] context` names no context |
| 5207 | `context_mismatch` | a context's URL differs from `--api-url` |

## 11. Milestones

| # | Scope |
| --- | --- |
| T1 | Client: one rustls config, extra CAs, `probe`, the untrusted-certificate error |
| T2 | Config: contexts, resolution, 0600 writes with `toml_edit`, migration, `--context`, `--ca-cert` |
| T3 | Trust on first use in `auth login` and `auth save-token`, `--trust-ca`, context commands |
| T4 | Runner `ca_cert`, `METOR_CI_CA_CERT` in tasks; docs and the example |

## Implementation notes
- **Client (T1):** `metor_ci_client::tls` holds the shared pieces: `parse_pem`, `to_pem`,
  `fingerprint` (`sha256:` and lowercase hex without colons; `fingerprint_matches` ignores
  case, colons and the prefix) and `probe`. Plain requests trust extra CAs through reqwest's
  `tls_certs_merge`, which adds them to its platform verifier, rather than a preconfigured
  rustls config, whose API reqwest marks unstable. Websockets connect through a rustls config
  built from the same platform verifier and CAs.
- `probe` completes a handshake with a verifier that records the chain and defers to the
  platform's, within 10 s. Any certificate error is offered for trust; after the user accepts,
  the CLI probes again with only the new CA, so a certificate that still fails, for example
  for another hostname, is reported instead of saved.
- A certificate failure is `Error::UntrustedCert` (5011) from reqwest and from the websocket
  alike, found by walking the error's sources (and the error inside an `io::Error`, whose
  `source` skips it). Watches treat it as terminal instead of retrying forever.
- **Config (T2):** contexts are `[cli.contexts.NAME]`, so the server's and runner's blocks, which
  reject unknown keys, never see them. `ConfigEdit` edits with `toml_edit` key by key, keeping
  comments and other blocks, and saves atomically with mode 0600. Inline PEMs come out as
  multi-line strings.
- `Ctx::new` doesn't fail on an unknown `--context` or one whose URL differs from `--api-url`.
  The error is raised when a command needs the token or CA, so `auth login --context new`
  works. A URL given without `--context` picks the context with that URL, if any.
- `auth login` and `auth save-token` pick the context as D197 says. A new context named after
  a host that another context already uses for a different URL is a usage error asking for
  `--context`. Re-pointing an existing context at another URL keeps only its project, since
  its token and CA belonged to the old server. `--ca-cert` given to them is saved as the
  context's `ca_cert` path.
- Migration runs before the context is resolved, on every command, and does nothing once a
  context exists or when there is nothing to move, which keeps tasks (no config, tokens in the
  environment) untouched. A configured `token_path` stays a `token_path`; otherwise the
  session token, then the old `$XDG_CONFIG_HOME/metor-ci/token`, moves in as `token` and its
  file is deleted. The example configs were rewritten to contexts so the first run doesn't
  rewrite the checked-in files.
- `config show` gained `context` and `ca` rows and lost `token_path`. `context show` and
  `context list` describe a token by kind and expiry (`session (github), expires …`,
  `admin token`) and never print it.
- **Runner (T4):** `load_ca` writes an inline `ca_cert_pem` to `ca.pem` in the work directory and
  points `ca_cert` at it; `finalize` makes `ca_cert` absolute since tasks run elsewhere.
- **macOS:** the runner's recovery only recognised a leftover task group as its job's on
  Linux (`/proc/*/environ`), so on macOS it never killed leftovers. It now uses libproc's
  `proc_listpgrppids` and `KERN_PROCARGS2`. Apple kernels answer `EPERM` for `killpg` on a
  group of zombies, which made a task's final cleanup fail intermittently; that counts as the
  group being gone there. The process tests use `ps` (in the runner image as `procps`) and a
  `-ef` stdin check instead of `/proc`.
- The prompt was checked by hand at a terminal against `openssl s_server` with a throwaway CA:
  it trusts and saves the CA, and later requests verify with it. That pass dropped the
  platform verifier's own log line (`rustls_platform_verifier=off` in the CLI's default
  filter) and shows the platform's reason instead of rustls' `Other(OtherError(…))`.
- **Not yet checked:** a runner against a TLS server end to end, and the Linux build of the
  per-platform runner code, which this machine can't type-check.
