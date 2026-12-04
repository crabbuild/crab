# crab-auth-server

`crab-auth-server` packages the service-side helper binaries used for
protected pushes and path-scoped views. It is not a long-running HTTP server;
it is a deterministic, JSON-speaking execution boundary that a managed auth
service or another orchestrator can invoke.

## Why it exists

Protected pushes need more than ordinary object uploads. The service must
validate the requested ref changes, verify every staged object and dependency,
bind pointer dependencies, coordinate Capsule/ref-head publication, and clean up
temporary state. Path-scoped views need the inverse operation: expose only
authorized Git paths while preserving a valid filtered repository.

Keeping those workflows in one server-side crate prevents clients from
becoming trusted to perform authorization or finalization themselves.

## Architecture

```text
crab-auth-receive                         crab-auth-view
        │                                         │
 prepare protected session                 capture source authority
        │                                         │
 verify staged objects + Git state          filter authorized paths
        │                                         │
 coordinate Capsule/ref-head CAS                materialize/repack view
        │                                         │
 commit + cleanup                           JSON result
```

`crab-auth-receive` uses `ReceiveContext` and the receive workflow to validate
ref updates, staged Git/Xet/LFS objects, captured pointer catalogs, receipts
and active-active options. `Prepare`, `Verify` and `Commit` require Capsule root
authority; a missing or corrupt root fails closed before session or fence writes.
Capsule push plans and prepare/evidence records use schema 1. Admission validates
the complete native shape and root binding; a matching version alone cannot
authorize a manifest plan or manifest-only prepare record. Commit
admits the typed plan before writer fences and requires the verified plan digest.

Capsule receive captures source and filtered Git/catalog views separately.
Before source materialization, scoped candidates are verified using only the
filtered view and incoming packs. Newly reachable Git objects must be visible
under that capture or supplied by the candidate; retained physical objects do
not grant access. Unscoped and scoped candidates share the graph/visibility verifier.

Receive then queries pointer files and candidate shard/xorb identities under
each capture and applies the candidate delta.
File-only deltas can reference historical filtered artifacts; source-first
file selection and immutable descriptor conflicts remain enforced.

Root2 literal rows bind the exact reachable Git blob OID and actual byte length,
not its native pointer's payload hash. Canonical bounded Git traversal and raw
batch verification retain that identity, including symlink-only blobs. Receive
uses the same literal-admission policy as native preparation: committed
`filter=crab` use forbids a literal claim, and destination-visible bytes require
already captured exact literal authority. Schema-one protected plans contain no
per-Git-OID prepared-native claim field; every remaining native dependency must
still verify against authenticated recipes. Scoped promotion repeats admission
against the private source capture. A view-local literal row cannot reclassify
ambiguous private-origin content, and a private literal row cannot erase native
or ambiguous meaning verified in the filtered candidate. This comparison uses
only the filtered-plus-incoming graph captured before private packs are installed;
unchanged hidden private literals do not become candidate authority. Native-shaped
symlink-only bodies obey the same conservative cross-capture rule and can be
refused without exact matching literal evidence. Their raw bytes are never hydrated.

Prepare reads native ref authority and captures its root identity with the
requested updates. Verification and recovery require that Capsule session record;
legacy metadata cannot authorize a new or recovered receive session.

Git workspace intake combines captured packs and
candidate packs under the existing byte and external-delta checks, including
checkpoint-backed views. Physical shard/xorb verification and copy-before-ref
publication remain unchanged.

`crab-auth-view` materializes a filtered view using repeated `--read-path`
and `--deny-path` rules, a scope hash, and a source repository URL. Rules are
repository-relative path patterns, including literal filenames. Source admission
requires Capsule authority; manifest-only sources are refused before publication.
The helper reports the resulting prefixes, captured source generation/digest,
and cache status. The JSON field `source_manifest_hash` carries that Capsule state
digest; its name does not select legacy authority.

