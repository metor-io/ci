resource "mci_project" "ci" {
  name        = "ci"
  description = "Builds for example/app"

  metadata_json = jsonencode({
    "git.repo" = "https://github.com/example/app"
  })

  # The `sub` claim of ID tokens issued to this project's jobs.
  id_token_sub = ["project", "spec", "run_args.ref"]
}
