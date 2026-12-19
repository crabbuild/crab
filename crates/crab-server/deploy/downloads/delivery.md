# Browser download delivery

[Back to downloads](README.md)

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
commit and raw path.

All replicas derive its dedicated encryption key from
their existing shared `auth.state_key_file`. No cloud credential, raw session
cookie or ticket encryption key is sent to the edge.

### Recheck access before serving cached bytes

The Lambda **viewer-request** gate sends a no-store HEAD to Crab before every
cache lookup. Crab reloads the issuing session and checks current membership
and repository ownership. The encrypted ticket proves the file identity selected at
issuance, so a warm hit needs no Git/payload read or transfer slot.

Anonymous
tickets require current public access. Logout, account suspension, access
removal, deletion, a transfer or ticket expiry denies the next
request, including a warm cache hit. An already admitted transfer retains its
ordinary transfer lifetime; revocation does not recall downloaded bytes.

Within
the ticket lifetime, a warm copy remains available if its source commit becomes
unreachable; cold GETs still require the canonical reader to resolve that commit.
The gate rejects authorization responses missing their ETag or exact length,
and requires canonical ownership epochs to keep one resource spelling per cache key.

On a miss, CloudFront forwards the ticket to the same origin endpoint. That
endpoint rechecks authority, then streams verified bytes through the canonical
LFS or Xet reader. Xet retains its catalog/GC claims, bounded reconstruction,
chunk checks, full-read file hash and disconnect cleanup. The S3 protocol adapter
continues to consume byte responses; it never receives a browser redirect.

### Identify cached files

The cache key includes the repository UUID, ownership epoch, commit and path.
Tickets and sessions are excluded from the key, so authorized readers share a
fill. **Never detach the viewer-request gate while retaining this cache policy.**
An origin-response hook caches only admitted, identity-coded complete GET `200`
responses with an ETag and explicit length within the cacheable-size ceiling, for
up to one day.

HEAD responses never seed a body cache entry.
Cold `206` responses remain uncached: native ranges prove selected
chunks, whereas complete reads also prove the whole-file hash. Warm complete
copies can still serve ranges.
A viewer-response hook restores `Cache-Control: private, no-store` before
bytes reach the browser.

Successful origin responses themselves are always `private,
no-store`. Filename, ETag, exact length, single ranges, `If-Range` and `416`
semantics come from Crab. Responses use identity coding.
The viewer gate applies Crab's exact ETag rule to `If-Range` before cache lookup,
so a mismatching resume validator requests the complete representation.

It also
asks the origin's existing Rust parser to normalize valid single ranges and
reject unsatisfiable ranges with `416` before CloudFront can substitute different
warm-cache range behavior.

The authenticated HEAD probe returns the explicit
`full` or `bytes=START-END` selection in `X-Crab-Download-Range`; the edge requires
this contract and removes internal admission headers before viewer delivery.
Unsupported
units and multipart ranges request the full representation, matching Crab.

The origin must remain reachable for the authorization HEAD, even on a cache
hit. The gate fails closed after 3.5 seconds; this profile trades a small origin
control request for prompt permission revocation. Files through 50,000,000,000
bytes use `/downloads/cached/`; larger files use `/downloads/stream/`, whose
cache policy has zero maximum TTL.

This follows [CloudFront's cacheable-response
ceiling and uncached large-object contract](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/RangeGETs.html).
The signed path prevents a streaming ticket from selecting cached delivery.
Larger downloads remain one browser stream, with no JavaScript assembly or
materialized copy. They still traverse the CDN and consume origin transfer
capacity.

Native transfer admission and the 30-minute budget govern cold fills
and uncached streams. Removing the uncached behavior requires either a provider
limit change or a separately qualified client assembly design; doctor cannot
raise the provider ceiling.
