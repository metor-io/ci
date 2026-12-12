terraform {
  required_version = ">= 1.11"

  required_providers {
    mci = {
      source = "registry.terraform.io/metor-io/mci"
    }
  }

  # State lives in the cluster, in a Secret of its own namespace (state.yaml). Point the
  # backend at the cluster with KUBE_CONFIG_PATH from a workstation, or KUBE_IN_CLUSTER_CONFIG=true
  # from the deployer, which is how CI applies it (.ci/pipeline.py). It locks with a Lease.
  backend "kubernetes" {
    namespace     = "metor-ci-terraform"
    secret_suffix = "github"
  }
}
