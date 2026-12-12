# Terraform provider for metor-ci

Manages a [metor-ci](https://github.com/metor-io/ci) server's configuration: projects, queues,
job specs, webhooks, identity providers and role bindings. It needs Terraform 1.11 or newer,
because webhook and identity provider secrets are write-only attributes, sent to the server and
never stored in state.

```hcl
terraform {
  required_providers {
    mci = {
      source  = "metor-io/mci"
      version = "~> 0.1"
    }
  }
}

provider "mci" {
  endpoint = "https://ci.example.com" # or METOR_CI_API_URL
  # token from METOR_CI_TOKEN; identity providers and role bindings need an admin token
}

resource "mci_job_spec" "build" {
  name    = "build"
  program = file("${path.module}/build.star")
}
```

Each resource and data source is documented in [`docs/`](docs/), which the registry shows, with
examples from [`examples/`](examples/).

## Compatibility

A release speaks one metor-ci API version, and refuses a server that reports another when it
configures (`GET /api/v1/info`). [`CHANGELOG.md`](CHANGELOG.md) says which version each release
is for.

## Where it's developed

The provider lives in [metor-io/ci](https://github.com/metor-io/ci), in `terraform-provider-mci/`,
next to the server API it calls. `metor-io/terraform-provider-mci` is a generated copy that exists
for the Terraform registry: send issues and changes to metor-io/ci.

## Working on it

From `terraform-provider-mci/` in metor-io/ci:

```sh
CGO_ENABLED=0 go test ./...                 # client tests decode the server's wire fixtures
tfplugindocs generate --provider-name mci   # after changing a schema or an example
./export.sh --check                         # build and test the published snapshot
```

The client tests read the server's golden wire fixtures from
`crates/metor-ci-types/tests/fixtures/api`, or from `internal/client/testdata/api` in the
published copy, which `export.sh` fills. CI runs all three (the `provider` job in
`.ci/pipeline.py`).

To try a local build, `example/k8s/github/terraform/tf.sh` shows how: it builds the provider into
a filesystem mirror and points Terraform's CLI config at it, so `terraform init` installs it like
a registry release. Releases are cut from metor-io/ci with a `terraform-provider-mci/vX.Y.Z` tag
(plan 25).
