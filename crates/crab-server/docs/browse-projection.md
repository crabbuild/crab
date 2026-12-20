# Git browse projection, format 2

Format 2 keys the browse projection by immutable path-state layer. It replaced
an earlier epoch-keyed format-2 layout in a hard cutover. That layout was never
shipped and has no users, so nothing migrates from it. `cells
prepare-projection-state` still converts format-1 Cells. Development Cells that
hold the earlier format-2 tables must be recreated.

## Why

The browse projection answers `tree-attribution` (last commit per path) from
the Repository Cell. The earlier layout copied the whole path-state index into
a new epoch after every push.

On ripgrep (2,289 commits) one push rewrote about
144,000 rows: 127,000 edges, 12,000 nodes, 2,300 commits and 2,300 roots. That
was 82-83 MB of LTX in 255-285 Cell transactions, each costing one LTX PUT and
one `own.json` GET, even when the push added one commit.

Path-state is already incremental. A push appends one immutable layer, and
size-tiered compaction rewrites only a suffix of layers (fan-in 4, at most 32
layers). Format 2 mirrors those layers in the Cell, so a push imports only the
layers the Cell does not already hold.

```text
Before push      A   B   C
After push       A   B   C   D     import D
After compaction A   B   E         import E for the merged suffix
```

## Path-state recap

Source: `crates/crab-metadata/src/path_state/mod.rs`.

- A descriptor lists layers in order. Each `PathStateLayerRef` has a content
  hash, `base_ordinal`, `commit_count` and `node_count`. Layer `p` starts at
  the sum of the earlier layers' commit counts.
- A node reference is `(layer position, index)`. A child is in the same layer
  with a smaller index, or in an earlier layer. A commit record's root is in
  its own layer or an earlier one.
- A commit adds one node per changed path component, from the root to each
  changed entry. Each new directory node lists all of its entries, so its
  unchanged entries become edges into earlier layers.
- Node values are global commit ordinals, so a layer's meaning depends on
  every layer before it. The same bytes after a different prefix can mean
  something else.
- Appends keep earlier layer references. Compaction replaces only a suffix of
  similar-sized layers, so the prefix before it keeps its hashes.

## Identity

A projected layer is identified by its chain: `(parent_layer_id, layer_hash)`,
where `parent_layer_id` is the projected layer at the previous position (`0`
for position 0). Equal chains are equal prefixes, so equal bytes have equal
meaning. Positions are resolved to `layer_id`s at import time, which is stable
because a layer's prefix never changes.

An epoch is one source identity, its refs, and an ordered list of layers. A
push creates a new epoch that shares every unchanged layer with the previous
one. Promotion only moves the ready pointer.

## Tables

Source: `crates/crab-server/src/cells/repository/projection/schema.sql`. All
tables are `STRICT`; row tables are `WITHOUT ROWID`.

| Table | Key | Holds |
| --- | --- | --- |
| `git_projection_epochs` | `epoch_id` | Source identity and state: `building`, `ready`, `superseded` or `collecting`. Unique `source_token` among non-collecting epochs. |
| `git_projection_state` | singleton | Ready epoch pointer and probe state. |
| `git_projection_refs` | `(epoch_id, name)` | Refs of one epoch, read by search heads and pull rollups. |
| `git_projection_layers` | `layer_id` | `parent_layer_id` (`0` = none), `layer_hash`, `base_ordinal`, `commit_count`, `node_count`, state `importing`, `ready` or `collecting`. Unique `(parent_layer_id, layer_hash)` among non-collecting layers; indexed by `parent_layer_id`. |
| `git_projection_epoch_layers` | `(epoch_id, position)` | Epoch membership, at most 32 rows per epoch. Indexed by `(layer_id, epoch_id)`. |
| `git_projection_commits` | `(layer_id, ordinal)` | Commit summary and root `(root_layer, root_node)`. Indexed by `commit_oid`. |
| `git_projection_nodes` | `(layer_id, node)` | `last_change_ordinal`. |
| `git_projection_edges` | `(layer_id, node, component)` | Child `(child_layer, child_node)`. |

