# metor-ci error codes

<!-- Generated from metor_ci_types::codes::REGISTRY by `just gen-errors`. Do not edit. -->

## Create validation (1000–1099)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-1001 | `bad_task_key` | 422 | task keys match [a-z0-9_-]{1,64} |
| MCI-1002 | `duplicate_task_key` | 422 | each task key must be unique within the job |
| MCI-1003 | `unknown_task_dependency` | 422 | depends_on must name a task in the same job |
| MCI-1004 | `task_cycle` | 422 | task dependencies must form a DAG; remove one of the depends_on edges |
| MCI-1005 | `duplicate_dependency` | 422 | list each dependency once |
| MCI-1006 | `no_tasks` | 422 | a job needs at least one task |
| MCI-1007 | `empty_cmds` | 422 | a task needs at least one command |
| MCI-1008 | `too_many` | 422 | a list exceeds its limit (see message) |
| MCI-1009 | `too_long` | 422 | a string exceeds its length limit |
| MCI-1010 | `bad_name` | 422 | names match [a-z0-9][a-z0-9_.-]{0,62} and are not reserved (watch); job names are 1-256 printable chars |
| MCI-1011 | `numeric_name` | 422 | names may not be all digits; they would collide with ids |
| MCI-1012 | `bad_env_key` | 422 | env var names match [A-Za-z_][A-Za-z0-9_]* |
| MCI-1013 | `reserved_env_prefix` | 422 | METOR_CI_* variables are injected by the runner |
| MCI-1014 | `zero_timeout` | 422 | omit timeout_secs for no timeout |
| MCI-1015 | `selector_too_complex` | 422 | selectors allow depth <= 16, <= 256 nodes, and non-empty keys |
| MCI-1016 | `unsupported_field` | 422 | the field is reserved and not supported yet |
| MCI-1017 | `unknown_job_dependency` | 422 | depends_on must name existing jobs |
| MCI-1018 | `unknown_parent` | 422 | parent must name an existing job |
| MCI-1019 | `non_pending_initial_state` | 422 | create jobs and tasks as pending, or omit state |
| MCI-1020 | `too_many_metadata` | 422 | runner metadata allows <= 64 keys of <= 64 chars |
| MCI-1021 | `unknown_queue` | 422 | queue must name an existing queue by id or name |
| MCI-1022 | `queue_with_depends_on` | 422 | a job in a queue can't have depends_on; enqueue it from a task of the upstream job instead |
| MCI-1023 | `bad_concurrency` | 422 | concurrency is between 1 and 1024; pause the queue to stop it |
| MCI-1024 | `template_syntax` | 422 | a Starlark `when` or `args` expression doesn't parse; see the path |
| MCI-1025 | `webhook_parent` | 422 | webhook jobs are root jobs; remove `parent` from the template |
| MCI-1026 | `bad_header_name` | 422 | verify headers are 1-64 characters of [A-Za-z0-9-] |
| MCI-1027 | `bad_right` | 422 | rights take an operation, a resource and an optional name glob of [A-Za-z0-9._*?-]; jobs (except for answer) and access objects take no name |
| MCI-1028 | `bad_subject` | 422 | subjects name a user id, a verified email or a group id of 1-256 characters |
| MCI-1029 | `bad_provider` | 422 | check the provider's URLs (https, or http on localhost), tenant, client id and scopes |
| MCI-1030 | `depends_on_ancestor` | 422 | a job cannot depend on its parent or another ancestor, which waits for it; depend on a sibling instead |
| MCI-1031 | `spec_invalid` | 422 | the program must parse, define main(), and give every parameter of main an input default such as string("main") |
| MCI-1032 | `bad_args` | 422 | the arguments don't pass the spec's inputs; see details for each one |
| MCI-1033 | `bad_spec_output` | 422 | main must return job() values: each once, depending only on jobs it also returns or that already exist |
| MCI-1034 | `unknown_spec` | 422 | no spec by that name or id; create it with `metor-ci spec apply` |
| MCI-1035 | `bad_metadata` | 422 | metadata keys are 1-64 characters of [a-z0-9_.-]; at most 64 keys and 16 KiB per object |
| MCI-1036 | `cross_project` | 422 | references stay within one project: children, dependencies, queues and specs must be in the job's, run's or webhook's project |
| MCI-1037 | `bad_artifact` | 422 | artifact paths are relative with no `.` or `..` parts, digests are lowercase hex SHA-256, contexts are [a-z0-9_.-], and annotation bodies are at most 64 KiB |
| MCI-1038 | `bad_action` | 422 | actions need a label of 1-64 characters, a description of at most 1000, and a spec program that defines main |
| MCI-1039 | `bad_audience` | 422 | audiences are 1-256 printable characters with no spaces; omit it for the project's default |
| MCI-1040 | `bad_lifetime` | 422 | ID token lifetimes are from 60 seconds up to the server's max_lifetime_secs (3600 by default) |
| MCI-1041 | `bad_sub_template` | 422 | id_token_sub lists 1-16 distinct claim keys, such as project_id, spec_id, run_trigger or run_args.branch |
| MCI-1042 | `bad_gate` | 422 | a gate has no tasks, queue, runner_selector or allow_failure, its values are at most 64 KiB, and an optional gate is a root job |

