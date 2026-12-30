# Receive and install Git packs

[Back to crab-git](../README.md)

```text
Incoming pack → private quarantine → decoded objects
                       ↑
Thin base lookup → authorize access before returning bytes
```

## Incoming pack boundary

`delta::validate`, `delta::apply` and seekable-base `delta::copy` share one
instruction decoder, so metadata inspection and reconstruction enforce the same
copy ranges and output sizes. Streaming copies retain source/writer errors.
Validation does not allocate the reconstructed object; application also checks
the supplied base length and reserves output fallibly.

`pack_writer::write_pack` streams full objects through a 64 KiB input buffer
and zlib directly to the caller's writer. Its byte limit includes the pack
headers and checksum trailer; it rejects truncated or oversized object readers.

Call it on a blocking worker with caller-owned I/O deadlines and private output
that is discarded on failure. It does not validate object graphs or publish
anything. HTTP generated-object publication uses this writer, removing its
additional compressed-pack buffer; HTTP still owns in-memory input objects.

`incoming_pack::quarantine` accepts a reader, an admitted `ScratchSpace`,
explicit resource bounds, a cancellation probe and a thin-base lookup. Invoke it
on a blocking worker. Input reads and base lookups need caller-owned deadlines;
base lookup must authorize access before returning bounded object bytes. The
returned `IncomingPack` exposes exact object IDs, kinds and bytes, and removes its
private files when dropped.

### Decode a pack without storing its objects

A long history is small as deltas and large in full. The 60 MB pack of yt-dlp stands
for 2 GB of objects. So quarantine stores what the pack's entries inflate to, and not
the objects that the deltas build, unless these take 1 MiB or less together.

| Step | What memory holds |
| --- | --- |
| Decode | One chain of deltas at a time. An object leaves when its last delta is applied. Beyond 8 MiB the oldest one waits on the scratch volume |
| Check the graph | Parsed commits and tags up to 64 MiB, and trees up to 16 MiB. A large tree is read again instead, so that it doesn't displace many small ones |
| Read an object | The last 8 MiB of objects, because one read builds what the next ones need |

Every object that a read builds is compared with its ID. An unlucky order of reads
could build the same objects over and over, so reads that have built twice the size of
all objects start to store what they build.

### Scratch admission and generated objects

`ScratchAdmission` reserves the combined live bytes before private files grow;
quarantine and preparation share it, including bounded index sidecars. Its owner
retains admission on refusal and releases bytes after directory cleanup. Hosts
inject their shared disk policy; standalone and generated inputs use their
finite `ReceiveLimits` without importing host-specific dependencies.

`GeneratedObject` binds owned bytes to a collision-checked Git identity and
exposes only immutable access. `IncomingPack::from_verified_objects` takes
these objects without recomputing their identities. The published tuple-based
`from_generated_objects` entry point computes identities before using the same
bounded collector.

Both check count,
individual size, aggregate decoded bytes, and cancellation without writing and
rereading an object spool. Neither parses an object: validation does when it is
asked, and a caller that only packs its objects never pays for it. Preparation
retains a shared immutable buffer binding for each verified object and rejects
replaced or resized buffers before encoding, without repeating its
collision-checked hash.

Raw generated objects and quarantined
input retain their preparation-time hash checks. `prepare`
remains mandatory and produces the same independently readable canonical pack
and checksummed standard sidecars. Untrusted network packs retain their bounded
file-backed quarantine.

Canonical preparation uses fast zlib compression for trees, whose object IDs
compress poorly, while other kinds retain default compression. Full entries and
OFS/REF deltas retain the same Git format, identity checks, and output byte limits.

### Keep the pack that the client sent

A push keeps the client's entries byte for byte. Its deltas hold a long history in a
tenth of the room, and a small edit in a hundredth.

A thin pack has deltas whose bases only the repository holds. The stored pack refers
to such a base and declares it as an outside base. It brings a full copy of the base
instead in four cases:

- A read would apply more than seven deltas in all. Each of them can cost a read of
  another pack.
