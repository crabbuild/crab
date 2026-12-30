# Browse indexes and retention

Suppose you open a directory after a push. Crab may already know the
commit history while it is still calculating which commit last changed
each file. The version 1 record at `v2/browse-indexes` tracks that progress.

```text
Captured ref state → commit graph
                     ├─ optional object lookup
                     └─ path history
                         ├─ first root page only, or
                         └─ complete path attribution
```

| If the reader finds… | What it can use |
| --- | --- |
| A graph for the exact captured state | Commit history, even while path history builds |
| A verified physical lookup | Object locations after checking full pack coverage |
| A first page | Last changes for the default branch's root listing only if the commit and every row match |
| A stale record | Ignore it for this read. Resolve refs from the captured state. |

The first page lives at `manifests/first-page-<blake3>` and fits within
1 MiB. Complete path attribution replaces that page and retains the graph's
binding to the exact state, including visible per-ref transactions.

Missing indexes mean work remains. Republish unsupported experimental
records. Garbage collection (GC) keeps the published record's dependencies
even when newer refs make that record stale for queries.

See the [retention tests](../src/capsule_protocol/browse_retention_tests.rs)
for replacement, pruning and corruption cases.

## Retain authenticated history

The separate `v2/browse-retention` CAS head owns a bounded chain of
authenticated `v2/browse-roots/` captures. Maintenance records original
checkpoint, Git source and all pending capsule-run identities before advertising
replacement readiness. Ref-only visibility/catalog runs remain dependencies even
when they contain no Git pack members.

GC follows every retained capture's graph, path-state, physical pages, first
page and original source bodies; foreground reads still load only the current
bounded readiness record. An unchanged capture does not append a node.
Missing/corrupt lifetime dependencies stop GC before deletion.

A valid readiness record without lifetime ownership requires background browse
maintenance before GC; there is no scan fallback.

Full capsule fsck also authenticates the retained chain, decodes complete
graph/path-state indexes and first pages, and verifies physical-index and
original source bytes, including superseded ref-only runs. Shared captures
stream each source body once during this phase. Fsck holds the verified
lifetime/readiness capture through payload verification and the final snapshot
check.

Revalidation reads only bounded control records; valid movement requires a retry
and corruption fails validation. Mirror pointer-recipe probes do not initialize
this full maintenance workload.

## Prune superseded captures

Explicit history pruning trims superseded captures below the oldest retained
checkpoint generation only after the authoritative history CAS succeeds. Current
readiness and the newest lifetime capture remain rooted. A failed cleanup leaves
extra retention and is retried even if the history chain already has the
requested length.

Pruning is the boundary that can invalidate captures from discarded generations;
ordinary rebuilding, checkpointing and GC do not expire readers. Lifetime and
readiness records both use the version-1 baseline.

Compaction also retains replaced capsule sources independently of browse
readiness. Before publishing a replacement frontier, the ref owner CAS-publishes
a per-ref head under `v2/history/source-heads/` and authenticated source-pointer
segments under `v2/history/source-roots/`. Foreground catalog sessions stay
read-only and keep their original source ranges.

GC discovers these roots in its existing history enumeration; fsck authenticates
their original run proofs.

Fsck retains the decoded heads' CAS tokens and the pruning floor through later
data and Git checks. It rechecks mutable authority without decoding history again;
concurrent movement requests a retry, while invalid control bytes fail validation.

Explicit history pruning advances a persistent generation floor after history
CAS, trims older segments, and prevents expired publishers from restoring them.
These new lifetime records do not change capsule, checkpoint, or catalog formats.
They cover sources retired by updated publishers; backfill/rollout qualification
for previously compacted unreleased repositories remains a release gate.

## Commit graph construction

Rebuilding an immutable index
verifies the generated content identity and repairs corrupt stored bytes only
with a conditional update against the observed version, followed by readback.
This applies to graph/path-state/physical-index descriptors and bodies, not Git/Xet data.

Graph/path-state loaders admit descriptor bodies against the caller's byte
budget before buffering, then admit each layer against its authenticated size
and the remaining aggregate budget. All bodies still require hash and exact
length verification; malformed provider sizes cannot bypass the encoded-byte
ceiling. Decoded index structures require separate memory qualification.

### Build a split graph

Capsule browse construction writes split-graph descriptor version 1, with
authenticated ordinal-record and OID-directory pages and a verified positional
digest. Per-commit ancestor roots and content-addressed interval nodes share
unchanged subtrees and collapse full ordinal ranges.

Maintenance recomputes the sets from the complete verified DAG and checks their
canonical first-use layer; local page hashes alone cannot certify ancestry.

Point membership reads preserve duplicates, verify the root contains itself and
fail on missing required nodes. The caller must authorize roots against its
captured refs before using membership as a visibility proof. Experimental
descriptors with other versions are rejected.

The released manifest graph keeps its distinct binary version-1 layout; only
paged descriptors with positional identity and complete page roots enter the
capsule graph reader.