Git packs, refs and pointer recipes come from the same captured Capsule view.
The helper installs verified packs directly from its caller-owned store rather
than cloning mutable remote state or issuing separate Git-child credentials.
Captured Git pack intake is bounded to 2 GiB, using the shared installer; an
oversized capture returns an error instead of starting an unbounded clone.
The unused credential DTO/alternate Rust entry point are removed; callers supply
their authorized store through `materialize_view_with_store`. Generated views
publish native catalogs and a readiness record. Cache hits verify that native
view and its local payload dependencies without requiring legacy layout metadata
or repairing missing LFS objects from the source. Repacking captures literal
rows with the same recipe lookup before export processing. A bounded prepass of
the already local stock-Git export records each blob mark's regular/symlink uses
across history while streaming past payloads. Exact literals retain their bytes;
symlink-only pointer-shaped targets remain raw and gain view-local literal rows.
A native blob used both as a regular file and symlink is refused unless captured
exact literal authority makes both uses ordinary. Unmarked file data references
and unsupported mode shapes fail closed. Published literal rows cover only
actually exported, identity-verified filtered blobs. These bounded managed-view
rules do not qualify all managed writeback combinations or provider lifecycles.
Lookup cleanup runs after
successful builds, cache hits and errors. GC retention during construction and
resource limits still require separate qualification.

`crab-auth-view retention` reads one bounded JSON request from the trusted
issuer over stdin. The issuer supplies `repo_url`, `provider`, `scope_hash`,
`source_generation`, `source_digest`, and a `reader` ID derived from the
authenticated identity. The `operation` object names `acquire`, `renew`, or
`release` in `action`. Renew and release also supply `revision`. The helper
derives the claim owner from the reader ID and native transport target.
Acquisition confirms the current source generation and digest, checks the
projected view's readiness record, and registers its exact catalog under both
GC barriers. Renewal and release require the last acknowledged revision.
The caller must bind that revision to the approved principal and view, and
anchor the returned `remaining_ms` at the start of its own request. These
commands use issuer credentials and hand out no native write authority.

View repacking verifies source bytes into an operation-owned anonymous file,
then chunks them incrementally off the async runtime. Cancellation propagates
to reconstruction and the chunking worker. This avoids retaining a whole
decoded source file. Export payload copying is streamed and metadata lines are
bounded to 1 MiB; marks and object inventories share the visibility object bound.
Pointer inspection has a 2 GiB object/allocation and aggregate intent-read bound.
Accumulated xorb results, repeated shared history, temporary disk and runtime
capacity still require separate resource qualification.

Both binaries emit JSON on stdout only for successful results. Errors are plain
text on stderr; output formatting does not redact arbitrary error content.
`Doctor` reports the Git version and helper readiness. Cleanup is attempted after receive
verification and commit, but cleanup warnings do not turn a successful
finalization into a false failure.

## Process output contract

The result renderer uses the following mapping after argument parsing. CLI help,
version output, and argument errors are handled separately by Clap; receive
cleanup warnings can appear on stderr even when the result succeeds.

| Result | Helper | stderr prefix | Exit code |
| --- | --- | --- | --- |
| Success | Both | No result error; JSON goes to stdout | 0 |
| CAS conflict or non-fast-forward | Receive | `conflict:` | 2 |
| Corrupt object, missing object, invalid configuration | Receive | `invalid:` | 1 |
| Other errors | Receive | `error:` | 1 |
| Stale or unavailable native revision, or conditional conflict | View retention | `conflict:` | 2 |
| Other failures | View retention | `error:` | 1 |
| Any error | View materialization and doctor | `error:` | 1 |

Consumers must check the exit code before parsing stdout. View retention prints
generic errors to keep provider diagnostics out of the HTTP issuer. The other
commands print their errors' display text, so error constructors must keep
credentials out of messages. JSON serialization failures follow the same
output policy.

## Usage

Check helper prerequisites:

```text
crab-auth-receive doctor
crab-auth-view doctor
```

A protected-push orchestration sequence is:

```text
crab-auth-receive prepare \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3 \
  --ref-updates-json '[...]'

crab-auth-receive verify \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3

crab-auth-receive commit \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3 \
  --plan-digest <digest-from-verify>
```

Use real authorization-issued URLs, providers, ref-update JSON, and plan
digests in production. Never pass raw credentials through command arguments or
log helper output containing token material.

## Boundaries

- [`crab-auth`](../crab-auth/README.md) owns auth and protected-push wire
  contracts; this crate executes the server-side workflow.
- [`crab-staging`](../crab-staging/README.md) owns local staged bytes and
  recovery; receive verifies them before publication.
- [`crab-coordination`](../crab-coordination/README.md) owns ref/write
  serialization; receive does not replace its CAS authority.
- [`crab-read`](../crab-read/README.md) owns canonical reconstruction used by
  the view pipeline.
