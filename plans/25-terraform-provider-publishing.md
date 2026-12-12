# Plan 25: Publishing the Terraform provider

`terraform-provider-mci/` (the `mci` provider) lives in this repository, and its only user is
this repository's own CI: `example/k8s/github/terraform/tf.sh` builds it from the checkout into
a local mirror. Anyone else who wants it has to do the same. This plan publishes it to the public
Terraform registry as **`metor-io/mci`**, the source address the provider already serves under
(`main.go`) and every config already names, so `terraform init` installs it like any other
provider.

The provider stays developed here, next to the API it calls. A second repository,
`metor-io/terraform-provider-mci`, exists only because the registry requires one; this
repository exports to it and tags releases there.

Decisions: D275–D278. §10 lists the questions still open, with a recommendation each.

## 0. Background: what the registry requires

- **A public GitHub repository named `terraform-provider-{name}`**, owned by the account or
  organization that becomes the namespace. `metor-io/terraform-provider-mci` gives
  `registry.terraform.io/metor-io/mci`. The registry reads the repository's GitHub releases; it
  can't publish from a subdirectory of another repository.
- **One GitHub release per semver tag** (`v0.1.0`), carrying:
  - `terraform-provider-mci_0.1.0_{os}_{arch}.zip` for each platform
  - `terraform-provider-mci_0.1.0_SHA256SUMS`, and a detached GPG signature of it
    (`..._SHA256SUMS.sig`), from an RSA or DSA key
  - `terraform-provider-mci_0.1.0_manifest.json`, declaring protocol version 6.0
  
  HashiCorp's provider template does all of this with GoReleaser in a GitHub Actions workflow on
  tag push.
- **A one-time registration:** sign in to registry.terraform.io with GitHub as an admin of
  `metor-io`, add the GPG public key to the namespace, and publish the repository. The registry
  then installs a webhook and picks up each new release by itself.
- **Docs** in `docs/` (optional, but the registry page is empty without them), in the layout
  `tfplugindocs` generates from the schema's descriptions.

OpenTofu's registry (`registry.opentofu.org`) takes the same releases: a pull request to
`opentofu/registry` adds the provider and its key.

## 1. Where the code lives

**The monorepo stays the source of truth.** The provider changes in the same commit as the
server API it calls, and its client tests decode the server's golden wire fixtures
(`crates/metor-ci-types/tests/fixtures/api`), which is what makes a wire change that breaks the
provider fail here first. Moving the provider out would lose both.

**The external repository is a generated snapshot**, not a `git subtree split`:

- Each export copies `terraform-provider-mci/` and the wire fixtures into a clean tree and
  commits it as `Sync from metor-io/ci@<sha>`. Nobody commits there by hand.
- A subtree split would keep the provider's history, but it can't carry the fixtures, which
  live outside the subdirectory; the export would need an extra commit on top anyway, and
  then the split isn't reproducible. The history stays readable here, and each snapshot names
  its source commit.

Everything the external repository needs lives in `terraform-provider-mci/` here, so the export
is a copy:

| File | Purpose |
| --- | --- |
| `.goreleaser.yml` | HashiCorp's template: the platforms, zip names, checksums, GPG signing, `-X main.version`. |
| `terraform-registry-manifest.json` | `{"version": 1, "metadata": {"protocol_versions": ["6.0"]}}` |
| `.github/workflows/release.yml` | On a `v*` tag: GoReleaser with the GPG key from repository secrets. Inert in this repository, which has no Actions. |
| `.github/workflows/test.yml` | `go test ./...` on pushes to the external repository, so a snapshot that doesn't build is visible there. |
| `LICENSE-MIT`, `LICENSE-APACHE` | MIT OR Apache-2.0 (D278). |
| `docs/`, `templates/`, `examples/` | Generated and source docs (§4). |
| `README.md` | Rewritten for users: install, configuration, link back to this repository for issues. |