Keys are increasing integers, so imports append at the right edge of each
B-tree. The earlier layout keyed nodes by random 32-byte hashes, which dirtied
pages across the whole tree in every transaction.

Foreign keys point only to owners: row tables to `git_projection_layers`,
membership to both owners, refs to epochs. Every check then uses a primary-key
prefix or the membership `layer_id` index.

There are deliberately no foreign
keys from `child_layer` or `root_layer` to nodes. Without an index on those
columns, SQLite would scan every edge to check each deleted node. Write-time
validation and sealing protect those references instead (see below).

## Build protocol

`ApplyProjectionBatch` carries `operation`, `epoch_id`, the source identity and
a JSON payload. Every operation except `BEGIN` and `COLLECT` requires a
`building` epoch with the same source token. Operation numbers 4 and 5 are
unused.

| Op | Payload | Effect | Reply |
| --- | --- | --- | --- |
| `BEGIN` (1) | Descriptor layers: hash, base ordinal, commit and node counts | A ready epoch with this source becomes the ready pointer and nothing is built. A building one resumes after its membership is checked against the payload. Otherwise building epochs of other sources are superseded, a new epoch is allocated, and each position resolves to an existing non-collecting layer or a new `importing` layer. | `Ready { pending }`, or `Building` with the epoch and `(layer_id, ready)` per position |
| `REFS` (2) | At most 256 ref rows | Idempotent ref inserts. | `Applied` |
| `LAYER` (3) | `layer_id`; at most 256 nodes, 256 commits and 2,048 edges; optional seal | Idempotent row inserts into an `importing` member layer. A seal marks the layer `ready` (see below). | `Applied` |
| `PROMOTE` (6) | none | Requires every member layer `ready`, publishes the epoch, then runs one collection step. | `Ready { pending }` |
| `SUPERSEDE` (7) | none | Retires a building epoch. | `Applied` |
| `COLLECT` (8) | none | One bounded collection step. | `Collected { pending }` |
| `PROMOTE_WITH_REFS` (9) | At most 256 ref rows | Insert the last refs and promote in one transaction. A failed seal check rolls back the refs. | `Ready { pending }` |

`pending` reports whether retired rows remain, so the builder knows whether to
send `COLLECT` without another state read.

The builder (`crates/crab-server/src/repository/projection.rs`):

1. Reads the projection state. When the ready source token already matches,
   it only resumes pending collection.
2. Loads the commit graph and `PathStateReader` for a non-empty repository.
3. Sends `BEGIN` with the descriptor layers.
4. Sends refs in batches of 128, reserving the last batch for promotion.
5. For each position that is not ready, scans only that layer
   (`PathStateReader::scan(store, graph, p..p + 1)`) and streams its nodes,
   edges and commits into `LAYER` batches. Batches also stay under 640 KiB of
   JSON. The last batch carries the seal with the streamed counts.
6. Rechecks the object-store snapshot. It sends `SUPERSEDE` if the source
   moved. Otherwise it sends `PROMOTE_WITH_REFS` or, for an empty ref set,
   `PROMOTE`. A separate operation number prevents an older peer from
   ignoring the final refs when it promotes an epoch.
7. Sends `COLLECT` while the last reply reports pending work.

Rows within a layer may arrive in any order and any batch split: validation
checks references against declared counts, not against rows already present.

## Validation and integrity

Rows are a deterministic function of verified layer bytes and their chain, so
inserts use `INSERT OR IGNORE`. A crashed or superseded import is completed by
re-importing the whole layer.

Each `LAYER` batch loads the epoch's membership (at most 32 rows) once and
checks:

- the layer is a member of the building epoch and is not yet `ready`;
- `node < node_count`, and `base_ordinal <= ordinal < base_ordinal + commit_count`;
- `last_change_ordinal` is below the end of the layer's ordinal range;
- every `child_layer` and `root_layer` is a member at the same or an earlier
  position, and the node index is below that layer's `node_count`. A
  same-layer child needs a smaller index than its parent;
- an edge component is non-empty and contains no `/` or NUL byte, and a commit
  OID has 20 bytes.

The seal proves completeness. Its commit and node counts must equal the
layer's declared counts, and the rows held must equal the sealed counts,
including the streamed edge count. The primary keys and range checks above
mean equal counts imply every index is present.

