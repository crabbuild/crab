# Repository and pack mechanics

[Back to crab-git](../README.md)

```text
GIT_DIR nonempty?
  ├─ Yes → use the supplied path
  └─ No  → search upward from the starting directory
```

## Select the repository

Worktree consumers should request `git worktree list --porcelain -z` and pass
`true` to `worktree::parse_worktree_list_porcelain`. NUL-delimited fields retain
whitespace, including carriage returns in paths. Line mode accepts CRLF; returned
string fields still use lossy UTF-8 conversion. See Git's
[porcelain format](https://git-scm.com/docs/git-worktree#_porcelain_format).

Discovery honors a nonempty `GIT_DIR` as a native OS path, without requiring
Unicode or checking that the directory exists. An absent or empty override
uses upward discovery. Linked-worktree `commondir` parsing remains separate.

`raw_object_command` reads physical objects and actual parent links. It ignores
local replacement refs, grafts and shallow markers so packing, visibility and
ancestry checks agree on the stored graph. Callers retain transport, lazy-fetch
and process-lifetime policy. Native fetch repacking keeps its explicit frontier:
the client's shallow boundary or the one a clone's depth derives.

## Find the relevant module

The main surfaces are:

- `url`, `discover`, `ref_resolve`, `refname`, and `worktree` for repository
  identity and local Git layout;
- `receive_plan` for exact atomic ref comparisons, policy checks and bounded
  commit/tree/tag connectivity with generation-pinned proof frontiers, over a
  quarantined pack or `VerifiedObjects` parsed while a fetched pack streams;
- `receive_wire` for bounded native receive commands, advertisements and atomic
  status framing without consuming the following pack;
- `incoming_pack` for bounded full/thin-pack quarantine, with injected authorized
  base lookup and automatic private spool cleanup; `delta` for the shared bounded
  decoder used by incoming packs and remote reads;
- `pack`, `pack_locator`, `walk`, `odb_adapter`, and `repack` for immutable
  Git objects and pack mechanics;
- `pack_writer` for checksummed SHA-1 pack construction from sized readers,
  with a caller-selected output limit and cooperative cancellation;
- `fetch_wire`, `pack_stream`, and `import_graph` for diskless imports: the
  protocol-v2 `ls-refs`/`fetch` client framing, a two-pass streamed pack
  scanner and resolver that rebuilds byte-identical `.idx`/`.rev` sidecars
  with bounded delta-base memory, and the closed object graph whose exact
  per-ref closures become visibility evidence;
- `batch` for bounded verification and copying of raw Git blobs against
  captured object IDs, kinds and sizes; copy callers discard output on error
  and own process cancellation and publication after successful verification;
- `pointer_detect`, `lfs_pointer`, `pointer_ref`, and `filter_attr_cache` for
  pointer-aware repository behavior;
- `tag` and `push_state` for annotated refs and push bookkeeping;
- `index_stat` (with `facade`) for locked stat-cache refresh after verified
  publication; object IDs, modes and unrelated staging remain unchanged;
- `pre_push` for bounded, whole-batch hook input decoding, including exact
  object IDs, destination mappings, deletions, and duplicate-ref rejection.
  The caller chooses the byte limit and publication policy. Parsing SHA-256
  records does not establish SHA-256 support in the transport or object store.

`tag::peeled_revision_targets_at` inspects captured object IDs even when the
map keys are revisions or raw OIDs. `tag::peeled_tag_refs_at` deliberately
keeps the narrower `refs/tags/` scope used for manifest peeling hints. Both
return commit targets; neither implies support for arbitrary non-commit tag
targets in the product's push path.

## Consolidate and install packs

Committed suffix consolidation reuses authenticated pack artifacts directly.
It retains the generated workspace and streaming identity instead of installing,
copying and hashing those bodies again. Native thin-pack repair fetches bases
outside each source pack; in-pack REF bases remain compressed.

File and thin-pack installation accept a caller-supplied indexer executor when
the caller needs process cancellation or a deadline. The executor must run the
prepared command, consume the supplied stdin and reap its child before returning.

The shared installer retains size, checksum, object-validation flags and sidecar
checks. Temporary reverse-index cleanup also covers cancellation after Git starts
writing an optional sidecar. The existing synchronous entry points retain native
Git execution.

Private generated packs can carry `VerifiedPackIdentity` into supervised indexing.
The caller retains an immutable source through the worker; shared installation
reuses its verified checksums and hard-links the body when supported. Native
object validation and sidecar checks still run.

Borrowed sources retain copying
and checksum verification, so later caller writes cannot mutate installed packs.
Thin-pack repair canonicalizes the owning object directory into a native-Git
compatible Windows path before supplying external bases.

Generated objects and raw batch reads use `sha1dc` for hardware-accelerated SHA-1
with collision detection. Their IDs include the standard Git loose-object header; a detected
collision returns the existing Gitoxide collision error and standard digest.
Other incoming-pack and Gitoxide hashing retain their existing verification.