**Fixtures:** the client test reads them from `internal/client/testdata/api` when that exists
and from `../../../crates/metor-ci-types/tests/fixtures/api` otherwise. The export copies the
fixtures into `testdata/`, and the same test runs in both places. `testdata/` stays out of this
repository (`.gitignore`), so there's one copy of the fixtures here.

## 2. Release flow

```
tag terraform-provider-mci/v0.2.0 here
  → GitHub push webhook → `github` spec → pipeline.py
  → `build` passes → `provider-publish` job on the deployer
      export snapshot → push to metor-io/terraform-provider-mci main → tag v0.2.0 there
  → the external repository's release workflow: GoReleaser, GPG-signed GitHub release
  → the registry's webhook ingests it
```

- **Tags here are namespaced** (`terraform-provider-mci/vX.Y.Z`), so provider releases don't
  collide with tags for the server or anything else. The export strips the prefix.
- **The webhook's `when`** (`example/k8s/github/terraform/webhook_when.star`) accepts
  `refs/heads/*` today. It gains `refs/tags/terraform-provider-mci/v*`; CI applies that change
  through Terraform like any other (plan 12 §6 still holds: only pushes to this repository run).
- **`pipeline.py`** adds `provider-publish` only when `GITHUB_REF` is such a tag, after `build`,
  so only a commit whose suite passes is released. The tag must be on `main`; the job checks
  with `git merge-base --is-ancestor` against a fetched `origin/main` and fails otherwise.
- **Syncing without releasing:** pushes to `main` that touch `terraform-provider-mci/` export
  too, without a tag, so the external repository's `main` tracks this one between releases.
  This is optional (§10).
- **Re-running a release** for a tag that already exists in the external repository is a no-op
  that says so; GoReleaser won't overwrite a published release, and the registry never
  re-reads one.

**Credentials.** The deployer already holds the cluster's rights and the admin token (plan 12,
`example/k8s/github/README.md`), so it also gets the push credential:

- a **deploy key** with write access to `metor-io/terraform-provider-mci` alone, in
  `secrets/provider-deploy-key`, mounted as a file (not env), written by `setup.sh` from
  `PROVIDER_DEPLOY_KEY=path`.
- The **GPG private key never enters the cluster.** It's a GitHub Actions secret of the
  external repository (`GPG_PRIVATE_KEY`, `PASSPHRASE`), which the release workflow imports.
  The deploy key can push a tag that triggers signing, but can't read the key.

## 3. Versions and compatibility

- **The provider has its own semver**, independent of the server's (`0.1.0` today). It starts
  at `v0.1.0`; while it's 0.x, a minor release may break configs, and the changelog says so.
- **Server compatibility is checked, not assumed.** `Configure` reads `/api/v1/info` and fails
  with a clear error when `api_version` isn't one the provider supports (today exactly `1`).
  The registry README states the supported range.
- **`CHANGELOG.md`** in `terraform-provider-mci/`, a section per version; GoReleaser uses that
  section as the release notes.
- **Version `0.0.0` is unusable** (terraform never selects it), which `tf.sh` already avoids;
  tags start at `v0.1.0`.

## 4. Docs and the provider's own CI

- `tfplugindocs generate` writes `docs/` from the schema descriptions plus `templates/` and
  `examples/` (one `examples/resources/mci_*/resource.tf` each, and `examples/provider/`). The
  descriptions are mostly written already; the gaps are attributes with none.
- **A `provider` job in `pipeline.py`**, on a `nix` runner: `go vet ./...`, `go test ./...`,
  and `tfplugindocs generate` followed by `git diff --exit-code`, so stale docs fail CI here
  rather than at release. Today nothing in this repository's CI builds or tests the provider
  except the `terraform` job, as a side effect.
- Go and `tfplugindocs` come from nixpkgs through `nix shell`, like `tf.sh`. Adding them to the
  dev shell instead is a small §10 question.

## 5. This repository's own use

