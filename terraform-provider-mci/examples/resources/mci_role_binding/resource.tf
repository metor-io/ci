# Everyone in a GitHub team is an admin.
resource "mci_role_binding" "core_admins" {
  name        = "core-admins"
  provider_id = mci_identity_provider.github.id
  subject     = { group = { id = "example/core" } }
  grant       = { role = "admin" }
}

# One GitHub user by login, which the server resolves to their numeric id.
resource "mci_role_binding" "octocat" {
  name        = "octocat"
  provider_id = mci_identity_provider.github.id
  subject     = { user = { login = "octocat" } }
  grant       = { role = "user" }
}
