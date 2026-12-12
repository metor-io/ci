terraform {
  required_providers {
    mci = {
      source  = "metor-io/mci"
      version = "~> 0.1"
    }
  }
}

# The endpoint and token can also come from METOR_CI_API_URL and METOR_CI_TOKEN. Managing
# identity providers and role bindings needs an admin token.
provider "mci" {
  endpoint        = "https://ci.example.com"
  default_project = "default"
}
