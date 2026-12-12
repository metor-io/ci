# Arguments passed to github.star's main(...) from the GitHub push payload. For a tag, `after` is
# the tag object when the tag is annotated; head_commit is the commit it points to.
{'repository': body.repository.full_name, 'ref': body.ref,
 'sha': body.head_commit.id if body.ref.startswith('refs/tags/') else body.after}