Its carry rule caps the layer directory at 32 entries even for decreasing
append batch sizes; internal page directories remain bounded.

### Continue a stored graph

An append writes the same bytes whichever way the graph before it was read.

| Function | Proves | Use it to |
| --- | --- | --- |
| `load_split_commit_graph` | Every page, the physical coverage and that all ancestor sets follow from the commits | Read, check or repair a graph |
| `open_split_commit_graph` | The hash of every layer, all commits and the positional digest | Append to a graph that an earlier pass stored |

The append to an opened graph builds the ancestor sets of the new commits only.
It decodes the stored pages that these sets refer to and fails if a set is
missing. A merge takes over the stored rows of the layers that it replaces.
So a small push no longer pays for the sets of the whole history.

### Read graph layers

`CommitGraphReader` loads only the descriptor and dependency ranges, preserves duplicate query
positions and validates selected parent ordering/corrected generations. It does
not grant ref visibility. Complete maintenance loading verifies OID/record
agreement, layer hashes, positional digest and physical byte coverage.

The released manifest producer/consumer path retains version 1 and its exact
encoding: upstream v1.0.1 through v1.2.4 publish `Manifest::commit_graph_hash` from
CLI push and read it in the remote helper. Lazy capsule readers reject that
format; maintenance may rebuild the unreleased eager browse index into pages.

Path and graph readers share the authenticated page codec and an 8-MiB/256-page
cache; each cache belongs to one immutable captured layer directory. A cached leaf
keeps its stored form, which lookups search directly, so it takes hardly more memory
than its stored bytes.

### Budget lookup waves

Lookup waves admit all requested pages before origin reads, including cache
hits. Adjacent cold pages share exact transfers of at most 64 KiB; cached pages
and unselected gaps are excluded. Each member keeps its own authenticated hash,
routing metadata and decoded-cache ownership. The transfer bound limits merging,
not individual page admission.

Warm waves avoid cold-read orchestration; existing proof-block read-ahead and
captured-source boundaries remain unchanged.

A query can need pages of every layer of an index. Path and graph readers look
into up to eight layers at a time. That sends the same requests as one layer after
the other, but a cold query waits only for the layers that it cannot read together.

`CommitGraphView` supplies the same positional queries to complete maintenance
graphs and immutable paged readers. Path-state opening binds the paged descriptor's
verified positional digest; queried records are checked through batched graph reads.
It does not hash the complete paged graph during foreground opening. The outer
capsule/ref-control capture remains a separate bounded-opening qualification gate.

### Limit the size of a graph

A graph may take 256 MiB with all its layers. The default is
`DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES`.

| Repository | Commits on all refs | Graph | First build | Memory for it |
| --- | --- | --- | --- | --- |
| yt-dlp | 24,017 | 18 MiB | 0.5 s | 130 MiB |
| redis | 52,132 | 40 MiB | 1.2 s | 260 MiB |
| Kubernetes | 165,021 | 181 MiB | 9.8 s | 1.1 GiB |

- A commit takes 0.8 to 1.1 KiB, mostly for the set of its ancestors. So the limit
  holds at least 230,000 commits.
- The table shows the graph alone. With Kubernetes a whole server took up to 2.4 GB for
  the first index. After a start it took up to 3.1 GB, because it checks the index and all
  stored objects at the same time.
- An append to a stored graph makes only the sets of the new commits. 200 more commits
  of Kubernetes take 0.1 s once the graph is open.
- A build ends as soon as its sets cannot fit, and `CommitGraphWrite::admit` checks the
  exact size before the upload. So a larger history costs its reads, but no storage and
  no unbounded memory.
- `load_split_commit_graph` makes all sets again to check them. That takes as long as
  the first build.

Releases up to v2.0.0-alpha.4 have a limit of 128 MiB. Their servers still answer from a
larger graph, because a query reads single pages. But their maintenance cannot continue
it, and their `crab fsck` calls it corrupt.

### Measure graph construction

`qualify_graph_build` measures paged graph construction on the ancestry-growth
fixtures: linear, eight branches, criss-cross merges and disconnected commits.
Run each shape at 1k/2k/4k/8k commits under `/usr/bin/time -l`; repeat samples
to compare process CPU, RSS, complete encoded index bytes and ancestry-node
counts. Its synthetic OIDs measure builder cost, not Git object integrity or
publication.

Keep results separate from real-store maintenance and foreground qualification.
From the repository root, run

```sh
cargo build -p crab-metadata --example qualify_graph_build --release --locked
/usr/bin/time -l ./target/release/examples/qualify_graph_build branches 8000
```

## Path-state pages

Path-state descriptor version 1 requires exact-name tree comparison semantics
and authenticated pages; retired descriptors are rejected. Maintenance rebuilds
completed indexes and resumable checkpoints through the existing conditional
publication path. Record, node, component and child pages have bounded
authenticated directories. Raw components are stored once per layer, with
checked component ordinals on edges.

