variable "endpoint" {
  type        = string
  default     = null
  description = "metor-ci API base URL (e.g. http://127.0.0.1 or https://ci.metor.io). Defaults to METOR_CI_API_URL."
}

variable "token" {
  type        = string
  default     = null
  sensitive   = true
  description = "Admin Biscuit token. Defaults to METOR_CI_TOKEN."
}

variable "project" {
  type        = string
  default     = "default"
  description = "metor-ci project hosting the github spec and webhook."
}

variable "github_webhook_secret" {
  type        = string
  default     = null
  ephemeral   = true
  description = "Shared secret configured in GitHub repository webhook settings. Write-only; never written to Terraform state."
}

variable "github_webhook_secret_version" {
  type        = number
  default     = null
  description = "Set to 1 (and increment to rotate) when providing `github_webhook_secret`."
}

variable "github_oauth_client_id" {
  type        = string
  default     = null
  description = "GitHub OAuth app client ID. Set to enable the `github` identity provider."
}

variable "github_oauth_client_secret" {
  type        = string
  default     = null
  ephemeral   = true
  description = "GitHub OAuth app client secret. Write-only; never written to Terraform state."
}

variable "github_oauth_client_secret_version" {
  type        = number
  default     = null
  description = "Set to 1 (and increment to rotate) when providing `github_oauth_client_secret`."
}

variable "github_admin_group" {
  type        = string
  default     = null
  description = "Optional GitHub org or org/team slug granted the admin role (e.g. `metor-io/core`)."
}

variable "github_admin_logins" {
  type        = list(string)
  default     = []
  description = "Optional list of GitHub usernames granted the admin role."
}
