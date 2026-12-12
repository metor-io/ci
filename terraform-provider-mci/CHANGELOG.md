# Changelog

Each release's section becomes its GitHub release notes (`.github/workflows/release.yml`), so
the heading is the bare version.

## Unreleased

- The provider falls back to the metor-ci CLI's context for its endpoint, token, default
  project and CAs, so it works with nothing configured after `metor-ci auth login`. New
  attributes `context` and `config_path` choose the context and the file, as the CLI's
  `--context` and `$METOR_CI_CONFIG` do. `ca_cert` also defaults to `METOR_CI_CA_CERT`.

## 0.1.0

First release, for metor-ci API version 1.

- Resources: `mci_project`, `mci_queue`, `mci_job_spec`, `mci_webhook`,
  `mci_identity_provider`, `mci_role_binding`. Webhook and identity provider secrets are
  write-only attributes (Terraform 1.11 or newer).
- Data sources: `mci_server_info`, `mci_oidc_config`, `mci_project`.
- The provider checks the server's API version when it configures, and refuses another.
