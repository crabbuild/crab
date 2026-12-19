# Configure Crab Auth

[Back to auth-service](README.md)

## Configuration

### Environment Variables

| Variable | Required | Description |
|----------|----------|-------------|
| `CRAB_AUTH_JWKS_URL` | Yes | OIDC JWKS endpoint for token verification |
| `CRAB_AUTH_ISSUER` | Yes | Expected `iss` claim in ID tokens |
| `CRAB_AUTH_AUDIENCE` | Yes | Expected `aud` claim (your client_id) |
| `CRAB_AUTH_POLICY_PATH` | No | Path to policy YAML (default: `/etc/crab-auth/policy.yaml`) |
| `CRAB_AUTH_AWS_ROLE_ARN` | For AWS | IAM role to assume for credential generation |
| `CRAB_AUTH_AWS_EXTERNAL_ID` | If trust policy requires it | STS ExternalId sent when assuming `CRAB_AUTH_AWS_ROLE_ARN` |
| `CRAB_AUTH_AWS_REGION` | For AWS | AWS region (default: `us-east-1`) |
| `CRAB_AUTH_S3_ACCESS_KEY_ID` | For S3-compatible | Static access key for self-hosted S3-compatible stores; falls back to `AWS_ACCESS_KEY_ID` |
| `CRAB_AUTH_S3_SECRET_ACCESS_KEY` | For S3-compatible | Static secret key for self-hosted S3-compatible stores; falls back to `AWS_SECRET_ACCESS_KEY` |
| `CRAB_AUTH_S3_REGION` | For S3-compatible | Region returned to clients; falls back to `AWS_REGION`, `AWS_DEFAULT_REGION`, then `us-east-1` |
| `CRAB_AUTH_S3_SESSION_TOKEN` | No | Optional S3-compatible session token; ambient `AWS_SESSION_TOKEN` is intentionally ignored |
| `CRAB_AUTH_GCP_PROJECT` | For GCP | GCP project ID |
| `CRAB_AUTH_GCP_SA_EMAIL` | For GCP | Service account to impersonate |
| `CRAB_AUTH_AZURE_TENANT_ID` | For Azure | Azure tenant ID |
| `CRAB_AUTH_AZURE_SUBSCRIPTION_ID` | For Azure | Azure subscription ID |
| `CRAB_AUTH_LOG_LEVEL` | No | Logging level (default: `INFO`) |
| `CRAB_AUTH_SESSION_DURATION` | No | Credential lifetime in seconds (default: `3600`) |
| `CRAB_AUTH_RATE_LIMIT_PER_MINUTE` | No | Per-instance credential request refill rate (default: `120`) |
| `CRAB_AUTH_RATE_LIMIT_BURST` | No | Per-instance token bucket burst size (default: `30`) |
| `CRAB_AUTH_RATE_LIMIT_MAX_KEYS` | No | Maximum tracked client rate-limit keys per instance (default: `10000`) |
| `CRAB_AUTH_TRUST_PROXY_HEADERS` | No | Trust `X-Forwarded-For`/`X-Real-IP` for rate limit keys (default: `false`) |
| `CRAB_AUTH_RECEIVE_HELPER` | No | Path to packaged `crab-auth-receive` helper (default: `crab-auth-receive`) |
| `CRAB_AUTH_VIEW_HELPER` | No | Path to packaged `crab-auth-view` helper (default: `crab-auth-view`) |
| `CRAB_AUTH_RECEIVE_TIMEOUT_SECONDS` | No | Receive helper timeout for verify/commit (default: `300`) |
| `CRAB_AUTH_STAGING_TTL_SECONDS` | No | Best-effort cleanup TTL for abandoned push staging objects (default: `86400`, `0` disables) |

### RBAC Policy File

See `config/policy.example.yaml` for the full schema. The policy maps
users/groups to repositories and permissions:

```yaml
version: "1"
rules:
  - identity: "alice@corp.example.com"
    repos: ["*"]
    operations: ["push", "fetch", "clone"]
  - group: "ml-team"
    repos: ["ml-models/*"]
    operations: ["push", "fetch", "clone", "gc"]
    read_paths: ["models/**", "metadata/**", "README.md"]
    write_paths: ["models/**", "metadata/**", "README.md"]
  - identity: "*"
    repos: ["public-data/*"]
    operations: ["fetch", "clone"]
```

