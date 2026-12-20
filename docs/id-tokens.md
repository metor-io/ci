# ID tokens

A running job can request an OIDC **ID token** from metor-ci: a server-signed JWT that identifies
the job. Cloud providers and secret stores exchange these tokens for short-lived credentials,
eliminating the need to store long-lived secrets in metor-ci. The design follows GitHub Actions
and Buildkite.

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

AWS and Azure fetch these documents directly from the issuer URL. If the server is not reachable
from the public internet, host them externally and configure that URL as the issuer (see
[Private servers](#private-servers)). GCP accepts an uploaded key set instead:
`metor-ci oidc jwks > jwks.json`, or `metor-ci oidc jwks --key oidc.key` offline.

**Rotating the signing key:**
1. Generate a new key.
2. Move the old key to `previous_key_paths` and restart. When using a separate issuer, export and
   upload the updated files first so relying parties trust the new key before tokens use it.
3. After all existing tokens expire (an hour by default), remove the old key and export again.

Tokens signed by a previous key remain valid while it is listed.

### Private servers

Cloud providers do not call metor-ci directly: a job presents its token to the provider, which
verifies the signature against the issuer's key set. Only the two discovery documents need to be
publicly readable, and they contain only public keys and URLs. A server on a private network can
issue verifiable tokens by configuring a public static URL as the issuer, such as an S3 bucket or
CloudFront distribution:

```toml
[server.oidc]
key_path = "/etc/metor-ci/oidc.key"
issuer = "https://my-bucket.s3.us-east-1.amazonaws.com/metor-ci"
```

`public_url` is not required for ID tokens in this setup. Every token's `iss` uses the configured
issuer URL, and its default audience is `{issuer}/projects/{project}`. Export the files and upload
them under the issuer URL:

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

**Who can request tokens:**
- Only a task running inside the job, authenticated with its `METOR_CI_TOKEN`, can request tokens
  for that job.
- The job must be claimed, running, or cancelling.

**Lifetime:** 5 minutes by default, up to `max_lifetime_secs`.

**Audience:** Defaults to `{public_url}/projects/{project}` when `--audience` is omitted.

**Audit:** `metor-ci oidc list --job N` and `metor-ci job get N` list the tokens issued to a job.
Token values themselves are never stored or returned.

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
| `job_id`, `job_name`, `parent_job_id`, `root_job_id` | The job and its hierarchy. `job_name` is an arbitrary user-supplied label. |
| `trigger`, `trigger_name`, `trigger_id` | How the **root** of the job's tree started: `manual` (API, CLI, or GUI), `webhook` (a verified delivery, with the webhook name), or `gate` (submission of an optional gate, with the gate name). Child jobs inherit their root's trigger. Jobs created by a required gate keep their run's trigger; policies requiring human approval should match an optional gate. |
| `created_by` | Principal that created the root job, or submitted the gate when `trigger` is `gate`: `token:<role>`, `session:<provider>:<subject>`, `webhook:<id>`, `runner:<id>`, or `job:<id>`. |
| `spec`, `spec_id`, `spec_revision`, `run_number` | The spec run the job belongs to, if any. |
| `run_trigger`, `run_args` | How the run was triggered and its arguments. Webhook `args` expressions compute values from verified deliveries; in a `manual` run, arguments are user-supplied. |
| `runner_name`, `runner_id`, `runner_scope` | The runner executing the job. `runner_scope` is currently always `global`. |

Inapplicable claims are omitted. Job **metadata is never included as a claim** because jobs can
modify their own metadata.

### Subjects

The default `sub` is `project:<project>:spec:<spec or none>:trigger:<trigger>[:<name>]`.

A project can customize its `sub` template from other claims, joined as `key:value` in order. Any
claim above is supported except `run_args`, timestamps, and `jti`; individual run arguments can be
referenced as `run_args.<name>`.

```sh
metor-ci project update ci --id-token-sub project_id,spec_id,run_trigger,run_args.branch
# sub: project_id:12:spec_id:340:run_trigger:webhook:run_args.branch:main
metor-ci project update ci --default-sub
```

- Missing claims render as `none`.
- Colons (`:`) inside values are percent-encoded as `%3A`.
- Changes apply to tokens issued afterward.

## Security guidance

Anyone with permission to create a job in a project can run arbitrary commands and request ID
tokens for that job. Structure your trust policies accordingly:

- **Match project and spec by ID.** Names can be reused after deletion; `project_id` and `spec_id`
  cannot.
- **Require `trigger` (or `run_trigger`) to equal `webhook`** for deployment roles so only verified
  deliveries can obtain credentials, not manual runs.
- **Pair every `run_args` condition with `run_trigger`.** A `branch` argument is only trustworthy
  when populated by a webhook.
- **Pin `runner_name`** for sensitive roles that shared runners should not access. A runner can
  request tokens for any job it claims.
- **Always validate `aud`.** Audience checks prevent tokens issued for one relying party from being
  accepted by another.

## AWS

AWS IAM conditions only evaluate `aud` and `sub` for custom OIDC issuers. Include all required
claims in the project's subject template and match `sub` exactly. In the example below, the issuer
is `https://ci.example.com`; when using [a separate issuer](#private-servers), substitute its URL
and host/path (`my-bucket.s3.us-east-1.amazonaws.com/metor-ci`) in place of `ci.example.com`.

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

With [a separate issuer](#private-servers), a Vault instance inside the private network can bypass
OIDC discovery and read the key set directly from the server:
`jwks_url=https://ci.internal/.well-known/jwks bound_issuer=<issuer>`.
