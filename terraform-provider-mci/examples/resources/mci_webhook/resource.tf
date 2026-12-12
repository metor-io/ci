variable "github_webhook_secret" {
  type      = string
  ephemeral = true
}

# Runs the `build` spec for each push to a branch, after checking GitHub's signature.
resource "mci_webhook" "github" {
  name        = "github"
  spec_id     = mci_job_spec.build.id
  body_format = "json"

  verify = {
    github = {}
  }

  when = "headers['x-github-event'] == 'push' and body.ref.startswith('refs/heads/')"
  args = "{'sha': body.after}"

  # Write-only: sent to the server, never stored in state. Increment the version to rotate it.
  secret_wo         = var.github_webhook_secret
  secret_wo_version = 1
}

output "github_payload_url" {
  value = "https://ci.example.com${mci_webhook.github.hook_path}"
}
