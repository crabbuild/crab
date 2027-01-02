# Read admission and transfer limits

[Back to crab-storage](../README.md)

```text
Origin GET → check response size → stream and verify bytes
              │                          │
              reserve read budget        report physical progress
```

## Preserve object identity

[`create_strict` and `create_strict_with_etag`](../src/store/mod.rs) return
`StateConflict` on the first occupied-key response, even for identical
content. Transient transport errors retain their retry budget. After a
conflict, the caller must inspect the current object before deciding
whether to accept its bytes or attempt another conditional write.

`create_or_read_immutable` retains both ETag and version from the successful
PUT, verified readback, or occupied-key GET alongside its outcome. Origin proof
consumers must carry that identity with the verified bytes; a later HEAD may
observe another object version. Occupied-key bytes still require caller validation.

`Store::verify_bounded` combines that content-hash contract with pre-body size
admission and streamed length checks. It uses one GET for a successful read;
the limit applies to buffered encoded bytes, not the caller's decoded objects.

Readback-required immutable writes use that same bounded verifier and corruption
retry: one corrupt hash response permits one more GET, while persistent corruption
still fails. An acknowledged PUT is not replayed during verification. A successful
logical create carries the ETag and version from the hash-verified GET, including
when that response follows a corrupt read.

Checksum-qualified writes still skip
readback, and occupied logical content addresses still return their body for
caller validation rather than requiring the candidate's physical encoding.

The admission token cancels pending admission, response headers, streamed
body reads and pending listings without retrying the cancellation.

## Read transport and admission

`ReadProgress` observes physical origin response-body consumption through
`ReadAdmission::received`, independently of `bytes` budget reservations. It
counts partial failures, rejected chunks and repeated bytes in resumed ranges;
headers, connection setup, local files and cache copies do not contribute.

Counters are explicitly shared by their caller and use a bounded coalescing
channel. Attaching observation preserves existing cancellation and admission.
Managed HTTP gateways report the same receipts through `read_transport`.

`read_prefix_target_identity` supplies resolved target proof only when every
read under the requested prefix uses the bound transport. Overlapping scoped
read or staging routes disable that proof: a routed child can otherwise make
LIST and GET observe different stores with coincident ETags. Disjoint payload
routes and admission/observation wrappers preserve the prefix's proof.

`Store::with_verified_read_cache` attaches a bounded, process-local
`VerifiedReadCache` that clones share. Origin `read_verified` reads,
`read_retained`, and caller-paired `reuse_verified`/`verify_and_retain` key
entries by store instance, bound transport target, path and exact range of at
most 64 KiB. Routed and staged prefixes are never retained.

Direct protocol v2 fetches also enable `with_local_capsules` for the selected
repository. The [cache adapter](../../crab-cache-store/src/capsule_control.rs)
opens one local history file on demand. It batches up to 65,536 exact
immutable capsule ranges or 64 MiB including their keys, subject to the
local cache budget. Each key binds the selected physical target, authority
namespace, path and byte offsets. CDN routes retain their own viewer checks.

Each new fetch still reads current authority and obtains read admission.
Every hit runs the caller's verifier again. A missing or rejected entry
falls back to the provider. After successful serving, a changed batch can
replace the previous file. Concurrent fills may lose cache hits. They
cannot publish a ref or supply its version token.
Retained bytes can outlive the origin object, so strict presence proofs use
`without_cdn_route`, which drops both edge routes and retention.

`read_retained_body` uses the same byte budget and 64 KiB entry limit for
complete GETs with fresh listing proof. These entries have a separate
authority scope and retain both provider receipt fields. The caller checks
listed size and identity on warm and cold reads.

Only matching, verified
bodies enter retention. Strict origin reads, CDN routes and unbound targets
bypass it. A receipt from retention cannot authorize a conditional write.

### Keep copies on the local disk

A Git push reads a page of a checkpoint to learn which page it needs next. Each of
these small reads would wait for the origin, one after the other.
[`Store::with_local_blocks`](../src/store/local_blocks.rs) attaches a bounded file with
copies of immutable objects. Clones of the store share it.

| Read or write | What the copies do |
| --- | --- |
| `range_get_immutable` of up to 1 MiB | Load whole blocks of 256 KiB, so later reads find the neighbours |
| `range_get_immutable` of more | Answer only if they have all of it, and load nothing. If the caller's [`ReadAdmission::wants_copies`](../src/read_admission.rs) says so, load up to 8 MiB |
| `load_local_blocks` | Load the named ranges in requests of up to 8 MiB, before anyone reads them |
| `put_direct_capsule` | After verification, queue a copy for bodies up to 256 KiB if read-ahead has room. Wait for larger copies |
| `retain_local_blocks` | Wait for the local copy of an eligible body uploaded another way |

- Readers of the same blocks share one load, also one that brings more than they need.
  If the one that loads gives up, the next one takes over. It reads its own range instead
  if the load was longer than that.
