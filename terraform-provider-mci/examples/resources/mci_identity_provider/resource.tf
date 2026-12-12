variable "github_oauth_client_secret" {
  type      = string
  ephemeral = true
}

# Sign-in with a GitHub OAuth app, whose callback URL is
# https://ci.example.com/auth/github/callback (`callback_path`).
resource "mci_identity_provider" "github" {
  name         = "github"
  display_name = "GitHub"
  client_id    = "Ov23li..."
  github       = {}

  secret_wo         = var.github_oauth_client_secret
  secret_wo_version = 1
}

# Any OIDC issuer, here with groups from the token's `groups` claim.
resource "mci_identity_provider" "sso" {
  name         = "sso"
  display_name = "Company SSO"
  client_id    = "metor-ci"

  oidc = {
    issuer       = "https://sso.example.com"
    groups_claim = "groups"
  }
}
