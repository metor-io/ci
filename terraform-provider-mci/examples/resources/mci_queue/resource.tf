# At most one job at a time from this queue, for a single hardware bench.
resource "mci_queue" "bench" {
  project     = "default"
  name        = "hw-bench-1"
  concurrency = 1
}
