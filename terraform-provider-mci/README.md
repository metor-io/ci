# terraform-provider-mci

Go Terraform/OpenTofu provider prototype for `metor-ci` (Protocol v6 via `terraform-plugin-framework`).

## Resources & Data Sources

- **Resources**: `mci_project`, `mci_queue`, `mci_job_spec`, `mci_webhook`, `mci_identity_provider`, `mci_role_binding`
- **Data sources**: `mci_server_info`, `mci_oidc_config`, `mci_project`

## Build & Test

```sh
cd terraform-provider-mci
go test ./...
go build -o terraform-provider-mci .
```

`internal/client/client_test.go` verifies JSON decoding directly against `../crates/metor-ci-types/tests/fixtures/api/`.

## Local Testing with `dev_overrides`

Point Terraform/OpenTofu at the local binary in `~/.terraformrc`:

```hcl
provider_installation {
  dev_overrides {
    "metor-io/mci" = "/path/to/metor/ci/terraform-provider-mci"
  }
  direct {}
}
```

Then run against a local `metor-ci serve` instance:

```sh
export METOR_CI_API_URL="http://127.0.0.1:8420"
export METOR_CI_TOKEN="$(cat ../example/keys/admin.token)"
cd examples
terraform plan
```