Unchanged at first: `tf.sh` keeps building the provider from the checkout, so a change to the
provider and to `example/k8s/github/terraform/` lands in one commit and is planned together.
The examples in `terraform-provider-mci/examples/` and the README switch to a registry
`required_providers` block with `version = "~> 0.1"`, which is what outside users copy.

## 6. Steps that need a person

Things neither CI nor I can do, in order:

1. Create `metor-io/terraform-provider-mci`, public, empty, with `main` as default branch.
2. Add a deploy key with write access, and give its private half to `setup.sh`.
3. Generate the signing key (`gpg --full-generate-key`, RSA 4096, a dedicated identity such as
   `metor-ci provider releases`), add the armored private key and passphrase as the external
   repository's Actions secrets, and keep an offline backup. Losing it means a new key, which
   the registry accepts, but every user's lock file then shows a new signer.
4. After the first release exists: sign in to registry.terraform.io as a `metor-io` admin, add
   the public key to the namespace, and publish the repository.
5. Optionally, open the `opentofu/registry` pull request with the same key.

## 7. Error codes

None. The provider is Go and reports Terraform diagnostics; the `api_version` check is one
diagnostic with a clear summary. Server and CLI codes don't change.

## 8. Tests

- `go test ./...` here and in the external repository (fixtures via `testdata/`).
- The export script has a dry-run mode that builds the snapshot in a temporary directory and
  runs `go test ./...` and `goreleaser check` there. The `provider` job runs it on every push,
  so a release can't be the first time the export is exercised.
- After the first release: a scratch config with `source = "metor-io/mci"`, `version =
  "0.1.0"`, run `terraform init` with no `TF_CLI_CONFIG_FILE`, and plan against a dev server.

## 9. Milestones

1. **Releasable directory.** Fixture fallback, `.goreleaser.yml`, manifest, workflows,
   license files, `CHANGELOG.md`, the `api_version` check, docs and examples, the `provider` job,
   and the export script with its dry run. All in this repository; nothing external yet.
2. **External repository and keys.** §6 steps 1–3, then a first export by hand from a
   workstation to check the snapshot builds and its Actions run.
3. **Automated release.** The webhook's tag filter, `provider-publish`, the deploy key on the
   deployer, and (if chosen) sync on `main`.
4. **v0.1.0.** Tag it here, watch it through, register on the registry (§6 step 4), and verify
   with the scratch config.
5. **OpenTofu** (optional), once write-only attributes are in a released OpenTofu that nixpkgs
   ships, so `tf.sh` could use either.

## 10. Decisions

Decided: where the code lives (D275), the name `mci` (D276), signing in the external
repository's GitHub Actions (D277), and the license (D278). Still open:

| # | Question | Recommendation | Alternatives |
| --- | --- | --- | --- |
| 1 | Release trigger | **A namespaced tag here** (`terraform-provider-mci/vX.Y.Z`) | A tag pushed directly to the external repository after a manual export |
| 2 | Sync `main` between releases | **Yes**, on pushes to `main` that touch the provider | Export only at release time |
| 3 | Compatibility rule | **Exact `api_version` match** in `Configure`, one supported version per release | A minimum version only; or no check |
| 4 | OpenTofu registry | **Later**, milestone 5 | Together with the Terraform registry |
| 5 | Go tooling | **`nix shell`** per job, as `tf.sh` does | Add Go and `tfplugindocs` to the flake's dev shell |

## Implementation notes

### Milestone 1: a releasable directory

Built as planned, all in `terraform-provider-mci/`:

- **`Configure` checks the API version** (§10 question 3, taken as recommended): it calls
  `GET /api/v1/info` and refuses any `api_version` but `APIVersion` (1), which also surfaces a bad
  token or endpoint before any resource is touched. `TestConfigureRejectsOtherAPIVersions`
  covers it; the webhook test's fake server answers `/info`.
- **Fixtures:** `fixtureDir()` in the client test prefers `testdata/api` and falls back to the
  monorepo's copy. `internal/client/testdata/` is git-ignored here.
