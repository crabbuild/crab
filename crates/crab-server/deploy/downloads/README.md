# CDN-fronted browser downloads

This profile serves complete logical Git LFS and Crab/Xet files through
CloudFront. Crab authorizes and resolves files; its existing LFS and Xet readers
remain the origin. Storage can be S3, GCS, or Azure: CloudFront's origin here is
Crab's HTTPS application, not the physical object bucket.

## Provider readiness

There are two CDN layers. The physical-object layer under
`crab/deploy/cdn/` accelerates immutable Git, LFS and Xet objects consumed by
Crab readers. This directory implements logical-file browser delivery, which
serves complete reconstructed files to ordinary browser download managers.

| Native storage | Physical-object CDN profile | Logical-file browser profile |
| --- | --- | --- |
| AWS S3 | CloudFront | CloudFront, locally exercised |
| Azure Blob | Front Door with APIM before the cache | CloudFront can front Crab; native Front Door browser delivery is not implemented |
| Google Cloud Storage | Cloud CDN with signed viewer grants | CloudFront can front Crab; native Cloud CDN browser delivery is not implemented |

Physical profiles remain qualification-only: the compiled
`crates/crab-storage/src/cdn/qualified-scopes.txt` currently contains no
promoted rows. Do not enable a production scope without matching live provider,
consumer, authorization, byte-limit and platform evidence. A passing mocked
deployment plan is not that evidence. The browser CloudFront profile has local
HTTP/browser proof but still needs a live deployment and multi-GB qualification.