`PathStateReader` fetches only the pages required by a point/batch query.
`load_path_state` reads complete layers instead, which verifies their hashes and
physical page coverage.

### Append without loading every layer

`open_path_state` reads the descriptor and keeps all layers in the store.
`PathStateBuild::read_stored` then prepares one append.

1. It follows the changed paths through the stored nodes and reads their pages.
   Each page proves its hash.
2. It reads a layer whole if the append merges that layer.
3. `append` builds the same layers as after a complete load. It fails if a part
   that it needs was not read.

`verify_path_state` proves the layers of an opened index, one at a time.
[Captured browse indexes](../../crab-write/docs/maintenance.md#continue-from-the-last-pass)
tells which passes do that.

### Merge layers and bound memory

An append first decides which of the last layers it merges into its own.

| Rule | Reason |
| --- | --- |
| Three layers at a time join while their bytes are at most four times all that follows them | Many small appends do not rewrite a much larger layer |
| At most 96 MiB of stored layers join, counted decoded | A merge holds them in memory, where they take about twice as much |
| The last layer always joins if the index would get more than 32 layers | Readers refuse more |

The merged layer holds the old ones one after the other, so an append gives the
same bytes as one large append. References into older layers stay as they are.

A long build works in steps. After each one, `PathStateWrite::into_index` keeps the
newest layers up to the same 96 MiB and forgets the rest. `read_stored` reads what
the next step needs of them. So memory depends on the size of a step and not on the
length of the history.

`v2.0.0-alpha.2` and later releases write this format. Maintenance rebuilds an
index that it cannot read instead of converting it.

Validated index descriptors/layers expose only immutable
accessors, so checkpoint append reuses the verified prefix instead of rescanning
all retained edges. Changed graph ordinals still require a prefix binding check.

### Admit uploads

Uploads admit the descriptor plus every retained/new layer against the intended
reader's byte limit before writing any layer; capsule and manifest builders use
their existing `max_path_state_bytes` bound. An oversized construction returns a
structured size error and cannot publish checkpoint or completion readiness.

The default bound is 1 GiB of decoded layers. A history with 24,000 commits
(yt-dlp) takes 203 MiB. One query still reads at most 256 MiB, however large its
index is. Releases up to v2.0.0-alpha.4 stop at 256 MiB, so their `crab fsck` calls
a larger index corrupt.

Path-state construction and in-memory validation need no storage feature;
encoded-layer decoding is private to storage loading and codec tests.

Current file lookup selects the protocol from the root alone: only an absent
v2 root permits v1 lookup. A missing v2 dependency remains an error, and failed
shared-session initialization can retry after that dependency is repaired.

## Browse page compression

New browse path-state, commit-graph and Git object-index pages use Zstd level 1
when the compressed payload plus its binary reference overhead is smaller. Raw
pages retain the `CRABPP01` encoding. Zstd pages use `CRABPZ01` and the same
14-byte header, followed by one compressed payload.

The reference keeps the stored size for range reads and adds the decoded size
for admission. Binary references use the high bit of the stored length to signal
the additional little-endian `u32` decoded length. JSON references include
`decoded_bytes` only for compressed pages. The page hash covers the stored bytes
and is checked before decompression.

Both encoded and decoded sizes remain bounded and cold and warm lookups charge
the same work.

Existing uncompressed indexes, retained layers and construction checkpoints
remain readable without a rewrite. Normal browse maintenance uses compression
when it publishes new pages. Upgrade every process that reads the shared
repository before a new writer publishes compressed browse indexes. To roll
back after that point, restore an uncompressed browse-index state before
starting older readers.

## Paged path attribution

Path-state descriptor version 1 authenticates bounded record, node, component
and child pages inside each immutable layer object. Canonical full loads
validate the complete physical closure; `PathStateReader` resolves selected
paths through verified ranges and a bounded parsed-page cache. Graph and ordinal
bindings are retained. GC retains the layer object and therefore every embedded
page.

See the [format and qualification
contract](../../../crab/docs/architecture/indexed-remote-reads.md#paged-path-state-format).

Path-state nodes retain deletion/type-reset ordinals and historical descendants.
A reset masks older visible values; it does not mutate prior commit roots.
`PathStateReader::changes` follows the candidate changes of one path, newest first,
for absent paths as well as visible ones. A covering reset may nominate a
never-existing descendant; raw tree comparison must decide whether that candidate
actually changed the requested path.

Uploads of a commit graph, path state or object index keep a [local
copy](../../crab-storage/docs/transport.md#keep-copies-on-the-local-disk) if the store
has room for them. A process that did not write them can load what `files` and
`body_path` name. Pages are verified in the same way, wherever they come from.

Full loads, resumable construction, compaction and maintenance scans retain
markers. Unsupported experimental descriptors have no alternate codec.

[Back to `crab-metadata`](../README.md)
