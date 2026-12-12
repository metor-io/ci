terraform {
  required_providers {
    mci = {
      source  = "metor-io/mci"
      version = "~> 0.1"
    }
  }
}

# Settings left out come from METOR_CI_API_URL, METOR_CI_TOKEN and METOR_CI_PROJECT, then from
# the metor-ci CLI's current context (`metor-ci auth login`). Managing identity providers and
# role bindings needs an admin token.
provider "mci" {
  endpoint        = "https://ci.example.com"
  default_project = "default"
}
