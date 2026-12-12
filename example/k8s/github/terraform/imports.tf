# Adopts objects a server already has from the CLI-driven setup, so the first apply updates them
# in place instead of failing to create duplicates. Set `import_existing = true` for that apply.
# Without the secret variables, the imported webhook and identity provider keep the secrets the
# server already holds.

import {
  for_each = var.import_existing ? toset(["github"]) : toset([])
  to       = mci_job_spec.github
  id       = "${var.project}/github"
}

import {
  for_each = var.import_existing ? toset(["github"]) : toset([])
  to       = mci_webhook.github
  id       = "${var.project}/github"
}

import {
  for_each = var.import_existing && var.github_oauth_client_id != null ? toset(["github"]) : toset([])
  to       = mci_identity_provider.github[0]
  id       = "github"
}

import {
  for_each = var.import_existing && var.github_oauth_client_id != null ? var.github_admin_emails : {}
  to       = mci_role_binding.github_admin_emails[each.key]
  id       = each.key
}
