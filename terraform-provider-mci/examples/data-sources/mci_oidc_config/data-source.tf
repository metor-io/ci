# The issuer and keys a cloud provider needs to trust metor-ci job ID tokens.
data "mci_oidc_config" "this" {}

output "issuer" {
  value = data.mci_oidc_config.this.issuer
}