Rules may include `read_paths` for filtered read views and `write_paths` for
protected push. Omit the relevant field for repo-wide access. Deny rules use
the same fields and always win: denied read paths are subtracted from the
filtered view, and denied write paths reject finalize if any verified path
matches. Matching allow rules for the same identity, repo, operation, and
provider are unioned.

Set `default_provider: s3` for local or self-hosted S3-compatible stores such as
RustFS that use static credentials instead of cloud-native scoped credentials.
This keeps Crab Auth policy checks, path-filtered read views, and protected
push verification in front of the CLI.

It does not make a broad static object
store key path-scoped outside Crab; production deployments that need
object-store-enforced least privilege should use `aws`, `gcp`, or `azure`
scoped credentials.
Push clients must use `/v1/push/prepare` and `/v1/push/finalize`; `/v1/credentials`
does not issue push credentials.

For repos matched by `protected_repos`, `/v1/credentials` also rejects direct
write credentials for non-push write operations; those operations need their own
service-owned flow before they can mutate protected repo state.

Policy files are parsed strictly. Unknown top-level fields, unknown rule fields
such as legacy `paths`, unsupported providers, invalid operations, and unsafe
repo/path patterns fail service startup instead of being ignored.

Repository URLs must include a non-empty repo prefix, for example
`crab://bucket/team/repo`. Bucket-root and container-root repo URLs are rejected
because they cannot be safely scoped as an enterprise repo boundary.

Before minting credentials for a path-scoped read, the issuer verifies that
the view helper returned the exact Capsule v2 namespace for the authorized
repository, scope hash, source generation, and source digest. The view's
content prefix must be its `.crab` child.

### CDN viewer grants

Add a `cdn` entry to the issuer's trusted policy file for each approved
repository export. The origin must match the cloud provider selected by policy
and the exact physical bucket or container used for origin credentials.
Each viewer URL path can identify one export. The issuer rejects aliases
formed by moving part of the repository prefix into `base_url`.

```yaml
cdn:
  - provider: cloudfront
    origin: s3://example-repository-bucket
    repo_prefix: org/models
    base_url: https://downloads.example.com
    allow_unfiltered: true
    approval:
      path: /etc/crab-auth/private-binding.json
      sha256: <sha256-of-the-reviewed-binding-file>
    key_id: EXAMPLEPUBLICKEYID
    key_file: /run/secrets/cloudfront-viewer-key.pem
    ttl_seconds: 300
```

After the private deployment passes its control-plane and transport
probes, review the resulting binding candidate and mount its exact bytes
as the approval file. Configure the SHA-256 from that review. Use the
operator collector for customer repositories.

