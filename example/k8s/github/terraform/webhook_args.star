# Arguments passed to github.star's main(...) from the GitHub push payload.
{'repository': body.repository.full_name, 'sha': body.after, 'ref': body.ref}
