# ID tokens

A running job can ask metor-ci for an OIDC **ID token**: a JWT, signed by the server, that says
which job is asking. Clouds and secret stores trade it for short-lived credentials, so no
long-lived secret has to live in metor-ci. The design follows GitHub Actions and Buildkite
(plan 23).

## Setting up the server

```sh
metor-ci auth keygen --oidc --out-dir /etc/metor-ci      # oidc.key, mode 0600
```

```toml
[server]
public_url = "https://ci.example.com"     # the issuer

[server.oidc]
key_path = "/etc/metor-ci/oidc.key"
# previous_key_paths = ["/etc/metor-ci/oidc-old.key"]
# max_lifetime_secs = 3600
```

The server then serves, without authentication:

- `https://ci.example.com/.well-known/openid-configuration`
- `https://ci.example.com/.well-known/jwks`

AWS and Azure fetch these themselves from the issuer URL. If the server isn't reachable from
the internet, publish them elsewhere and name that place as the issuer: see
[A private server](#a-private-server). GCP accepts an uploaded key set instead:
`metor-ci oidc jwks > jwks.json`, or `metor-ci oidc jwks --key oidc.key` without a server.

**Rotating the key:**
1. Generate a new key.
2. Move the old one to `previous_key_paths`, and restart. With a separate issuer, export and
   upload the files first, so providers know the new key before tokens carry it.
3. After an hour or so, drop the old key, and export again.

Tokens it signed keep verifying while it is listed.

### A private server

A cloud provider never calls metor-ci: a job hands its token to the provider, which checks the
signature against the issuer's key set. Only two small files have to be public, and they hold
nothing but public keys and URLs. So a server on a private network can keep its tokens
verifiable by naming a public static location as the issuer (D248), such as an S3 bucket or a
CloudFront distribution in front of one:

```toml
[server.oidc]
key_path = "/etc/metor-ci/oidc.key"
issuer = "https://my-bucket.s3.us-east-1.amazonaws.com/metor-ci"
```

`public_url` isn't needed for ID tokens then. Every token's `iss` is that URL, and its default
audience is `{issuer}/projects/{project}`. Write the files and upload them under the issuer:

```sh
metor-ci oidc export --out issuer/                 # from the running server
metor-ci oidc export --out issuer/ \
    --issuer https://my-bucket.s3.us-east-1.amazonaws.com/metor-ci \
    --key /etc/metor-ci/oidc.key                   # or from key files, without a server
aws s3 sync issuer/ s3://my-bucket/metor-ci/ --content-type application/json
```

This writes `.well-known/openid-configuration` and `.well-known/jwks`. The bucket needs public
read on `metor-ci/.well-known/*` and nothing else. The server still serves both documents
itself, naming the same issuer; verifiers inside the network can read its key set directly.

Jobs still have to reach the provider's token service. On AWS without internet access, an STS
interface VPC endpoint (`com.amazonaws.<region>.sts`) does that, with the SDKs' regional STS
endpoints.

## Getting a token

Inside a task:

```sh
metor-ci oidc token --audience sts.amazonaws.com                # the JWT, on stdout
metor-ci oidc token --audience vault --lifetime 15m
metor-ci oidc token -o json                                     # with the decoded claims
```

**Who can mint:**
- Only a task, with its job's `METOR_CI_TOKEN`, can ask for its job's tokens.
- The job must be claimed, running or cancelling.

**Lifetime:** 5 minutes by default, and at most `max_lifetime_secs`.

**Audience:** without `--audience`, the token is for `{public_url}/projects/{project}`.

**Audit:** `metor-ci oidc list --job N` and `metor-ci job get N` list what a job was issued. The
list never includes the tokens themselves.

## Claims

```json
{
  "iss": "https://ci.example.com",
  "sub": "project:ci:spec:deploy:trigger:webhook:github-push",
  "aud": "sts.amazonaws.com",
  "iat": 1765022400, "nbf": 1765022400, "exp": 1765022700,
  "jti": "019aeb2c-6f1e-7a3b-9c4d-5e6f7a8b9c0d",
  "project": "ci", "project_id": 12,
  "job_id": 4411, "job_name": "deploy prod", "parent_job_id": 4402, "root_job_id": 4400,
  "trigger": "webhook", "trigger_name": "github-push", "trigger_id": 7,
  "created_by": "webhook:7",
  "spec": "deploy", "spec_id": 340, "spec_revision": 9, "run_number": 182,
  "run_trigger": "webhook", "run_args": { "branch": "main", "sha": "9f318203c0d1" },
  "runner_name": "k8s-a", "runner_id": 3, "runner_scope": "global"
}
```

| Claim | Meaning |
| --- | --- |
| `project`, `project_id` | The job's project. |
| `job_id`, `job_name`, `parent_job_id`, `root_job_id` | The job and its tree. `job_name` is a label anyone can choose. |
| `trigger`, `trigger_name`, `trigger_id` | How the **root** of the job's tree started: `manual` (the API, CLI or GUI), `webhook` (a verified delivery, with the webhook's name) or `gate` (someone submitted an optional gate, with the gate's name). A child job's code comes from its root's, so it has its root's trigger. A required gate's jobs keep their run's, so a policy that needs an approval should match an optional gate. |
| `created_by` | Who created the root, or submitted it when `trigger` is `gate`: `token:<role>`, `session:<provider>:<subject>`, `webhook:<id>`, `runner:<id>` or `job:<id>`. |
| `spec`, `spec_id`, `spec_revision`, `run_number` | The spec run the job belongs to, if any. |
| `run_trigger`, `run_args` | Who started the run and its arguments. A webhook's `args` program computes them from a verified delivery; in a `manual` run a person typed them. |
| `runner_name`, `runner_id`, `runner_scope` | The runner that owns the job. `runner_scope` is `global` until runners can belong to a project. |

Claims that don't apply are left out. Job **metadata is never a claim**, because a job can write
its own.

### Subjects

The default `sub` is `project:<project>:spec:<spec or none>:trigger:<trigger>[:<name>]`.

A project can build its `sub` from other claims instead, joined as `key:value`, in the order
given. Any claim above may be used except `run_args`, the times and `jti`; one of the run's args
may be used as `run_args.<name>`.

```sh
metor-ci project update ci --id-token-sub project_id,spec_id,run_trigger,run_args.branch
# sub: project_id:12:spec_id:340:run_trigger:webhook:run_args.branch:main
metor-ci project update ci --default-sub
```

- A claim the job doesn't have shows as `none`.
- A `:` inside a value is written `%3A`.
- Changes apply to tokens minted afterwards.

## What to trust

Anyone who can create a job in a project can run any commands there, and can ask for that job's
token. Trust follows from that:

- **Match on the project and the spec, by id.** Names can be reused after a delete. `project_id`
  and `spec_id` can't.
- **Require `trigger` (or `run_trigger`) to be `webhook`** for anything that deploys. Then only
  a verified delivery can produce a matching token, not a person running the spec by hand.
- **Pair every `run_args` condition with `run_trigger`.** A `branch` arg means "main" only when
  a webhook set it.
- **Pin the runner** (`runner_name`) for roles a compromised shared runner shouldn't reach. A
  runner can mint tokens for every job it claims.
- **Always check `aud`.** Every metor-ci server's tokens look alike, and the audience is part of
  what keeps one relying party's tokens from working at another.

## AWS

AWS conditions see only `aud` and `sub` from a custom issuer. Put everything you want to match
into the project's subject template, then match it exactly. Below, the issuer is
`https://ci.example.com`; with [a separate issuer](#a-private-server), use that URL, and its host
and path (`my-bucket.s3.us-east-1.amazonaws.com/metor-ci`) in place of `ci.example.com`.

```sh
aws iam create-open-id-connect-provider --url https://ci.example.com \
    --client-id-list sts.amazonaws.com
```

```json
{
  "Effect": "Allow",
  "Principal": { "Federated": "arn:aws:iam::123456789012:oidc-provider/ci.example.com" },
  "Action": "sts:AssumeRoleWithWebIdentity",
  "Condition": {
    "StringEquals": {
      "ci.example.com:aud": "sts.amazonaws.com",
      "ci.example.com:sub": "project_id:12:spec_id:340:run_trigger:webhook:run_args.branch:main"
    }
  }
}
```

```sh
aws sts assume-role-with-web-identity --role-arn "$ROLE_ARN" \
    --role-session-name "metor-ci-$METOR_CI_JOB_ID" \
    --web-identity-token "$(metor-ci oidc token --audience sts.amazonaws.com)"
```

The AWS SDKs can also read the token from a file. Set `AWS_ROLE_ARN` and
`AWS_WEB_IDENTITY_TOKEN_FILE`, and write the file with `metor-ci oidc token`.

## GCP

Workload identity federation can match on any claim.

```sh
gcloud iam workload-identity-pools providers create-oidc metor-ci \
    --location=global --workload-identity-pool=ci \
    --issuer-uri=https://ci.example.com \
    --attribute-mapping='google.subject=assertion.sub,attribute.project_id=string(assertion.project_id),attribute.trigger=assertion.trigger' \
    --attribute-condition="assertion.project_id == 12 && assertion.trigger == 'webhook'"
```

Add `--jwk-json-path=jwks.json` (from `metor-ci oidc jwks`) when Google can't reach the
server.

Request the token for the provider's own name:

```sh
metor-ci oidc token \
    --audience //iam.googleapis.com/projects/NUMBER/locations/global/workloadIdentityPools/ci/providers/metor-ci
```

## Azure

A federated credential matches the issuer, audience and subject exactly.

```sh
az identity federated-credential create --name metor-ci-deploy \
    --identity-name deployer --resource-group ci \
    --issuer https://ci.example.com \
    --subject project:ci:spec:deploy:trigger:webhook:github-push \
    --audiences api://AzureADTokenExchange
az login --service-principal -u "$CLIENT_ID" -t "$TENANT_ID" \
    --federated-token "$(metor-ci oidc token --audience api://AzureADTokenExchange)"
```

## Vault

```sh
vault auth enable jwt
vault write auth/jwt/config \
    oidc_discovery_url=https://ci.example.com bound_issuer=https://ci.example.com
vault write auth/jwt/role/deploy role_type=jwt user_claim=sub bound_audiences=vault \
    bound_claims='{"project": "ci", "spec": "deploy", "trigger": "webhook"}' \
    token_policies=deploy token_ttl=10m
vault write auth/jwt/login role=deploy jwt="$(metor-ci oidc token --audience vault)"
```

With [a separate issuer](#a-private-server), a Vault inside the network can skip discovery, which
checks that the document is served at the issuer, and read the key set from the server:
`jwks_url=https://ci.internal/.well-known/jwks bound_issuer=<issuer>`.
