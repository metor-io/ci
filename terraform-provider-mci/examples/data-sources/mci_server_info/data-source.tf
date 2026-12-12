data "mci_server_info" "this" {}

output "public_url" {
  value = data.mci_server_info.this.public_url
}