- **Release files:** `.goreleaser.yml` (HashiCorp's layout: zips, `SHA256SUMS`, its GPG
  signature, the manifest as `..._manifest.json`), `terraform-registry-manifest.json`,
  `.github/workflows/release.yml` and `test.yml`, `LICENSE-MIT` and `LICENSE-APACHE` (D278),
  `CHANGELOG.md` with a `## 0.1.0` section.
- **Docs:** `docs/` from `tfplugindocs` 0.24, with an example per resource and data source under
  `examples/` (and an `import.sh` per resource) in its layout; the old `examples/main.tf` is gone.
  Every attribute now has a description; 53 had none.
- **`export.sh DIR`** writes the snapshot; `export.sh --check` writes one to a temporary
  directory and runs `go vet`, `go test`, `goreleaser check` and a one-platform
  `goreleaser build --snapshot` there. Outside the monorepo the client tests can only find the
  fixtures in `testdata/`, so this checks the export as well as the build.
- **The `provider` job** in `.ci/pipeline.py`, on a `nix` runner: vet, test, regenerate the docs
  and fail if `docs/` changed, then `export.sh --check`. Tools come from `nix shell` per task
  (§10 question 5, as recommended).

Small choices and deviations:

- **`release.github` names `metor-io/terraform-provider-mci`** in `.goreleaser.yml`; GoReleaser
  otherwise reads it from a git remote, which the dry run's throwaway repository doesn't have.
- **windows/arm is excluded** from the release targets: Go has dropped it and GoReleaser marks it
  broken.
- **Release notes come from `CHANGELOG.md`**: the workflow extracts the tag's `## X.Y.Z` section
  and fails without one; GoReleaser's own changelog is off.
- **The MIT notice names "The metor-ci contributors"** as copyright holder.
- **Example Starlark** (`examples/resources/mci_job_spec/resource.tf`) was checked against the
  live server's `POST /job_specs/check`, which evaluates without saving.

### Milestone 2: external repository and keys

- `metor-io/terraform-provider-mci` was created private; it must be public before registering
  (milestone 4). The signing key is RSA 4096, "metor publish key", fingerprint
  `B5F050CAE3D92A2916297E5789CC76E7B51814E8`, in the repository's `GPG_PRIVATE_KEY` and
  `PASSPHRASE` Actions secrets.
- The first export (`cb32dd1`) failed its tests: the snapshot carried this directory's
  `.gitignore`, which ignores `internal/client/testdata/`, so the fixtures weren't committed.
  `export.sh` now drops that line from the snapshot's `.gitignore`, and `--check` commits first,
  runs `git clean -xdf`, then tests, so it tests what a clone of the published repository has.

### Milestone 3: automated release

Built with §10 questions 1 and 2 as recommended: namespaced tags here, and `main` synced between
releases.

- **Webhook:** `webhook_when.star` also accepts `refs/tags/terraform-provider-mci/v*`.
  `webhook_args.star` passes `head_commit.id` as the sha for tags, since `after` is the tag object
  for an annotated tag and the checkout, the reporter and image tags all want the commit.
- **`provider-publish`** in `.ci/pipeline.py`, on the deployer, after `build` and `provider`,
  created only for `refs/heads/main` and provider tags. It clones the external repository over
  SSH with GitHub's ed25519 host key pinned, exports into it, and:
  - on `main`, commits `Sync from metor-io/ci@<sha>` if the tree changed and pushes `main`;
  - on a tag, checks the commit is on `main` (a treeless `--unshallow` fetch, then
    `merge-base --is-ancestor`) and that `CHANGELOG.md` has the version's section, commits the
    snapshot on top of the external `main` if it differs, and pushes only the tag `vX.Y.Z`. Not
    pushing `main` means tagging an older commit never rewinds it; when the tag is on the latest
    `main`, the `main` sync has already made the same tree and the tag lands on that commit. An
    existing tag is a no-op that says so.
  - Commits are by `metor-ci <metor-ci@users.noreply.github.com>`.
