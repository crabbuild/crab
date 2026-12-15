# Crab

Crab hosts Git repositories, models, and datasets in object storage.

**Crab Server** (`crab-server`) is the flagship product for managed Crab
services and enterprise teams. Operators configure storage and identity.
The server enforces repository permissions and publication rules for clients
such as Git, Git LFS, the GitHub CLI, the browser and, with the optional
Hub listener, the Hugging Face CLI.

**Crab CLI** (`crab-cli`) builds the `crab` command and Git remote helper.
In direct-storage mode, the client accesses the bucket with the user's
credentials. This workflow runs independently of Crab Server.

## Language

**Worktree**:
A Git checkout attached to a repository, consisting of checked-out files plus repository metadata that is partly shared and partly worktree-specific.
_Avoid_: Checkout, workspace

**Working tree**:
The checked-out files on disk inside a worktree.
_Avoid_: Worktree, when referring only to files

**Repository handle**:
The Crab SDK handle for one opened repository in remote or local mode. It owns
the repository lifetime but does not itself imply an immutable generation.
_Avoid_: Repository read view, when referring to the mutable or mode-neutral handle

**Remote interface**:
The Crab SDK interface for repository operations that do not require a local
worktree. Direct storage and managed-service access are backend choices within
this interface.
_Avoid_: Direct interface, managed interface

**Local interface**:
The Crab SDK interface for operations on one local Git worktree. Local describes
the presence of the worktree; fetch, pull, and push may use the network.
_Avoid_: Worktree interface, Git interface

**Main worktree**:
The original non-bare worktree created by `git init` or `git clone`.
_Avoid_: Primary checkout, root checkout

**Linked worktree**:
An additional worktree attached to the same repository with Git worktree machinery.
_Avoid_: Clone, branch copy

**Pointer file**:
A small file that represents large content stored outside Git's ordinary blob payload.
_Avoid_: Placeholder

**Hydration**:
Materializing a pointer file into its full file content in a working tree.
_Avoid_: Download, restore

**Dehydration**:
Replacing materialized file content with a pointer file in a working tree.
_Avoid_: Delete, unload

**Hydration policy**:
A user-visible choice that determines which pointer files a worktree materializes and when.
_Avoid_: Hydration mode

**Prefetch**:
Warming large-file content ahead of direct access without necessarily materializing every pointer file in a working tree.
_Avoid_: Hydration

**Worktree identity**:
The stable Crab identity for a worktree, derived from Git's worktree metadata rather than branch name or filesystem path.
_Avoid_: Branch, path

**No-checkout worktree**:
A worktree whose Git metadata exists but whose working-tree files were intentionally not materialized during creation.
_Avoid_: Empty clone, broken worktree

**Per-worktree state**:
Crab-local metadata scoped to one worktree identity rather than the whole repository.
_Avoid_: Shared state

**Repository read view**:
An immutable repository generation plus its validated committed-journal overlay, used to resolve refs, trees, objects, and version-bound attributes consistently for one request.
_Avoid_: Mutable repository handle, when referring to a pinned view

## Cell Runtime language

**Cell**:
A durably identified, single-writer Rust execution unit whose mutable SQLite
state is recovered from one authoritative immutable root.
_Avoid_: Process, actor, or replica when referring to the durable identity

**Cell authority**:
The sole conditional-write record for a Cell's owner, epoch, lifecycle state,
root, recovery overlay, code, schema, and next due time.
_Avoid_: Placement plan, route cache, or local SQLite file

**Coordination kernel**:
The proposed sans-I/O module that decides Cell lifecycle, fencing, durability,
recovery, and movement from explicit observations and returns ordered effects.
Production and deterministic simulation use the same interface.
_Avoid_: Simulator model or async adapter

**Resident Cell**:
An active local Cell whose inherited allocated SQLite pages are all verified
and materialized or superseded, so a qualified local read needs no object-store
operation.
_Avoid_: Cache-warm or sparse-active Cell

**Placement plan**:
An advisory, revision-pinned ranking or movement decision derived from signed
fleet capacity. It never grants ownership; Cell authority remains decisive.
_Avoid_: Ownership record or scheduler assignment
## Capsule protocol language

**Capsule**:
A content-addressed immutable object that co-locates one ref transaction with
its Git pack, authenticated indexes, and external Xorb/Shard dependency evidence.
Large-file payloads remain outside the capsule.
_Avoid_: Pack, because a capsule contains a Git pack plus non-pack evidence

**Repository root**:
The bounded mutable record for checkpoint, symbolic HEAD, GC, and maintenance
transitions. Ordinary branch publication uses independently conditional per-ref
heads rather than contending on this record.
_Avoid_: Manifest, when referring to the capsule-protocol storage protocol

**Checkpoint**:
An immutable repository view binding refs, indexes, and a layered pack set.
Stable pack bodies remain in their immutable sources; maintenance compacts a
bounded suffix instead of rewriting the complete repository.
_Avoid_: Snapshot, when referring to the stored capsule-protocol artifact
