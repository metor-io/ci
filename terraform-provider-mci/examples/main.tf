terraform {
  required_providers {
    mci = {
      source = "registry.terraform.io/metor-io/mci"
    }
  }
}

provider "mci" {
  # Reads METOR_CI_API_URL and METOR_CI_TOKEN from the environment by default.
  default_project = "default"
}

data "mci_server_info" "this" {}

resource "mci_project" "ci" {
  name        = "ci"
  description = "metor-ci's own pipeline"
  metadata_json = jsonencode({
    "git.repo" = "https://github.com/metor-io/ci"
  })
  id_token_sub = ["project", "spec", "run_args.ref"]
}

resource "mci_queue" "bench" {
  project     = mci_project.ci.name
  name        = "hw-bench-1"
  concurrency = 1
}

resource "mci_job_spec" "github" {
  project     = mci_project.ci.name
  name        = "github"
  description = "Runs CI for pushes to metor-io/ci"
  program     = file("${path.module}/../../example/k8s/github/terraform/github.star")
}

resource "mci_webhook" "github" {
  project     = mci_project.ci.name
  name        = "github"
  spec_id     = mci_job_spec.github.id
  body_format = "json"

  verify = {
    github = {}
  }

  when = <<-STAR
    headers['x-github-event'] == 'push' \
      and body.repository.full_name == 'metor-io/ci' \
      and not getattr(body, 'deleted', False) \
      and body.ref.startswith('refs/heads/')
  STAR

  args = "{'repository': body.repository.full_name, 'sha': body.after, 'ref': body.ref}"

  secret_wo         = var.github_webhook_secret
  secret_wo_version = 1
}

resource "mci_identity_provider" "github" {
  name         = "github"
  display_name = "GitHub"
  client_id    = var.github_oauth_client_id
  github       = {}

  secret_wo         = var.github_oauth_client_secret
  secret_wo_version = 1
}

resource "mci_role_binding" "core_admins" {
  name        = "core-admins"
  provider_id = mci_identity_provider.github.id
  subject     = { group = { id = "metor-io/core" } }
  grant = {
    role = "admin"
  }
}

variable "github_webhook_secret" {
  type      = string
  ephemeral = true
}

variable "github_oauth_client_id" {
  type = string
}

variable "github_oauth_client_secret" {
  type      = string
  ephemeral = true
}

output "webhook_path" {
  value = mci_webhook.github.hook_path
}