- The base builds on an object that the push itself brings. An object that comes back
  must never depend on itself.
- The reader does not tell what the base builds on.
- The pack refers to 65,536 other bases already. The footers that name them have a limit
  of 8 MiB, and every reader of the repository starts with them.

Other packs and readers have to work with a kept pack. If one breaks a rule,
quarantine stores all of its objects and preparation writes a new pack from them:

| Received pack | Problem |
| --- | --- |
| Repeats an object, or also asked the repository for it as a base | Two entries can be deltas of each other |
| Chains over 64 deltas, or more data than eight of the largest objects | A read builds every object of the chain |
| Pads an entry far beyond the size of its data | Reads limit the length of an entry |
| Uses pack version 3 | Pack joins expect version 2 |

### Generated deltas

`prepare_with_delta_bases` additionally accepts caller-proven generated-object
relationships. It writes only self-contained OFS deltas, caps chain depth and
eligible object size, falls back to full entries when a base is absent or a
delta is not smaller, and records pack offsets and entry CRCs during the one
bounded write.

Objects constructed with `GeneratedObject::append` retain their verified prefix
relationship for direct delta encoding. `delta::encode` writes the other deltas, as it
does for responses to a fetch. It compares both ends of the two versions first, and
looks for moved blocks only between the outermost changes. Reconstruction
retains exact Git delta semantics; object identities, base identities and pack
checksums remain verified.

`prepare_with_external_delta_bases` may instead encode a bounded
REF delta when the caller supplies the decoded base, its immutable object ID,
kind, and verified prior depth. Raw base identities are recomputed during
preparation; a base retained from `GeneratedObject` carries its immutable
identity proof across packs. Preparation falls back to a full entry for unknown,
mismatched, over-depth, oversized, or unprofitable candidates.

Such a prepared pack depends on the surrounding object
database; a native Git transfer must materialize that closure or repair the thin
pack with `git index-pack --fix-thin`.

Preparation emits Git v2 and reverse indexes directly, then
reopens them through the production locator to prove their checksum, pack
identity, and exact object inventory. Tests compare these artifacts byte for
byte with native `git index-pack`, repair external-base packs through native Git,
and reconstruct every object with Git.

### Thin-pack installation

Native thin-pack installation uses one private repair workspace and an explicit
destination object directory for base lookup.

`install_thin_pack_with_content_identity` takes bases only from the installed packs
that its caller names. Git adds a copy of each base that it finds, so objects of
earlier installations would change the result. The function also checks the repaired
index against the caller's exact source-plus-base OID set, names the result by its new
Blake3 hash, and verifies existing artifacts on repeat installation.

Source hashes must not name repaired bytes. Neither this
repair nor temporary base availability changes the remote selected pack set.

Git looks for the base of a delta only in the pack of that delta. Small pushes and
their merges need other packs, so two functions join such packs without decoding
their objects:

| Function | Joins | Result |
| --- | --- | --- |
| `join_thin_packs` | Files, for native Git | One thin pack, which one `git index-pack --fix-thin` completes |
| `join_packs` | Packs in memory, for a checkpoint | One pack with its sidecars, whose outside bases stay outside |

Both keep one entry of each object, and prefer entries that lead to a full object.

### Consolidate committed packs

`consolidate_committed_packs` joins the packs of a merge into one, without native Git.
The result has each object once and keeps the compressed bytes of its entry.

It checks the CRC of every source entry, including discarded ones. Intact source bodies
retain their OFS links byte for byte. Bodies that lose entries rewrite them as OID-based
REF links. Deltas can build on objects that only other packs of the repository hold.

The first source of an object supplies its entry, unless its chain of deltas

- has more than eight deltas,
- is part of a circle or builds on one, or
- leaves the union, although another source has a chain that ends in it.

The union then takes the shortest chain that its sources offer.

#### Keep chains of deltas short

A push stores a delta only if a reader of its base follows at most seven others.
Otherwise it adds a full copy of the base, which ends the chain. A merge that dropped such
copies would make chains grow with every push, until nobody can read the object.

So a merge also has to store some objects in full. `objects_to_store_whole` names them:

