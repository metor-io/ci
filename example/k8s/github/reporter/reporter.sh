#!/usr/bin/env bash
# Posts metor-ci job states to GitHub as commit statuses (plan 12 §5).
#
# Watches every job. A job is reported if its first task has GITHUB_REPOSITORY and GITHUB_SHA
# in its env_vars, which .ci/metor_ci.py adds to every job it creates. The status context is
# `metor-ci/<job name>`. A root job (one without a parent) is also posted as `metor-ci`: a
# parent settles only once its children have, failing if any of them failed (D117), so that
# one context is the push's whole result, even for jobs that were skipped or never created.
# It is the one to require in branch protection. A state is posted when it changes. On start it reposts the watch
# snapshot (active jobs) and then every job updated in the last day, so results that landed
# while it was down still reach GitHub. Repeats are harmless: GitHub keeps the latest per
# context.
#
# Environment: METOR_CI_API_URL and METOR_CI_TOKEN (a `user` token) for metor-ci, and
# GITHUB_TOKEN (Commit statuses: write). Without GITHUB_TOKEN it only logs what it would post.
# With GUI_URL (the GUI's origin, such as https://ci.metor.io), each status links to its job.
set -euo pipefail

github_api=${GITHUB_API_URL:-https://api.github.com}
gui_url=${GUI_URL:-}
declare -A posted # "job id context" -> the last "state description" posted

# Reduces a job object to tab-separated lines of id, repo, sha, context, state and
# description: one per context it is posted under. Jobs that aren't reportable produce nothing.
summarize='
  . as $j
  | ($j.tasks[0].env_vars // {}) as $env
  | select($env.GITHUB_REPOSITORY and $env.GITHUB_SHA)
  | [$j.tasks[] | select(.state.state == "failed") | .id] as $failed
  | ($j.state.state) as $s
  | (if $s == "succeeded" then ["success", "passed"]
     elif $s == "failed" and $j.state.reason.kind == "task_failed"
       then ["failure", "failed: \($failed | join(", "))"]
     elif $s == "failed" and $j.state.reason.kind == "child_failed"
       then ["failure", "a child job failed"]
     elif $s == "failed" then ["error", "\($j.state.reason.kind | gsub("_"; " "))"]
     elif $s == "cancelled" or $s == "skipped" then ["error", $s]
     else ["pending", $s]
     end) as [$state, $desc]
  | ("metor-ci/\($j.name)", if $j.parent == null then "metor-ci" else empty end) as $context
  | [$j.id, $env.GITHUB_REPOSITORY, $env.GITHUB_SHA, $context, $state,
     "#\($j.id) \($desc)"[:140]]
  | @tsv'

post() {
    local id=$1 repo=$2 sha=$3 context=$4 state=$5 desc=$6
    local key="$id $context"
    [ "${posted[$key]:-}" = "$state $desc" ] && return
    posted[$key]="$state $desc"
    # Terminal jobs never change again, so forget them.
    [ "$state" = pending ] || unset "posted[$key]"
    echo "$repo@${sha:0:7} $context: $state ($desc)"
    [ -n "${GITHUB_TOKEN:-}" ] || return 0
    jq -n --arg state "$state" --arg context "$context" --arg desc "$desc" \
        --arg url "${gui_url:+${gui_url%/}/jobs/$id}" \
        '{state: $state, context: $context, description: $desc}
         + if $url == "" then {} else {target_url: $url} end' |
        curl -fsS -o /dev/null -X POST \
            -H "Authorization: Bearer $GITHUB_TOKEN" \
            -H "Accept: application/vnd.github+json" \
            -H "X-GitHub-Api-Version: 2022-11-28" \
            "$github_api/repos/$repo/statuses/$sha" --data @- ||
        echo "posting to $repo@$sha failed" >&2
}

[ -n "${GITHUB_TOKEN:-}" ] || echo "GITHUB_TOKEN is not set: logging statuses without posting them" >&2

# Posts jobs updated in the last day, oldest first, so the newest run of a context wins.
sweep() {
    metor-ci -o json job list --limit 200 |
        jq -r "reverse[]
          | select((.updated_at | sub(\"\\\\.[0-9]+\"; \"\") | fromdateiso8601) > now - 86400)
          | $summarize" |
        while IFS=$'\t' read -r id repo sha context state desc; do
            post "$id" "$repo" "$sha" "$context" "$state" "$desc"
        done
}

# `job watch` covers active jobs and delivers each one's move to a terminal state (D26). The
# sweep runs once the snapshot is in: the watch is subscribed by then, so a job that finishes
# afterwards arrives as an event and nothing falls between the two.
metor-ci -o json job watch |
    jq --unbuffered -r "if .op == \"snapshot\" then (.objects[] | $summarize), \"sweep\"
      elif .object then .object | $summarize else empty end" |
    while IFS=$'\t' read -r id repo sha context state desc; do
        if [ "$id" = sweep ]; then
            sweep
        else
            post "$id" "$repo" "$sha" "$context" "$state" "$desc"
        fi
    done