It can sign the initial
probe with the local operator key while the issuer is gated. Once approval
is installed, verify a grant from the issuer.
[Customer repository approval](../../docs/guides/provider-qualification.md#collect-approval-for-a-customer-repository) · [Qualification fixture approval](../../docs/guides/provider-qualification.md#inspect-a-private-deployment-binding)

The issuer checks the approval after authorizing the native credentials
and selecting the repository or view. It checks the selected placement
before opening the signing key. An export with no approval serves native
credentials only. A configured approval with mismatched bytes, route, or
placement fails the request. Withdraw approval before changing deployment
trust and approve the replacement after rerunning the probes.

Grant the service identity metadata read access only on the approved
targets. S3 uses `s3:GetBucketLocation` with the expected bucket owner and
the region selected by the AWS credential provider. GCS uses
`storage.buckets.get` to check the owning project and location.

Azure uses
`Microsoft.Storage/storageAccounts/read` and
`Microsoft.Storage/storageAccounts/blobServices/containers/read` to check
the configured subscription, account, primary location and container.
These lookups run when issuing a viewer grant.
[S3 expected bucket owner](https://docs.aws.amazon.com/cli/latest/reference/s3api/get-bucket-location.html) · [GCS bucket metadata](https://docs.cloud.google.com/storage/docs/json_api/v1/buckets/get) · [Azure storage account properties](https://learn.microsoft.com/en-us/rest/api/storagerp/storage-accounts/get-properties)

Mount signing material from the provider's secret manager. CloudFront uses
an RSA 2048 PEM key whose public key belongs to the distribution's trusted
key group. For Google Cloud CDN use `provider: cloud_cdn`, `origin: gs://...`,
the backend bucket's key name, and the base64url form of its 16-byte key.

For Front Door use `provider: front_door` and
`origin: https://<account>.blob.core.windows.net/<container>`. Mount an RSA
2048 PEM key and give the Azure API Management gateway the corresponding
public key and key ID.

The gateway validates the CDN base URL as issuer and
audience, the full physical `origin`, and the slash-terminated `prefix`
claim against every requested object path before forwarding to Front Door.

`allow_unfiltered` defaults to false. Enable it only if the entire physical
repository export, including packs and historical data, is appropriate for
every principal authorized for repository-wide reads.

For a protected export,
keep `repo_prefix` set to the logical source repository and set
`protected_view_suffix` to the exact deployed suffix from the authorized
`storage_scope.repo_prefix`, including the leading `/acl-views/v2/`. Set
only one delivery mode per origin and logical repository.

The issuer grants
that exact materialized view and its view-local content prefix. Other scopes
and generations keep their authorized native origin credentials.

Configure the same suffix on the distribution or gateway. It must enforce
exact immutable key shapes and authorize every viewer request before cache
access. The private fixtures cover repository-local or projected-view data.
Bucket-global content needs a separately qualified physical export.

Clients opt in with the `X-Crab-CDN-Grant-Version: 1` header on
`/v1/credentials` and send their pinned `X-Crab-CDN-Approval-Sha256`
digest. For a locator that maps to multiple approved deployments, the
client sends its allowed digests as one comma-delimited header.

The issuer
confirms the selected deployment digest in the response header when it
returns the `cdn` envelope. Missing approval pins leave the read on native
authorization. A conflicting explicit pin fails the request.

Viewer expiry is bounded by the origin credentials and the configured TTL,
with a maximum of 15 minutes. Clients select one credential by physical key
and keep it in memory.

### Local RustFS Smoke

For a local S3-compatible setup with real Crab CLI operations and no cloud
credentials, run the RustFS wrapper from the repository root.

```bash
crab/deploy/auth-service/scripts/e2e-rustfs-docker.sh
```

The wrapper builds `crab`, `crab-auth-receive`, and `crab-auth-view`; creates a
Python venv under `target/`; starts RustFS in Docker on `127.0.0.1:19000`;
starts local JWKS and Crab Auth servers; then runs the path-ACL E2E. It removes
the RustFS container on exit. Use `--keep-container` to inspect the object store
after a run, `--skip-build` after rebuilding manually, or `--port 19001` if
`19000` is busy.

If you already have RustFS or another S3-compatible server running, call the
lower-level script directly:

```bash
cargo build -p crab-cli -p crab-auth-server --bins --no-default-features

export CRAB_AUTH_RUSTFS_ENDPOINT=http://127.0.0.1:9000
export CRAB_AUTH_RUSTFS_BUCKET=crab
export CRAB_AUTH_S3_ACCESS_KEY_ID=...
export CRAB_AUTH_S3_SECRET_ACCESS_KEY=...

crab/deploy/auth-service/scripts/e2e-path-acl-rustfs.py
```

The script starts a local Crab Auth endpoint, writes a policy with
`default_provider: s3`, creates a real Crab repository in the configured RustFS
bucket, and leaves generated user configs under the printed run directory. The
generated CLI config uses the enterprise issuer/client values:

```toml
[auth]
provider = "crab-auth"
issuer_url = "https://login.corp.example.com"
client_id = "crab-cli"
auth_endpoint = "http://127.0.0.1:<port>/v1/credentials"
token_cache_path = "~/.config/crab/tokens/"
```

For production, keep the same issuer/client values and replace `auth_endpoint`
with the reachable HTTPS endpoint for the deployed Crab Auth service.