## Update and transition validation (1100–1999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-1100 | `immutable_field` | 422 | only state and task states may change after creation |
| MCI-1101 | `illegal_transition` | 422 | this state change is not allowed; see the transition table |
| MCI-1102 | `server_only_transition` | 422 | this state is derived by the server |
| MCI-1103 | `wrong_cancel_form` | 422 | PUT cancelled for blocked/pending/waiting jobs, cancelling{runner_id} for claimed/running jobs |
| MCI-1104 | `owner_mismatch` | 422 | cancelling.runner_id must be the job's current runner |
| MCI-1105 | `dependency_not_satisfied` | 422 | start a task only after its dependencies succeed |
| MCI-1106 | `not_owner` | 403 | only the owning runner may do this |
| MCI-1107 | `role_not_allowed` | 403 | your token's role may not perform this change |
| MCI-1108 | `out_of_scope` | 403 | job tokens act only on their own job and its direct children |
| MCI-1109 | `queue_edit_not_allowed` | 403 | users may only remove queue entries; admins may also reorder them and change the config |
| MCI-1110 | `server_owned_field` | 422 | this field is maintained by the server; send it back unchanged |

## Auth (2000–2999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-2001 | `unauthenticated` | 401 | send Authorization: Bearer <token> |
| MCI-2002 | `token_expired` | 401 | mint a new token |
| MCI-2003 | `token_scope_invalid` | 401 | job tokens are only valid while their job is active |
| MCI-2004 | `forbidden` | 403 | your token does not grant this operation |
| MCI-2005 | `token_malformed` | – | the token is not a valid base64 biscuit |
| MCI-2006 | `key_file_invalid` | – | the key file could not be read or parsed |
| MCI-2007 | `mint_invalid` | – | check the role and runner name passed to mint |
| MCI-2008 | `key_exists` | – | a key already exists there; pass --force to overwrite |
| MCI-2009 | `webhook_signature_invalid` | 401 | the sender's signature or token doesn't match the webhook's secret |
| MCI-2010 | `webhook_secret_missing` | 401 | the webhook verifies deliveries but has no secret; set one with `metor-ci webhook secret set` |
| MCI-2011 | `delegation_invalid` | 401 | the session certificate is invalid, expired or for another key; run `metor-ci auth delegate` again |
| MCI-2012 | `grant_exceeds_delegation` | 401 | the session grants more than the server's certificate allows; raise --max-role on `auth delegate` or narrow the binding |
| MCI-2013 | `session_revoked` | 401 | your session was signed out or revoked; sign in again |
| MCI-2014 | `login_failed` | 401 | sign-in didn't complete; start again from the sign-in page |
| MCI-2015 | `login_no_access` | 403 | you signed in, but no role binding grants you anything; ask an admin to add one |
| MCI-2016 | `id_token_forbidden` | 403 | only a task of the job, with its own METOR_CI_TOKEN, can request the job's ID tokens |
| MCI-2017 | `oidc_key_invalid` | – | the ID token signing key must be an RSA private key (PKCS#8 PEM) of at least 2048 bits; make one with `metor-ci auth keygen --oidc` |

## API and server (3000–3089)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-3001 | `bad_request` | 400 | the request was malformed |
| MCI-3002 | `if_match_mismatch` | 400 | If-Match must equal the body version |
| MCI-3003 | `filter_not_watchable` | 400 | this filter is not supported on watch |
| MCI-3004 | `not_found` | 404 | no object with that id or name |
| MCI-3005 | `version_conflict` | 409 | the object changed; re-read it and retry |
| MCI-3006 | `already_exists` | 409 | an object with that name already exists |
| MCI-3007 | `job_not_terminal` | 409 | only finished jobs can be deleted; cancel it first |
| MCI-3008 | `job_has_dependents` | 409 | an unfinished job depends on this one |
| MCI-3009 | `runner_busy` | 409 | the runner owns active jobs |
| MCI-3010 | `log_seq_conflict` | 409 | that log seq was already written with different content |
| MCI-3011 | `log_seq_not_increasing` | 400 | log seqs must strictly increase per task |
| MCI-3012 | `task_terminal` | 409 | the task has finished; no more logs may be appended |
| MCI-3013 | `resync_required` | 410 | events were pruned; re-list and watch from the returned seq |
| MCI-3014 | `payload_too_large` | 413 | the request body is too large |
| MCI-3015 | `precondition_required` | 428 | PUT requires the current version in the body |
| MCI-3016 | `queue_busy` | 409 | remove the queue's entries and let its active jobs finish first |
| MCI-3017 | `webhook_render_failed` | 422 | `when`, `args` or the spec's program failed for this delivery; guard optional fields with `getattr` or `in` |
| MCI-3018 | `provider_in_use` | 409 | role bindings still reference this provider; delete them first |
| MCI-3019 | `provider_secret_missing` | 409 | the provider has no client secret; set one with `metor-ci identity-provider secret set` |
| MCI-3020 | `migration_failed` | – | check database connectivity and migration state |
| MCI-3021 | `bind_failed` | – | the listen address is in use or not permitted |
| MCI-3022 | `provider_unreachable` | 502 | the identity provider didn't answer as expected; check its URLs and try again |
| MCI-3023 | `spec_failed` | 422 | the spec's program raised an error; see the message for where |
| MCI-3024 | `spec_limit` | 422 | the spec's program ran out of steps, memory or time |
| MCI-3025 | `spec_in_use` | 409 | webhooks still run this spec; point them elsewhere or delete them first |
| MCI-3026 | `project_not_empty` | 409 | delete the project's jobs, specs, webhooks and queues first |
| MCI-3027 | `project_required` | 400 | names are unique per project: use /api/v1/projects/{project}/... or pass --project |
| MCI-3028 | `default_project` | 409 | the default project can't be deleted |
| MCI-3029 | `artifact_store_failed` | 502 | the artifact store couldn't be reached or refused the request; see the server logs |
| MCI-3030 | `artifact_not_ready` | 409 | the artifact's bytes haven't been uploaded and completed yet |
| MCI-3031 | `artifact_expired` | 410 | the artifact's bytes passed the server's retention_days and were deleted |
| MCI-3032 | `blob_already_uploaded` | 409 | the artifact is already complete; create a new one to upload again |
| MCI-3033 | `artifact_upload_mismatch` | 409 | the store doesn't hold the declared bytes; upload them to the URL from /upload, then complete again |
| MCI-3034 | `artifacts_disabled` | 501 | files and test reports need an S3 store: configure [server.artifacts] |
| MCI-3035 | `id_tokens_disabled` | 501 | ID tokens need a signing key and public_url: configure [server.oidc] |
| MCI-3036 | `id_token_job_inactive` | 409 | ID tokens are issued only while the job is claimed, running or cancelling |
| MCI-3037 | `gate_not_open` | 409 | only an open gate can be answered, once; run it again to answer differently |

## Internal and database (3090–3099)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-3090 | `internal` | 500 | an internal server error occurred; see the server logs |
| MCI-3091 | `unavailable` | 503 | the server is temporarily unavailable; retry |
| MCI-3095 | `db_wrong_object_type` | 500 | internal: row type mismatch |
| MCI-3096 | `db_corrupt_payload` | 500 | internal: stored payload failed to decode |
| MCI-3097 | `db_bad_event_op` | 500 | internal: unknown event op |

## Runner (4000–4999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-4001 | `executor_prepare_failed` | – | the job environment could not be prepared |
| MCI-4002 | `task_spawn_failed` | – | the task process could not be started |
| MCI-4003 | `task_wait_failed` | – | waiting on the task process failed |
| MCI-4004 | `runner_name_live_elsewhere` | – | another runner with this name is heartbeating; pass --takeover to override |
| MCI-4005 | `runner_object_deleted` | – | this runner's object was deleted by an admin |
| MCI-4006 | `unexpected_transition_rejected` | – | the server rejected a state change the runner expected to be valid |
| MCI-4007 | `work_dir_unusable` | – | check work_dir exists and is writable |
| MCI-4008 | `recovery_failed` | – | orphaned jobs could not be abandoned at startup |
| MCI-4009 | `job_token_mint_failed` | – | the job-scoped token could not be derived |
| MCI-4010 | `artifact_upload_failed` | – | a declared artifact or test report could not be uploaded; the task's result is unchanged |
| MCI-4011 | `test_report_parse_failed` | – | test reports must be JUnit XML with a <testsuites> or <testsuite> root |

## Client (5000–5099)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-5001 | `client_connect` | – | check api_url and that the server is running |
| MCI-5002 | `client_timeout` | – | the request timed out |
| MCI-5003 | `client_http` | – | an HTTP-level error occurred |
| MCI-5004 | `client_ws_closed` | – | the watch connection closed |
| MCI-5005 | `client_unexpected_response` | – | the server returned an unexpected response |
| MCI-5006 | `client_decode` | – | the response could not be decoded |
| MCI-5007 | `client_invalid_url` | – | api_url is not a valid URL |
| MCI-5008 | `client_missing_env` | – | set METOR_CI_API_URL and METOR_CI_TOKEN or a config file |
| MCI-5009 | `client_aborted` | – | the operation was aborted |
| MCI-5010 | `client_unknown_code` | – | the server sent an error code this client does not know; upgrade metor-ci |
| MCI-5011 | `client_untrusted_cert` | – | the server's certificate isn't trusted; run `metor-ci auth login` to trust its CA, or pass --ca-cert |
| MCI-5012 | `client_bad_ca` | – | the configured CA must be a PEM certificate |
| MCI-5013 | `client_store_failed` | – | the artifact store refused the transfer; an upload must send exactly the declared bytes before its URL expires |
| MCI-5014 | `client_file_failed` | – | a local file to upload could not be read |

## CLI (5100–5199)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-5101 | `usage` | – | see --help |
| MCI-5102 | `job_file_parse` | – | the job file could not be parsed |
| MCI-5103 | `job_file_format` | – | job files must be .json or .toml (or pass --format) |
| MCI-5104 | `bad_selector` | – | selectors look like key=value or key~value |
| MCI-5105 | `bad_kv` | – | expected KEY=VALUE |
| MCI-5106 | `edit_aborted` | – | the editor exited without changes |
| MCI-5107 | `wait_timeout` | – | the job did not finish before --timeout |
| MCI-5108 | `interrupted` | – | interrupted; the job keeps running |
| MCI-5109 | `io` | – | an I/O error occurred |
| MCI-5110 | `login_timeout` | – | the browser didn't finish signing in within five minutes; run `metor-ci auth login` again |
| MCI-5111 | `cert_not_trusted` | – | the server's CA was not trusted; answer the prompt, or pass --trust-ca with its fingerprint |

## Config (5200–5999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| MCI-5201 | `config_not_found` | – | pass --config, set METOR_CI_CONFIG, or create $XDG_CONFIG_HOME/metor-ci/config.toml |
| MCI-5202 | `config_parse` | – | the config file is not valid TOML |
| MCI-5203 | `config_block_missing` | – | the config file lacks the block this role needs |
| MCI-5204 | `token_file_unreadable` | – | check token_path |
| MCI-5205 | `config_invalid` | – | a config value is invalid (see message) |
| MCI-5206 | `context_not_found` | – | run `metor-ci context list` to see the contexts, or `metor-ci auth login` to add one |
| MCI-5207 | `context_mismatch` | – | a context's token and CA only go to its own api_url; drop --api-url or pick another context |