Native Azure/GCP browser profiles need a complete-file integrity step before
allowing their generated range fills into cache. [Front Door fetches cached large
files in 8-MB ranges](https://learn.microsoft.com/en-us/azure/frontdoor/front-door-caching),
and [Cloud CDN can initiate its own range fills](https://docs.cloud.google.com/cdn/docs/caching).
The current Xet range reader verifies selected chunks and length; a complete
read additionally verifies the whole-file hash. Merely permitting these ranges
to seed cache would lose that full-file check on a later assembled response.
Use a streamed full-file proof bound to the exact immutable recipe, or a verified
materialized file with its own storage/cleanup policy, before promoting those
browser profiles. Reuse the existing integrity/reconstruction readers in either
case; do not add browser-side reconstruction.

Authorization must remain before cache lookup. GCP's post-cache authorization
extensions cannot enforce immediate session revocation on a warm hit, and its
[signed requests can override origin no-store](https://docs.cloud.google.com/cdn/docs/authenticate-content).
Azure [honors private/no-store even with cache-rule overrides](https://learn.microsoft.com/en-us/azure/frontdoor/front-door-caching),
so a native Front Door browser profile also needs a separately authenticated
cache-fill boundary that can set cache policy without making the public origin
cacheable. These are implementation requirements, not release-table switches.

## Request contract

A browser download link requests `lfs-content` or `crab-content` with an exact
commit, `path_hex`, and `download=true`. With `[downloads]` configured, Crab checks
the displayed file and returns a non-cacheable 307 to the viewer hostname.
Previews omit `download` and keep their same-origin ranges. Without `[downloads]`,
the download action streams from the application as before.

The encrypted ten-minute ticket contains a reference to the issuing browser
session, the content ETag and size. Associated data binds it to the viewer
origin and the complete download path: delivery policy, repository UUID, ownership epoch,
commit and raw path. All replicas derive its dedicated encryption key from
their existing shared `auth.state_key_file`. No cloud credential, raw session
cookie or ticket encryption key is sent to the edge.

The Lambda **viewer-request** gate sends a no-store HEAD to Crab before every
cache lookup. Crab reloads the issuing session and checks current membership
and repository ownership. The encrypted ticket proves the file identity selected at
issuance, so a warm hit needs no Git/payload read or transfer slot. Anonymous
tickets require current public access. Logout, account suspension, access
removal, deletion, a transfer or ticket expiry denies the next
request, including a warm cache hit. An already admitted transfer retains its
ordinary transfer lifetime; revocation does not recall downloaded bytes. Within
the ticket lifetime, a warm copy remains available if its source commit becomes
unreachable; cold GETs still require the canonical reader to resolve that commit.
The gate rejects authorization responses missing their ETag or exact length,
and requires canonical ownership epochs to keep one resource spelling per cache key.

On a miss, CloudFront forwards the ticket to the same origin endpoint. That
endpoint rechecks authority, then streams verified bytes through the canonical
LFS or Xet reader. Xet retains its catalog/GC claims, bounded reconstruction,
chunk checks, full-read file hash and disconnect cleanup. The S3 protocol adapter
continues to consume byte responses; it never receives a browser redirect.

The cache key includes the repository UUID, ownership epoch, commit and path.
Tickets and sessions are excluded from the key, so authorized readers share a
fill. **Never detach the viewer-request gate while retaining this cache policy.**
An origin-response hook caches only admitted, identity-coded complete GET `200`
responses with an ETag and explicit length within the cacheable-size ceiling, for
up to one day. HEAD responses never seed a body cache entry. Cold `206` responses remain uncached: native ranges prove selected
chunks, whereas complete reads also prove the whole-file hash. Warm complete
copies can still serve ranges. A viewer-response hook restores `Cache-Control: private, no-store` before
bytes reach the browser. Successful origin responses themselves are always `private,
no-store`. Filename, ETag, exact length, single ranges, `If-Range` and `416`
semantics come from Crab. Responses use identity coding.
The viewer gate applies Crab's exact ETag rule to `If-Range` before cache lookup,
so a mismatching resume validator requests the complete representation. It also
asks the origin's existing Rust parser to normalize valid single ranges and
reject unsatisfiable ranges with `416` before CloudFront can substitute different
warm-cache range behavior. The authenticated HEAD probe returns the explicit
`full` or `bytes=START-END` selection in `X-Crab-Download-Range`; the edge requires
this contract and removes internal admission headers before viewer delivery. Unsupported
units and multipart ranges request the full representation, matching Crab.

The origin must remain reachable for the authorization HEAD, even on a cache
hit. The gate fails closed after 3.5 seconds; this profile trades a small origin
control request for prompt permission revocation. Files through 50,000,000,000
bytes use `/downloads/cached/`; larger files use `/downloads/stream/`, whose
cache policy has zero maximum TTL. This follows [CloudFront's cacheable-response
ceiling and uncached large-object contract](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/RangeGETs.html).
The signed path prevents a streaming ticket from selecting cached delivery.
Larger downloads remain one browser stream, with no JavaScript assembly or
materialized copy. They still traverse the CDN and consume origin transfer
capacity. Native transfer admission and the 30-minute budget govern cold fills
and uncached streams. Removing the uncached behavior requires either a provider
limit change or a separately qualified client assembly design; doctor cannot
raise the provider ceiling.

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
hit without a second payload read. With Node.js, `agent-browser`, built UI assets,
and an isolated writable Cargo directory on the mounted workspace:

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-your-worktree" \
  cargo test -p crab-server --locked --lib \
  browser_downloads_both_readers_through_an_authorized_warm_edge -- --ignored
```

The container workflow also checks edge policy and builds the deployable bundle.

## Live AWS browser qualification

The native runner creates an isolated private S3 bucket, a small EC2 HTTPS relay,
a fresh CloudFront distribution, and the exact versioned edge bundle. Crab,
its synthetic OIDC provider, and Chromium run in the dedicated local checkout;
SSH forwards only the test origin's download routes through the relay. No
repository from the operator's environment is used. The relay obtains a public
ACME certificate using an ephemeral IP-based sslip.io hostname; the AWS profile
needs a default public VPC/subnet in us-east-1 and permission to create/delete
these test-owned S3, EC2, IAM, Lambda and CloudFront resources.

With the prerequisites for the local large-file qualification installed:

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-your-worktree" \
  python3 crates/crab-server/tests/qualify_cloudfront_downloads.py --profile crab
```

The test downloads 2 GiB + 12,345 nonrepeating bytes for **each format** from
real S3 through the real distribution. It clicks each directory download twice,
verifies both saved SHA-256 values, requires zero additional origin payload GETs
for the warm browser save, and records CloudFront's `Hit from cloudfront` and POP
headers. It also verifies full-file reconstruction from resumed ranges, invalid
ranges, mismatched `If-Range`, private viewer cache policy, removal of internal
authorization headers, and denial of previously valid warm tickets after logout.
The runner binds deployment evidence to the deployed Lambda version's exact
ZIP SHA-256. Ticket values and AWS credentials are excluded from evidence.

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
verified by AWS Support before adding CloudFront resources. Its temporary bucket,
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
