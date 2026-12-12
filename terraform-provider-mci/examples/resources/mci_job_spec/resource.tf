# A Starlark program whose main(...) returns the job to create. Each parameter's default declares
# one of the spec's inputs.
resource "mci_job_spec" "build" {
  name        = "build"
  description = "Builds a commit"

  program = <<-STAR
    def main(sha = string(None, pattern = "[0-9a-f]{40}", description = "the commit to build")):
        return job(
            "build",
            [task("build", ["make"], env = {"SHA": sha})],
        )
  STAR
}
