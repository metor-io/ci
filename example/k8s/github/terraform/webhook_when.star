# Pushes to branches of metor-io/ci, and provider release tags (plan 25). The GitHub hook
# subscribes to push events alone; this also skips anything else (a pull_request event, a ping,
# another repository using the same URL and secret), so code from forks never runs (plan 12 §6).
headers['x-github-event'] == 'push' \
  and body.repository.full_name == 'metor-io/ci' \
  and not getattr(body, 'deleted', False) \
  and (body.ref.startswith('refs/heads/') \
       or body.ref.startswith('refs/tags/terraform-provider-mci/v'))