| Object | Without a full copy |
| --- | --- |
| Its copies build on different bases outside of the union | The merge drops all but one of its chains, and others can rely on each |
| One of a circle of deltas that nothing in the union ends | Nobody can read these objects from the merged pack |
| Its chain has more than the 64 deltas that a push may bring | Chains get longer with each merge |
| A base outside of the union, beyond those that the caller allows | The footer has no room to name all of them |

The caller reads these objects and passes a pack from `pack_full_copies` as one more
source. An object whose chain ends in some source then has such a chain in every later
merge. So every object keeps a chain of at most 7 + 64 deltas, however many pushes and
merges follow each other.

A reader starts from the newest copy, and searches for a shorter chain only beyond 128
deltas. With ordinary pushes it follows fewer than 20.

### Receive validation and publication ownership

This is an integrity boundary, not a Git publisher. It validates the complete pack
checksum, compressed streams, entry framing and delta reconstruction. Callers
use `receive_plan::validate` for object syntax, graph connectivity and exact ref
checks, then prove pointer payload dependencies and publish metadata under the
existing writer fences.

Storage credentials, canonical writes and the decision to acknowledge or reject a push
belong above this crate. HTTP push remains unavailable until those layers are
implemented.

`receive_wire` preserves command order and exact old/new SHA-1 values, limits the
command section to 1,024 refs and 1 MiB, and rejects malformed refs, duplicate
destinations and unadvertised capabilities. Call its synchronous reader on a
blocking worker with a transport deadline.

Git can ask to delete a full ref name that the advertisement lacks, for example when it
repeats a deletion whose reply was lost. `ReceiveRequest::absent` keeps these names apart
from the updates, because they change nothing. The caller checks that the refs are still
absent.

The caller must validate pack presence
and completeness, authorize writes and determine the actual publication outcome
before emitting status. An uncertain commit must fail the transport rather than
reporting a ref rejection.

Shallow pushes, certificates and push options are not advertised.
Framing alone does not enable HTTP push.

`receive_plan::GraphSource` supplies committed objects and says which of them are
proven. A trusted kind must come from a generation-bound proof of the object's
complete closure; pack/locator presence alone does not suffice. Without that proof,
validation traverses the object. Quarantine's base lookup needs the same proof,
because validation treats every returned base as proven.

`receive_plan::ReceivedGraph` keeps each parsed object and each answer for one
received pack. Pass the same value to `validate` and then to the visibility
planners. Its answers hold only for the pinned source that gave them.

| How the work stays proportional to the push | Effect |
| --- | --- |
| A received tree is compared with the tree it replaces | Only changed entries need a check |
| The source answers questions in batches | One level of the graph needs one lookup, and so do all branches of a push at old commits |
| Connectivity is checked last | A push that breaks several rules may name another rule first |
| A walk through old history reads the trees of one level together and keeps none of them | A branch from an old commit needs few round trips and little memory |
| A search for a known tip reads the next commits of every line of history together | A push of many old branches needs one round trip per step, not one per commit |

The planner checks every incoming object, supports
raw-byte tree names and external gitlinks, and rejects malformed/sortedness/mode
violations and protected `.git` aliases. It also preserves source lookup errors.

The plan applies all old-tip comparisons before reading objects, validates the
final ref namespace, requires commits for branch tips, checks ancestry when force
updates are prohibited, and peels annotated tags without changing submitted OIDs.

For a new branch, `ValidatedRefUpdates::creation_base` reports where the
introduced linear history meets the previously visible graph. A new root
history yields `BranchBase::Empty`. A merge in the introduced history or
an already visible tip provides no such proof. The traversal reuses the
verified nodes without additional storage reads. The lock check still
covers intermediate edits, including changes later reverted in the push.

The caller supplies per-ref deletion/non-fast-forward policy; Git's wire protocol
has no separate force flag. Returned pointer dependencies still require artifact
storage checks.

Recheck the pinned base under writer locks before publishing; a
validated plan alone is not an atomic commit or evidence of working HTTP push.
