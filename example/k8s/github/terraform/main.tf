provider "mci" {
  endpoint        = var.endpoint
  token           = var.token
  default_project = var.project
}

data "mci_server_info" "this" {}

# The `github` spec (plan 14): fetches the pushed commit and submits its .ci/main.toml.
resource "mci_job_spec" "github" {
  project     = var.project
  name        = "github"
  description = "Runs CI for pushes to metor-io/ci"
  program     = file("${path.module}/github.star")
}

# The `github` webhook (plans 12 §3 and 14 §4): verifies GitHub's HMAC-SHA256 signature,
# filters to branch pushes and provider release tags of metor-io/ci, and runs the `github` spec.
resource "mci_webhook" "github" {
  project     = var.project
  name        = "github"
  spec_id     = mci_job_spec.github.id
  body_format = "json"

  verify = {
    github = {}
  }

  when = trimspace(file("${path.module}/webhook_when.star"))
  args = trimspace(file("${path.module}/webhook_args.star"))

  secret_wo         = var.github_webhook_secret
  secret_wo_version = var.github_webhook_secret_version
}

# Optional GitHub OAuth sign-in provider (plan 10). Enabled when `github_oauth_client_id` is set.
resource "mci_identity_provider" "github" {
  count = var.github_oauth_client_id != null ? 1 : 0

  name         = "github"
  display_name = var.github_oauth_display_name
  client_id    = var.github_oauth_client_id
  enabled      = true

  github = {}

  secret_wo         = var.github_oauth_client_secret
  secret_wo_version = var.github_oauth_client_secret_version
}

# Grant admin access to a GitHub org or org/team slug when configured.
resource "mci_role_binding" "github_admin_group" {
  count = var.github_oauth_client_id != null && var.github_admin_group != null ? 1 : 0

  name        = "github-admin-group"
  provider_id = mci_identity_provider.github[0].id
  description = "GitHub admins (${var.github_admin_group})"

  subject = {
    group = {
      id = var.github_admin_group
    }
  }

  grant = {
    role = "admin"
  }
}

# Grant admin access to individual GitHub logins (server resolves login -> numeric user id).
resource "mci_role_binding" "github_admin_users" {
  for_each = var.github_oauth_client_id != null ? toset(var.github_admin_logins) : toset([])

  name        = "github-admin-${each.value}"
  provider_id = mci_identity_provider.github[0].id
  description = "GitHub admin (@${each.value})"

  subject = {
    user = {
      login = each.value
    }
  }

  grant = {
    role = "admin"
  }
}

# Grant admin access by verified email address, keyed by binding name.
resource "mci_role_binding" "github_admin_emails" {
  for_each = var.github_oauth_client_id != null ? var.github_admin_emails : {}

  name        = each.key
  provider_id = mci_identity_provider.github[0].id

  subject = {
    email = {
      email = each.value
    }
  }

  grant = {
    role = "admin"
  }
}