- Each reader pays its byte budget for its own range. A load counts as one request, and
  its neighbours cost nobody's budget.
- Every 4 KiB have a checksum in memory. A damaged part is read from the origin again.
- `drop_local_blocks` forgets a range whose content failed the caller's check.
  `verify_and_retain` does so by itself.
- A read block stays longer than one that nobody came back to, so a scan doesn't drive
  out what every push needs.
- A queued upload copy holds one of the 64 read-ahead slots until the disk worker
  finishes. A reader that arrives first can still fetch the bytes from the origin.
- `load_local_blocks` takes the ranges in the order of the caller. It leaves one out once
  they fill a quarter of the file together. A request brings all blocks from the first
  missing one to the last, unless most between them are there. Its loads use 16 MiB of
  memory of their own, apart from those that a reader waits for. The first of them that
  fails or takes over 10 seconds ends the others, and readers bring what is missing.

The file starts empty in each process. A copy proves neither that the origin still has
the object nor who may see it. CDN routes, routed or staged prefixes, pending objects
and `without_cdn_route` stores never use one.

Signed-range acceleration is used only when no object-store read wrapper is
required. Routed reads, loads of local copies, caller admission/cancellation, and lifecycle
observers keep the canonical transport path; direct HTTP must not bypass their policy or
accounting. Attaching a signer later does not change that choice. Explicit URL
signing remains available, and unwrapped reads retain the accelerated path.

Signed responses require one valid `Content-Range` matching the requested
offsets before any payload is exposed. Missing, ambiguous, overflowing, or
wrong-offset headers are corruption even when the body length is correct.

Signed file extraction also takes the operation cancellation token. Network and
retry waits stop cooperatively; sibling failures cancel the other downloads and
all local writers flush before return. This is a drain-on-return contract, not
permission to drop the enclosing future before removing its private destination.

`Store::with_read_admission` adds caller-owned asynchronous GET/HEAD/listing admission
after read-route configuration. The supplied policy is shared by clones and
read routes, including access through `inner()`. Crab-built cloud providers
charge HTTP attempts, listing pages and consumed response bytes.

Their body
polls retain the same admission scope, including provider range-resume requests
after response headers have returned. Other stores reserve the advertised body
size before payload polling. Both paths reject body length mismatches.

`ReadRejected` preserves the caller source and is fatal
through storage/cache/I/O wrappers. Admission and response-framing failures use
a non-retryable object_store envelope so SlateDB cannot retry them indefinitely.
The typed source remains authoritative: the Store facade still retries framing
corruption once, while admission rejection is terminal.

Each listing invocation charges one request; streaming listings defer admission
and backend construction until first poll.

Admission rejection remains latched through provider body retries, preventing
a second request from escaping an exhausted owner. Writes retain their existing
behavior.

## Private maintenance spills

`scratch::ScratchSpace` owns bounded immutable local spill files. `temporary`
selects platform temporary storage; `create` accepts an existing private parent.
It admits live bytes before creation and verifies exact length, EOF and Blake3 on reads. References cannot cross workspace identities.

Catalog maintenance uses it to replace repeated remote joins with sorted local
reductions. This does not change foreground metadata reads or provider routing.

Every blocking operation pins its directory until the worker exits, even when its
awaiting future is dropped. `close` drains those workers before removing the root;
callers retain primary validation errors while reporting cleanup failures. Drop
performs best-effort off-thread cleanup after the last owner exits. No SlateDB,
SQLite, new dependency or additional configuration is introduced by this transport.

The `test-support` `CountingObjectStore::cancel_after_put` hook arms one
cancellation after a successful PUT beneath a selected component prefix. It
leaves failed writes and unrelated keys untouched, so publication tests can
separate immutable-preparation cancellation from cancellation after visibility.

## Large immutable transfers

Large immutable Git transfers use `Store::get_parallel_stream` and
`Store::get_parallel_range_stream`: ranges larger than 512 MiB use ordered 32 MiB requests. Four active or queued
range buffers are shared across store clones, bounding internal buffering to
128 MiB. Capacity is reserved in source order and retained through ordered delivery.

HEAD captures the source size and any available identity tokens; later requests
retain those tokens, validate exact response framing, and retry complete private
ranges. Cache-only metadata may lack origin identity, so complete caller hash
verification remains mandatory when an origin response enriches that metadata.

All ranges use the normal routing, admission and observation path, including
caller-owned origin concurrency for each request through body completion.
Cancellation or dropping the stream stops pending reads; callers still verify the complete
content hash. Small ranges retain one streaming GET without an extra HEAD.

`get_immutable_bounded` applies the same transfer policy when authenticated capsule
decoders require a complete resident body. Its declared byte ceiling is checked
before allocation; small bodies retain the existing bounded single-GET retry
path. The complete returned body is caller-owned memory, separate from the
128 MiB transfer-buffer budget; callers still verify its content commitment.