Sealing also requires the
previous member layer to be `ready`, so a ready layer always has ready
ancestors. Every reference in a ready layer therefore resolves, without
cross-layer foreign keys.

## Reads

`GetProjectionAttribution` answers only when the ready epoch's source token
equals the request's token; otherwise `indexing`.

It loads the epoch's layers
once, finds the start commit with the `commit_oid` index joined to membership
(`stale` if absent), walks edges with primary-key lookups from the root, reads
the node's `last_change_ordinal`, and finds the commit summary in the layer
whose ordinal range contains it. A missing row reports `corrupt`. Deleted
paths' reset values stay canonical-only.

## Collection

Source: `collect` in
`crates/crab-server/src/cells/repository/projection/mutation.rs`.

The kept set is: the ready pointer, the two most recently verified ready
epochs, and all building epochs. A collection step spends a budget of 2,048
row deletions, by full primary key, across as many retired owners as it
reaches. That is no more rows than one `LAYER` batch may insert, so collection
holds the Cell no longer than an import does.

1. Epochs first. An epoch outside the kept set is marked `collecting`. Its
   refs drain, then its membership rows, then the epoch row is deleted.
2. Then layers. A layer can be collected when no membership row names it and
   no layer has it as its parent, so children go first. It is marked
   `collecting`, then its edges, commits and nodes drain in that order, then
   the layer row is deleted.

A step ends when the budget is spent or nothing is retired. A one-commit push
retires one epoch, which usually fits in the `PROMOTE` transaction.

Invariants:

- Never revive collecting data. Chain resolution and the unique indexes skip
  `collecting` rows, so `BEGIN` creates a fresh layer or epoch instead.
- Never traverse the attribution graph. The epoch, membership and parent
  pointers decide reachability, and row deletion is range work.
- Owner rows are deleted only after their dependents. This makes
  `MAX(id) + 1` allocation safe even if an id is reused.
- After compaction, the retired suffix is collected children-first once the
  epochs that used it leave the kept set.
- Reconciling an unchanged source writes nothing unless cleanup is pending.

## Cost model

| Push | Earlier layout | Format 2 |
| --- | --- | --- |
| One new commit | About 144,000 rows, 82-83 MB of LTX, 255-285 transactions on ripgrep | One layer: one commit, one node per changed path component, one edge per entry of each changed directory. Up to 128 refs and a single layer batch need three transactions, `BEGIN`, `LAYER` and `PROMOTE_WITH_REFS` including the first collection step. |
| Compaction | Same as above | Re-imports the compacted layer only, then collects the retired suffix. |
| Unchanged source | One state read | One state read |

Measured on ripgrep with one debug node, local RustFS and an S3 metering
proxy, until maintenance settled: a one-commit push to the default branch made
18 Repository Cell writes and 0.2 MB of LTX, against 263 writes and 83 MB with
the earlier layout.

A new branch made 24 writes and 0.2 MB, against 308 and
95 MB. Over the whole run, which also imports the history in 17 pushes,
Repository Cell LTX fell from 2,565 writes and 488 MB to 448 writes and 25 MB.

Refs are still copied per epoch. Repositories with many refs pay that cost on
each rebuild. The [maintenance scheduler](../DESIGN.md#keep-readiness-separate-from-acceptance)
can combine successive moves of existing personal branches into one rebuild.
This trades up to 30 seconds of scheduling delay for fewer index and Cell
writes during a burst. Explicit repairs can wake the waiting job.

## Tests

- `crates/crab-metadata/src/path_state/reader/scan.rs`: scanning only the last layer
  reproduces that layer's rows with one read.
- `crates/crab-server/src/cells/repository/projection/tests.rs`: epochs
  share layers; imports reject foreign references and incomplete seals;
  collection is bounded, resumes after restart and never revives a collecting
  layer.
- `crates/crab-server/src/repository/tests/browse.rs`: a push through real
  maintenance sends exactly the rows of the layer it appended, and HTTP
  attribution resolves through the shared layer.
- `crates/crab-server/src/repository/projection_probes_tests.rs`: unchanged
  reconciliation publishes no mutation.
