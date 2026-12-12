output "job_spec_id" {
  value       = mci_job_spec.github.id
  description = "Numeric ID of the `github` JobSpec."
}

output "job_spec_revision" {
  value       = mci_job_spec.github.revision
  description = "Current saved revision of `github.star`."
}

output "webhook_path" {
  value       = mci_webhook.github.hook_path
  description = "Relative delivery path for the GitHub webhook."
}

output "webhook_url" {
  value = (
    data.mci_server_info.this.public_url != null
    ? "${trimsuffix(data.mci_server_info.this.public_url, "/")}${mci_webhook.github.hook_path}"
    : null
  )
  description = "Full GitHub webhook Payload URL (when the server has `public_url` configured)."
}

output "github_oauth_callback_path" {
  value       = length(mci_identity_provider.github) > 0 ? mci_identity_provider.github[0].callback_path : null
  description = "Relative OAuth callback path for the GitHub identity provider."
}

output "github_oauth_callback_url" {
  value = (
    length(mci_identity_provider.github) > 0 && data.mci_server_info.this.public_url != null
    ? "${trimsuffix(data.mci_server_info.this.public_url, "/")}${mci_identity_provider.github[0].callback_path}"
    : null
  )
  description = "Full OAuth callback URL to register with the GitHub OAuth app."
}