- **Deploy key:** `secrets/provider-deploy-key`, the Secret `metor-ci-provider-deploy-key`,
  mounted read-only at `/etc/metor-ci-provider/deploy-key` with `PROVIDER_DEPLOY_KEY` naming it.
  The job copies it to its work dir with mode 600 before ssh reads it. `setup.sh` copies it from
  `PROVIDER_DEPLOY_KEY=path` when given and otherwise leaves an empty file, since kustomize needs
  one; an empty key skips publishing.
- **Sync on every `main` push**, not only those touching `terraform-provider-mci/`: the shallow
  checkout can't diff against the previous push, and an unchanged snapshot is already a no-op.

### Milestone 4: v0.1.0

- Tagged `terraform-provider-mci/v0.1.0` (annotated) on `306a623`. Its first pipeline failed on
  the timing-sensitive `db_e2e_child_job_via_cli`; a manual re-run passed, and
  `provider-publish` pushed `v0.1.0` to `f60bcba`, the snapshot `main` already had. That push
  was the deploy key's first write.
- The release workflow published 16 assets; the `SHA256SUMS` signature verifies against
  `B5F050CA…B51814E8`. Registered on registry.terraform.io as `metor-io/mci`. A scratch config
  with `source = "metor-io/mci"`, `version = "~> 0.1"` installs it ("self-signed, key ID
  89CC76E7B51814E8", as for any community provider).
- The registry's UI showed "No provider versions found" right after publishing, while its API
  already listed 0.1.0.

### After v0.1.0: the CLI's contexts

The provider falls back to the metor-ci CLI's config for whatever the provider block and the
environment leave unset (`internal/cliconfig`), so `provider "mci" {}` works after
`metor-ci auth login`:

- **Same choices as the CLI** (D195): the file is `config_path`, `METOR_CI_CONFIG`, or
  `$XDG_CONFIG_HOME/metor-ci/config.toml` when it exists; the context is `context` or
  `METOR_CI_CONTEXT` (which must exist and match `endpoint` if given), else the one whose
  `api_url` is `endpoint`, else `[cli] context`. It supplies `api_url`, `token` or `token_path`,
  `project`, and `ca_cert_pem` or `ca_cert`. `ca_cert` also gained the CLI's `METOR_CI_CA_CERT`.
- **Read only when needed:** when `context` is set, or the endpoint or token is still missing.
  The `terraform` job passes both, so the deployer's environment never makes it read a file.
- **Lenient parsing:** only those keys are decoded and the rest ignored, unlike the CLI's
  `deny_unknown_fields`, so a newer CLI's file doesn't break an older provider. Settings from
  before contexts (D198) aren't read; any CLI command migrates them.
- TOML through `github.com/BurntSushi/toml`.

### After v0.1.0: a release button

Releasing no longer needs a tag typed by hand (the user chose a button over releasing on every
merge):

- **`.ci/provider-publish.sh`** holds what the `provider-publish` job's inline script did, as
  `sync` and `release VERSION`, so the pipeline and the button share it.
- **`sync`** (pushes to `main`) then reads the newest `## X.Y.Z` heading in `CHANGELOG.md`
  (`## Unreleased` doesn't count) and, when the external repository has no `vX.Y.Z` tag, adds a
  **Release provider vX.Y.Z** action to its job with `metor-ci action add`, like the `images`
  job's Deploy.
- **`.ci/provider-release.star`**, the action: a `provider-release` job on the deployer that
  checks out the commit and runs `provider-publish.sh release VERSION`. Its env is `RELEASE_*`,
  not `GITHUB_*`, so the reporter doesn't post it as the commit's status.
- The `terraform-provider-mci/v*` tag still works and runs the same `release`.
- The script turns off commit and tag signing for its own commits, so a local
  `tag.gpgSign = true` doesn't make it stop for a message; `--unshallow` only applies to a
  shallow checkout; `PROVIDER_REMOTE` overrides the remote, to try it against a local copy.
