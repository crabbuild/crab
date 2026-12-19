# CDN-fronted browser downloads

This profile serves complete logical Git LFS and Crab/Xet files through
CloudFront. Crab authorizes and resolves files; its existing LFS and Xet readers
remain the origin. Storage can be S3, GCS, or Azure: CloudFront's origin here is
Crab's HTTPS application, not the physical object bucket.

## Follow a download

```mermaid
sequenceDiagram
    participant B as Browser
    participant C as Crab Server
    participant E as CloudFront
    B->>C: Request download at a commit
    C-->>B: 307 with a short-lived ticket
    B->>E: Fetch file with ticket
    E->>C: Check current access before cache lookup
    C-->>E: Allow and confirm file identity
    opt Cache miss
        E->>C: Request file bytes
        C-->>E: Stream verified file
    end
    E-->>B: Return file
```

This is the allowed path. If the access check fails, even a warm cache
cannot serve the file. Previews use same-origin reads.

| Task | Guide |
| --- | --- |
| Compare provider support | [Provider readiness](delivery.md#provider-readiness) |
| Review ticket lifetime, access checks and range behavior | [Request contract](delivery.md#request-contract) |
| Deploy the browser profile | [Build and deploy](#build-and-deploy) |

## Build and deploy

Use Node.js 22 and `zip`. Build the edge against the exact public HTTPS origin
configured in `auth.public_url`. Lambda@Edge requires the function and its code
bucket in `us-east-1`. The deployment creates billable AWS resources; use the
operator's normal infrastructure approval and rollout process.

```sh
node crates/crab-server/deploy/downloads/build.mjs \
  https://git.example.com /absolute/operator/build/download-edge
aws s3 cp /absolute/operator/build/download-edge/edge.zip \
  s3://operator-deployment-assets/crab/download-edge/SOURCE_SHA.zip --region us-east-1
aws cloudformation deploy --region us-east-1 \
  --template-file crates/crab-server/deploy/downloads/cloudfront.yaml \
  --stack-name crab-downloads --capabilities CAPABILITY_IAM \
  --parameter-overrides \
    OriginHost=git.example.com \
    CodeBucket=operator-deployment-assets \
    CodeKey=crab/download-edge/SOURCE_SHA.zip \
    CodeSha256="$(cat /absolute/operator/build/download-edge/edge.sha256)"
aws cloudformation describe-stacks --region us-east-1 \
  --stack-name crab-downloads --query 'Stacks[0].Outputs'
```

Set the returned `ViewerUrl` in every server replica's configuration:

```toml
[downloads]
url = "https://DISTRIBUTION.cloudfront.net"
```

`auth.state_key_file` must already name the same durable secret on every replica.
The viewer must be a separate HTTPS origin with no path, query or credentials.
No `provider-cdn` Cargo feature or physical-storage CDN binding is required.
Those bindings accelerate a different hop and retain their own qualification
policy. Enabling this profile does not promote their release scopes.

Keep access logs that record ticket query strings disabled, or redact the entire
query before collecting them. The template leaves distribution access logging
disabled; the edge code never logs a request or ticket. Existing Crab HTTP logs
record the path without the query. Do not put tickets in diagnostic receipts.

### Roll out a new version

Old numbered versions are retained during stack updates because AWS may take
hours to remove their edge replicas after disassociation. After propagation,
delete unused retained versions explicitly; keep every version still associated
with a distribution. See [AWS replica deletion](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/lambda-edge-delete-replicas.html).

Deploy the matching Crab server before the edge bundle: the new gate fails
closed if the origin lacks its range-probe contract. Deploy a new version of the
edge bundle together with its matching `OriginHost`;
`CodeSha256` prevents publishing an unintended archive. Preserve all three
associations and cache/forwarding policies during updates. To disable CDN delivery, remove
`[downloads]` from the servers before dismantling the distribution.

## Verification

Local edge policy and packaging checks:

```sh
node --test crates/crab-server/deploy/downloads/edge.test.mjs
node crates/crab-server/deploy/downloads/build.mjs \
  https://git.example.com /absolute/operator/build/download-edge
```

The server's `api::artifact_content::delivery::tests` covers real HTTP redirects,
LFS and native Xet bytes, logical directory metadata, ranges, tampering and
session logout against isolated native Cells. Existing LFS, Xet and S3 tests
protect their shared readers. The UI's `directory downloads` browser scenario
checks sizes, badges, pinned links, a redirected download, accessibility, and
light/dark/mobile layouts.

The ignored `browser_downloads_both_readers_through_an_authorized_warm_edge`
smoke drives the built embedded UI with `agent-browser` through the real edge
gate and a local fixture cache. It proves both readers' bytes and a shared warm
hit without a second payload read.

Run from the checkout root with Node.js, `agent-browser` and built UI assets.

```sh
cargo test -p crab-server --locked --lib \
  browser_downloads_both_readers_through_an_authorized_warm_edge -- --ignored
```

The container workflow also checks edge policy and builds the deployable bundle.

## Live AWS browser qualification

The native runner creates an isolated private S3 bucket, a small EC2 HTTPS relay,
a fresh CloudFront distribution, and the exact versioned edge bundle. Crab,
its synthetic OIDC provider, and Chromium run in the dedicated local checkout;
SSH forwards only the test origin's download routes through the relay.

No repository from the operator's environment is used. The relay obtains a public
ACME certificate using an ephemeral IP-based sslip.io hostname; the AWS profile
needs a default public VPC/subnet in us-east-1 and permission to create/delete
these test-owned S3, EC2, IAM, Lambda and CloudFront resources.

The Python runner requires a scratch directory under the mounted
`$HOME/Workspace/crabbuild-target`. Replace `crab-your-worktree` with
a unique directory name. Install the local large-file prerequisites first.

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-your-worktree" \
  python3 crates/crab-server/tests/qualify_cloudfront_downloads.py --profile crab
```

The test downloads 2 GiB + 12,345 nonrepeating bytes for **each format** from
real S3 through the real distribution. It clicks each directory download twice,
verifies both saved SHA-256 values, requires zero additional origin payload GETs
for the warm browser save, and records CloudFront's `Hit from cloudfront` and POP
headers.

It also verifies full-file reconstruction from resumed ranges, invalid
ranges, mismatched `If-Range`, private viewer cache policy, removal of internal
authorization headers, and denial of previously valid warm tickets after logout.
The runner binds deployment evidence to the deployed Lambda version's exact
ZIP SHA-256.

### Inspect the evidence

Ticket values and AWS credentials are excluded from evidence.

The artifact directory under the Cargo target retains `resources.json`,
`deployment.json`, `qualification.log` and the successful browser report. It
always attempts cleanup, including on failure or interruption. AWS can hold
Lambda@Edge replicas for several hours, so cleanup can wait for their release.
An interrupted cleanup can be resumed using its original artifact directory:

```sh
python3 crates/crab-server/tests/qualify_cloudfront_downloads.py \
  --profile crab --cleanup /absolute/path/to/cloudfront-live-RUN
```

A successful run is required before claiming deployed CloudFront qualification.
The attempted deployment on 2026-11-29 reached creation of the edge function and
policies, but AWS rejected distribution creation because the account must be
verified by AWS Support before adding CloudFront resources.

Its temporary bucket,
EC2 relay, key, security group and rolled-back stack were removed. This account
restriction leaves real CloudFront cache/download proof pending; the local
origin multi-GiB and local warm-edge proofs remain separate evidence.

These local checks do not qualify an AWS deployment. In a dedicated cloud
namespace, retain additional release proof for both storage kinds:

- Click Download in the real UI, verify filename, byte count and complete hash.
- Repeat from another authorized session; observe a CloudFront cache hit and
  absence of a second origin payload read. Authorization HEADs must remain.
- Resume with matching `If-Range`; mismatching validators return the whole file;
  an out-of-range request returns `416`.
- Warm the cache, then log out, remove membership, suspend the account, change
  public visibility, transfer/delete the repository, and expire a ticket. Each
  next request must be denied before cache delivery.
- Interrupt cold Xet fills and run repository GC while a read is retained. Verify
  reader cleanup, exact output and rejection of damaged source data.
- Exercise representative multi-GB files, concurrent cold fills, origin HEAD
  latency, cache eviction, and the provider's size/time limits.

The relevant dependency contracts are [viewer-request execution before cache
lookup](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/lambda-cloudfront-trigger-events.html)
and [query forwarding independent of the cache key](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/understanding-how-origin-request-policies-and-cache-policies-work-together.html).
