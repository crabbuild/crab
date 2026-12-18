# Faster Git reads and transfers on Crab Server

Design and implementation · 2026-12-18 · source baseline `7c59d4ff416`

Crab Server uses short, bounded admission for Git discovery and shares
directory metadata between the UI and hosted CLI. The changes require
no storage migration. See the [initial RustFS comparison](../benchmarks/hosted-git-rustfs.md)
and [release measurements](../benchmarks/hosted-git-release-rustfs.md)
for results and limits. Generated pack reuse and changes to push
acknowledgement remain proposals.

## Which requests reach the server?

| Client | Entry point | Work shared with other clients |
| --- | --- | --- |
| Repository UI | [Native repository API](../../../crates/crab-server/src/api/mod.rs) | Pinned snapshot, directory, preview, history, comparison and attribution |
| `crab repo read-dir` and `read-file` | [Hosted CLI](../../../crates/crab-cli/src/cmd/hosted/browse.rs) → [hosted API](../../../crates/crab-server/src/github/discovery.rs) | Re-enters the native tree or blob route with the expected UUID. Checks the target again after dispatch |
| Git and hosted Crab clone, pull and push | [HTTPS Git and LFS](../../../crates/crab-server/src/git/mod.rs) | Credentialed Git transport. [Pull](https://git-scm.com/docs/git-pull) fetches from the server and integrates locally |
| Direct `crab://` remote | [Remote helper](../../../crates/crab-cli/src/git/remote_helper.rs) | Talks to storage directly. Shared reader and planner improvements can help. Server memory cannot |

The [server manifest](../../../crates/crab-server/Cargo.toml) depends directly
on the Git, read, storage, metadata, remote and write crates. The [Rust SDK
client](../../../crates/crab-sdk/src/client/mod.rs) uses the same
`open_git_view_from_root` and `git_repository_from_store` machinery as the
[server repository](../../../crates/crab-server/src/repository/mod.rs).
Adopting the public client would add no new cache. Its opening path also
loads optional browse indexes, which native Git deliberately avoids.

## Where a request spends time

```mermaid
flowchart LR
    A[UI, hosted CLI, Git] --> B[Ingress and grants]
    B --> C[Repository owner]
    C --> D[Capture or reuse a pinned view]
    C --> E[Receive and validate]
    D --> F[Verified reader and memory caches]
    D -->|Matching attribution| G[(Repository Cell)]
    F -->|Missing bytes| H[(Object storage)]
    D -->|Fresh ref capture| H
    E -->|Stage data| H
    E -->|Decide under owner epoch| G
    E -->|Materialize decided refs| H
    H --> I[Background indexer]
    I -->|Promote verified epoch| G
    J[Direct Crab remote] --> K[(Separate storage prefix)]
```

1. [HTTP admission](../../../crates/crab-server/src/server/http/boundary.rs)
   resolves the repository, credentials and grants. In a fleet, [owner
   dispatch](../../../crates/crab-server/src/server/http/owner.rs) confirms the
   Repository Cell owner by UUID. A remote owner rechecks the epoch, UUID and
   access over private mTLS. The ingress node relays the stream. This already
   concentrates reads of a hot repository on one node. More nodes can serve
   more repositories while one busy repository still saturates its owner.
2. [Capsule capture](../../../crates/crab-metadata/src/capsule_protocol/store.rs)
   reads `v2/root`, including symbolic HEAD and compacted state. Independently
   mutable `v2/refs/heads` records and transaction activations determine
   visible tips. A full capture compares inventories before and after loading
   heads and resolving activations. It retries on change. A strong listed
   identity can save a head GET. Activations still need fresh resolution.
   [Selected-ref reads](../../../crates/crab-read/src/capsule_protocol/mod.rs)
   avoid enumerating unrelated refs when the exact names are known.
3. Browsing checks `v2/browse-indexes` alongside capture. The owner retains
   a pinned reader for a two-second probe window, with separate origin and
   optional CDN readers. Local invalidation forces another probe. An unchanged
   state digest **and** matching indexes permit reader reuse. A ref can move
   with the same root ETag, and a new index can arrive without a ref change.
   Conditional previews and blobs revalidate immediately before using a
   validator. Native Git and mutation validation open fresh views.
4. A [revision lookup](../../../crates/crab-remote-git/src/repository.rs)
   resolves a ref or proves a commit reachable using the graph or a bounded
   walk. The [reader](../../../crates/crab-remote-git/src/reader/mod.rs)
   finds OIDs through authenticated locator pages or captured pack indexes.
   It reads ranges from immutable capsule runs or pack layers, follows delta
   bases, verifies entry integrity and checks reconstructed object IDs.
   Cold metadata inspection can still read a complete compressed entry.

### Browse work after capture

| Operation | Current behavior | Next optimization to measure |
| --- | --- | --- |
| Browser refs | Returns generation, pack count, HEAD, unborn state, targets and peeled tags from the opened repository | Reuse the pinned reader. A ref-only replacement must still supply accurate pack count and generation |
| Directory | [The UI](../../../packages/ui/src/features/repository/browse.tsx) requests 100 entries. [The handler](../../../crates/crab-server/src/api/query.rs) calls `list_directory_content` once and reuses per-OID metadata | Compare cold reads on publications with and without exact locator size proofs |
| Last change per entry | The UI requests attribution after the tree. The handler lists the page again. It uses the matching Cell projection, canonical path state, or the verified early root page. Pending work can return 202 | Reuse the directory page. Include ready attribution opportunistically only if first paint stays independent of indexing |
| Preview and raw blob | [ETags and ranges](../../../crates/crab-server/src/api/revalidation.rs) follow authorized path resolution. Preview omits Git bodies above 1 MiB. Raw Git bytes may be a pointer | Share verified metadata. Preserve separate representation validators. A cold range can require full Git object verification |
| Log, path history, blame, comparison, PRs | Graph and path-state indexes accelerate supported queries. Blame shares producers. Comparisons can require two authorized repositories | Measure history without indexes and repeated base/head comparisons separately. Recheck both grants and tips |
| Find file, code search | Filename search recursively lists the pinned tree before ranking. [Code search](../../../crates/crab-server/src/repository/code_index/mod.rs) has a separate default-tree index | Test a bounded path index for repeated filename searches. Verify completeness for symlinks, gitlinks and raw paths before reuse |
| Archive, LFS and Xet | Archives enumerate requested content. LFS batch, object, lock and Xet transfer routes handle payloads separately from Git pointers | Isolate bandwidth and disk admission. Use verified large-object streaming and the existing optional CDN/LFS cache |

### Git transport and writes

- **Discovery.** Upload-pack discovery advertises protocol v2 capabilities.
  The POST handler parses under a local permit. Probes return without
  Git storage access. `ls-refs` and receive advertisements read a fresh
  reference view. Import fetches use their pinned capture. Fetch takes
  a deployment transfer ticket before opening the full reader.
- **Clone and incremental fetch.** The server checks wants against visible
  refs, negotiates haves and shallow boundaries and applies filters. The
  [planner](../../../crates/crab-read/src/upload_pack.rs) selects the object
  set or delegates eligible long walks to native Git. The [pack generator](../../../crates/crab-remote-git/src/pack.rs)
  can reuse an exact source pack or build a selected pack with permitted
  thin bases. Native negotiation stages verified source inventory locally.
  HTTP sends sideband data, flush and EOF. Time to first pack byte can include
  source download and repacking even though delivery streams.
- **Push.** [Receive](../../../crates/crab-server/src/git/receive/mod.rs)
  stages bounded input on disk. [Publication](../../../crates/crab-server/src/git/receive/publish.rs)
  acquires ref leases, namespace protection where needed and GC fences. It
  reopens the authoritative view, validates updates and incoming objects,
  proves pointer dependencies, stages immutable data and rechecks policy.
  The [owner fence](../../../crates/crab-server/src/git/receive/fence.rs)
  pins recovery in both GC domains. The [Repository Cell](../../../crates/crab-server/src/cells/repository/git_publication.rs)
  decides the exact update at the admitted epoch. [crab-write](../../../crates/crab-write/src/capsule_protocol/mod.rs)
  then materializes provider visibility. Recovery resolves interrupted
  decisions and receipts. A pending decision cannot be served as a visible ref.
- **After visibility.** Normal receive invalidates the local probe, awaits
  a readiness reopen and schedules maintenance before reporting success.
  A failed readiness check cannot undo the commit. Projection completion
  is asynchronous. File edits, branch and tag changes, PR merges, fork
  sync and mirror updates also need correct invalidation and recovery.

## What belongs on a hot repository owner?

| Location | Existing responsibility | Proposed scope |
| --- | --- | --- |
| Repository Cell | Durable publication decisions, recovery and collaboration. Each [browse epoch](../../../crates/crab-server/docs/browse-projection.md) has its own refs and shares immutable layers of commit summaries and attribution state | Keep derived data small and rebuildable. Consider a bounded default-branch directory projection only if measured restart or takeover cost justifies new Cell writes |
| Owner process | Shared [Git runtime](../../../crates/crab-remote-git/src/runtime/mod.rs) caches verified objects, parsed commits, tags, trees and blob metadata, pack indexes, 4 KiB windows, blame and exact misses. [Storage root](../../../crates/crab-server/src/storage_root.rs) separately retains up to 64 MiB of verified read units | Measure reuse across directory pages. Share concurrent fills. Bound retained bytes globally with fair per-repository admission |
| Owner disk | Staging and optional LFS cache | Admit repeatedly used verified pack ranges or source packs only after measuring memory misses. Reserve receive space first. Eviction and owner loss must be harmless |
| Object store and optional CDN | Origin holds Git data and visibility records. The CDN can serve eligible immutable bytes | Reuse existing generated-pack storage for eligible repeated clones. Keep pack and blob bytes outside replicated Cell transactions |

The [server budget](../../../crates/crab-server/src/server/capacity.rs) limits
the Git runtime's cache maps to at most one eighth of effective process memory,
capped at the runtime defaults. The storage cache, code index, Cellar and
in-flight transfers have separate costs. Retain hot metadata within an
accounted budget shared across repositories. Do not allocate a fixed cache
for every catalog entry.

### Cache correctness and lifetime

- Check current identity, access, owner and revision visibility before reuse.
  Never cache credentials, grants or owner proofs across requests. Keep
  source-bound results and misses scoped to the captured state. A locator hit
  alone grants no access.
- Start with existing snapshot-scoped keys. If pushes evict too much useful
  work, trial a separate key for verified immutable bytes only. Bind repository
  UUID, physical origin, placement, object format and content identity. Require
  membership in the new capture and recheck integrity. Keep mode and parser
  version in classification keys. Bind directory pages to the tree, raw path,
  page boundary and limit. Rebuild commit wrappers and signed cursors per
  request. Attribution also needs the commit and exact source token.
- Charge logical work, response bytes and deadlines on hits. One cancelled
  waiter must not cancel shared work still needed by others. Never retain
  request credentials, permits or cancellation tokens in a cached reader.
- Rank recent **foreground** reuse and avoided origin work in memory. Exclude
  maintenance scans from popularity. On a proven publication to an active
  repository, warm only the changed tip, root page and frequently requested
  paths within spare capacity. Cancel superseded warming, stop under pressure
  and let idle entries expire. Avoid a per-hit Cell write or polling loop.

### When could the Cell answer refs without listing storage?

Today's [projection](../../../crates/crab-server/src/repository/projection.rs)
can lag a successful push. A direct bucket writer can also change refs outside
the [managed decision protocol](../../../crates/crab-server/docs/cellar-architecture.md).
Serving `git_projection_refs` as live discovery would miss such changes.

Browse [already shares fresh probes](../../../crates/crab-server/src/repository/tests/browse.rs)
when several callers arrive before the probe begins. Test this rule for
concurrent Git discovery requests on one owner. A strict reader arriving
during a probe needs a new one. Keep the pinned import view and scoped
visibility separate. Measure time queued behind the browse reader mutex
during cold rebuilds.

Eliminating full inventory probes would require an explicit managed-only
writer contract enforced at storage. A future exact ref index could advance
as part of materialization acknowledgement, tracking the ref epoch, HEAD,
peeled targets, deletions and atomic transaction identity. Pending decisions,
restore, owner takeover and root transitions would require reconciliation
before serving from that index. Prove coverage for every writer and reader
before changing visibility authority. Keep this outside the first cache work.

### When one repository saturates its owner

Measure the limiting resource first. A warm cache saves origin work but every
relayed pack still crosses the owner's network interface. Compare local and
forwarded requests with identical contents. For browser downloads, measure
the [existing exact-commit delivery path](../../../crates/crab-server/src/api/artifact_content/delivery.rs)
before changing Git transport. Its viewer ticket is specific to that surface.

If a single repository remains CPU-bound after pack reuse, the next experiment
is to delegate **only** verified pack assembly. The owner would select the exact
authorized objects, pin the source, bound the worker's inputs and verify the
output against that selection before delivery. Keep negotiation, current
access, admission, accounting and publication on the owner. Test cancellation,
worker loss and epoch changes. This can save CPU but cannot remove the
owner's delivery bandwidth limit. Direct client delivery would require a
separate protocol and authorization design.

## Implemented changes

1. **Ref discovery.** [Server Git](../../../crates/crab-server/src/git/mod.rs)
   shares a validated reference map with receive advertisement. Scoped
   discovery and fetch still check both ref name and target. [Metrics](../../../crates/crab-server/src/metrics/git.rs)
   expose cache events by operation, class and outcome.
2. **Directory metadata.** The [reader](../../../crates/crab-remote-git/src/operation/directory.rs)
   batches unique missing objects in groups of up to 256. Proven blob sizes
   skip descriptor reads. Other objects require the packed CRC and delta
   chain. Only pointer-sized candidates require reconstructed bytes.
   The reader separates candidates across packs and gaps containing a
   complete 4 KiB window to limit reads of unrelated data on sparse pages.
   A cold descriptor miss can fill adjacent required windows in the
   same 64 KiB block when the read budget permits.
   Cached representation facts share the parsed LRU. The selected mode
   and current literal catalog determine the final classification.
3. **Admission.** Four local slots bound probes, command parsing and receive
   advertisements. Pack transfers still use the four [deployment tickets](../../../crates/crab-server/src/transfer_admission.rs).
   Browser [interactive capacity](../../../crates/crab-server/src/api/read_admission.rs)
   remains independent. Test small fetch and push fairness under concurrent
   clones before changing the transfer limit.
4. **Hosted tree and blob reads.** [Hosted browse](../../../crates/crab-server/src/github/discovery.rs)
   uses the exact repository grant from ingress. It pins the UUID for
   native dispatch and rechecks the name, UUID and current membership
   before responding. This removes two full repository listings per call.

## Follow-up proposals

1. **Reuse expensive, identical clones.** Start with self-contained no-have
   responses. Bind exact visible scope, snapshot, wants, filter, depth,
   shallow boundary and output policy. Reuse [existing artifact verification
   and GC](../../../crates/crab-remote-git/REFERENCE.md) and supply producer
   lease coordination. Keep admission for producers independent of waiting
   clients. Keep incremental negotiation request-local. Never concatenate
   several direct-install packs into one HTTP packfile.
2. **Shorten push acknowledgement.** Measure lease, validation, upload,
   decision, provider visibility, receipt and readiness time separately.
   Test moving the post-commit readiness reopen into a shared worker if
   immediate invalidation and read-after-push still hold. Keep recovery,
   authorization, durability and dependency proof on the publication path.
   Measure checkpoint stalls separately. The [maintenance thresholds](../../../crates/crab-server/src/repository/maintenance.rs)
   are 32 capsules for background work and 56 for foreground intervention.
   The Cell currently accepts only one distinct pending Git decision per
   repository. Measure contention on disjoint refs as well as same-ref
   pushes. Concurrency changes to this protocol need separate recovery proof.

## Cost and acceptance

These examples estimate provider work. Latency needs separate measurement.

- A stable full inventory spanning **P** provider pages needs **2P** LISTs
  per probe before retries. For one and ten pages that is 2 and 20 LISTs.
  At one ordinary probe every two seconds for a continuously busy reader,
  that is about 3,600 and 36,000 LISTs per hour. Add root and index GETs,
  unidentified or changed heads, activations, conditional reads, retries and
  other readers separately. Ref-only discovery avoids reader setup but still
  pays for a complete inventory when advertising all refs.
- The baseline made 100 path-based metadata calls for a 100-file page. With 20 unique
  OIDs, batch at most 20 distinct object inspections before delta dependencies
  and mode-specific classification. These are not necessarily 20 physical
  GETs. Measure actual coalescing and cache hits. No new per-file HEADs,
  persistent writes on a read hit or idle warming requests.
- For repeated clones, compare saved origin bytes and repack CPU with cache
  lookup, producer coordination, artifact PUTs, retained byte-hours and GC
  LIST/DELETE work. A cached pack still costs delivery bandwidth. Skip
  persistence when requests rarely repeat or exact source reuse is cheaper.

### Regression fixtures

At the source baseline, 28 focused tests passed locally across
`crab-remote-git` (16), `crab-metadata` (4) and `crab-read` (8).
The single-ref fixture observed one successful GET and two LISTs with
no capsule payload read. The concurrent blob fixture observed fewer than
16 pack GETs for 16 readers and zero for the subsequent warm read.
Both isolate storage work below HTTP. Neither measures fleet throughput.

| Question | Existing proof to extend |
| --- | --- |
| Can a warm ref view miss an activation? | [Ref capture tests](../../../crates/crab-metadata/src/capsule_protocol/store_ref_capture_checkpoint_cache_tests.rs) cover fresh activations, changes of physical target, restore and weak provider identities. [Read tests](../../../crates/crab-read/src/capsule_protocol/tests.rs) distinguish selected and full captures |
| Does a hot blob still incur pack reads? | [Remote Git fixtures](../../../crates/crab-remote-git/tests/remote_repository.rs) count pack GETs for 16 concurrent readers and a repeat read. They also check cache corruption, exact pack reuse, cancellation and caller budgets |
| What if a push or an index publication races a cached read? | [Repository tests](../../../crates/crab-server/src/repository/tests/mod.rs) change refs with a stable root ETag. [Projection probes](../../../crates/crab-server/src/repository/projection_probes_tests.rs) change indexes at the same Git state |
| Can another replica use all transfer slots? | [Admission tests](../../../crates/crab-server/src/transfer_admission_tests.rs) check independent instances against the same slot inventory and release |
| Can a retry publish twice? | [Receive fault tests](../../../crates/crab-server/src/git/receive/tests/faults.rs) replay wire requests and recover confirmed publication from a receipt |

### End-to-end qualification

Run paired cold, warm, post-push and owner-handoff trials on small and large
histories, wide trees and many refs. Compare one hot repository with many
independent repositories at 1, 4, 16 and 64 clients. Include idle time and
mixed clone, LFS, push and interactive reads. Record successful operations/s,
rejections, p50/p95/p99, first byte and completion, CPU, RSS, disk, Cell
transaction and LTX bytes, and provider calls and bytes by operation. Separate
ingress, access checks, owner forwarding, admission, capture, query, encoding
and body transfer. Report client latency as well as Server-Timing.

Gate each change on Git object and ref parity, strict fsck after clone and
fetch, push followed by immediate reads, revocation, ref deletion/recreation,
unchanged-root ref changes, multi-ref activation, owner failure between
decision and visibility, cancellation, corrupt cache entries and concurrent
GC. Reject improvements that increase errors or move work into unbounded
background indexing. Use the [existing qualification plan](indexed-remote-reads.md)
and [prior RustFS evidence](../benchmarks/v2-read-hardening-rustfs-2026-11-19.md)
as a starting point. Earlier measurements do not establish current cloud
latency or throughput.
