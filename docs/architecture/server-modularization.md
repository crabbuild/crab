# Crab Server modularization roadmap

Crab Server should assemble and run the managed Git service. A developer
changing an issue search rule should be able to compile, test and review it
without building Git publication, billing, analytics or the embedded UI.

Start with the [Phase 3 measurements](rust-phase-3.md) and
[package ownership guide](rust-workspace-migration.md#private-libraries).
This proposal starts at `1ac9bbfab0b`, after the first ten server libraries
and the experimental Quorum work landed. **Start with steps 27–30 and
review the results before extracting Cell contracts.**

| Phase | Steps | Decision at exit |
| --- | --- | --- |
| [4. Cells and persistence](#phase-4) | 27–43 | Can two real domains change independently while preserving replay and recovery? |
| [5. Domain operations and HTTP](#phase-5) | 44–64 | Can a feature change stay within its owning library and tests? |
| [6. Composition and qualification](#phase-6) | 65–79 | Does the complete service retain its behavior and improve measured feedback times? |

Plan one PR for each of the 53 steps. These numbers track the sequence
independently of GitHub PR numbers. Split preparatory work from large
moves. Skip an extraction when it has no useful independent caller or
test, and record the reason at the checkpoint.

## Ownership and dependencies

Keep one workspace and lockfile. Use `server/crates/<name>/` for
`crab-server-<name>` with `publish = false`. Keep product-independent
mechanics under `crates/`. Preserve the server executable, release process,
configuration and public APIs. CLI changes follow their own measurements.

```text
crab-server
  ├─ builds routers, domain state and background workers
  │    └─ domain operations → focused libraries and Cell contracts
  ├─ registers domain handlers and wires Cell transport
  │    └─ runtime adapters → Cellule SDK and shared crates
  └─ owns startup, admission, shutdown and deployment inputs
```

- Dependencies point from the application to its libraries. A library
  cannot import the parent, another product or a registry of every domain.
  Give a handler the concrete capabilities it uses. Keep transaction
  ownership explicit across calls.
- Keep data definitions with the owner that can change them safely. Move
  only the specific contract needed to break a cycle. Keep record codecs
  free of the SDK, HTTP and UI. Measure dependencies before choosing the
  transaction API.
- Keep native Cellule construction in [Cells runtime](../../server/src/cells/runtime.rs).
  The [runtime contract](../../server/CELLAR.md) distinguishes Cellule
  ownership of leases, storage and replication from Crab policy. Keep
  application registration and the mapping of operation IDs to handlers
  above the domain libraries.
- Move unit tests with their code. Use the application harness for private
  wiring and cross-domain behavior. Use process tests for public executable
  behavior. Avoid widening production APIs just to relocate fixtures.

## Phase 4

### 27–30. Establish evidence and protect behavior

Cells changed in 88 of 141 first-parent commits touching the old server
source tree in `64a5ea7fab0..382629d3b07`. Only nine stayed within Cells.
Repository dispatch changed in 32. Peer tests changed in 36, with two
confined to that suite. Xet index changed once. Count paths within
`crates/crab-server/src/` for each commit. Areas overlap. These figures
motivate a boundary experiment and a second, higher-frequency pilot.

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 27 | Map imports among Cells, API, application and runtime. Identify cycles, direct `Server` references, generated inputs and reverse consumers. Capture baseline timings. | Publish the graph, representative edit locations and raw sample summaries. Separate application checks, test compilation, linking and scheduling waits. |
| 28 | Extend [architecture checks](../../scripts/check-architecture-gates.py) to scan private server sources for retired components and misplaced runtime construction. Preserve existing package ownership checks. | [Negative fixtures](../../scripts/test_check_architecture_gates.py) reject a second runtime owner, a parent dependency, an unregistered internal edge and HTTP or UI dependencies in record codecs. Verify the legitimate runtime still passes. |
| 29 | Characterize existing wire bytes, namespaces, operation IDs, revision rules and receipt outcomes before moving code. Cover ordinary and Quorum paths. | Exercise stored bytes from the pre-move implementation, duplicate submissions, conflicting input, rejection, expiry, restart and stale reads. A changed identifier or encoding must fail a focused test. |
| 30 | Pilot one process-only peer scenario using the [standalone test](../../server/tests/peer.rs). Extract only the fixture code it needs. Update exact CI selectors in the same PR. | Compare the same scenario before and after, including the executable build. Show test enumeration, execution and cleanup. Confirm ignored tests still run in qualification. |

#### First baseline PR

Record the actual `main` revision at the start of step 27. Link its report
from this guide. Include a dependency diagram, a list of operations keyed
by class, read or mutation and numeric ID, and the slowest rebuilt targets.
Trace one Xet write and one issue search from caller to dispatch, storage
and reply. Check macro-generated calls and feature-specific edges by hand.

Use the [measurement protocol](#measurement-protocol) below. For example,
after the [UI build](../../server/README.md#from-source), run from the
repository root in a disposable checkout.

```sh
python3 scripts/measure_rust_edit.py check -p crab-server --lib -j1
python3 scripts/measure_rust_edit.py --edit server/src/cells/xet_index/mod.rs \
  'CHUNK_BATCH: usize = 2048' 'CHUNK_BATCH: usize = 2048_usize' \
  check -p crab-server --lib -j1
```

Repeat for `MAX_DEPTH` in the repository search parser, `DISCOVERY_WINDOW`
in the dataset API and `MAX_BUFFERED_BODY` in Git receive. Select a test
fixture used by the step 30 pilot. Save the exact replacement strings so
the same edits can follow the code into its new packages.

**Checkpoint A.** Identify which target dominates each run. Expand process
tests only if the complete loop improves and the pilot needs no new
production exports. Keep the existing harness for scenarios that require
private Cell state.

### 31–36. Separate contracts from execution

Start with [records](../../server/src/cells/records.rs),
[addresses](../../server/src/cells/address.rs) and
[application execution](../../server/src/cells/application/mod.rs).
The current address enum holds domain keys. The transaction carries an
executor enrollment reference. Moving those dependencies wholesale would
tie every domain to the same implementation.

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 31 | Extract `cell-records` with bounded big-endian primitives and the stored record contract. Keep `PullMerge` and `ReleasePublication` implementations with their types. | Compare encoded bytes and submission digests. Exercise size limits, truncated records, trailing bytes and invalid text. |
| 32 | Separate the durable parts of Actions and Agent keys, catalog partitions and Xet partitions from their behavior. | Round-trip addresses and verify exact names, class strings and namespace bindings for every variant. Check for domain dependency cycles. |
| 33 | Extract `cell-protocol` with addresses, request and reply envelopes and mutation identity. Preserve script and version strings. | Verify field names, unknown-field handling, request limits and operation identity across serialization. Keep read and mutation ID spaces distinct. |
| 34 | Narrow executor access in the existing transaction module. Identify the commands that really need enrollment. | Verify alarms, normal requests and nested mutations retain the right clock, owner epoch, result budget and executor access. |
| 35 | Separate SQL, document and transaction operations. Evaluate `cell-storage` against the smallest interface used by a real command. | Demonstrate commit, rollback, bounded reads and error propagation against real storage. Compare SDK dependency cost and keep the adapter local if extraction only adds forwarding. |
| 36 | Extract typed `Read`, `Mutation`, outcome and invocation contracts into `cell-application` where the dependency direction permits. | Compile a real read and mutation without the parent. Keep domain-specific failures with their owners and preserve typed source errors and retry eligibility. |

**Checkpoint B.** Run focused tests without a UI build. Compare the
normal and test dependency graphs to step 27. If the protocol or records
require the runtime, revisit the dependency before moving execution.
If a transaction interface needs every server capability, narrow the
pilot to one command and its actual storage operations.

### 37–43. Prove two domain boundaries

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 37 | Separate receipt lookup, pruning and revision bookkeeping from domain dispatch. Keep one execution path for each existing operation. | Trace the ordering below through [native tests](../../server/src/cells/native_tests.rs). Compare stored replies, revisions and storage call counts. |
| 38 | Narrow [Cell client](../../server/src/cells/client.rs) transport and decode responsibilities. Extract `cell-client` only if ownership, registry queues and publication state stay outside it. | Test cancellation, deadlines, minimum revisions, pending outcomes and opt-in retries. Verify [Quorum query restrictions](../../server/src/cells/quorum/queries.rs) and owner routing separately. |
| 39 | Pilot `xet-index` with partition routing, typed operations, schema and placement rules. Leave node creation and client setup in the application. | Run focused routing and publication tests, then the [cold replacement scenario](../../server/src/cells/xet_index/tests.rs). Verify the byte budget, durable placements and resumed candidate sharing. |
| 40 | Group [repository dispatch](../../server/src/cells/repository/dispatch.rs) by operation owner, starting with one family. | Compare the full ID mapping within each class and operation kind. Central admission, archive policy, maintenance exceptions and transaction ordering remain intact. |
| 41 | Give one recovery worker its concrete dependencies. Remove broad server access only as each caller moves. | Exercise lost replies, ownership changes, cancellation and restart. Verify wake delivery, fencing and cleanup for that worker. |
| 42 | Pilot a frequent workflow, preferably issue search from [API](../../server/src/api/discussion_search/mod.rs) to [repository query](../../server/src/cells/repository/search/index/query/mod.rs). | Show a real edit and affected targets. Verify authorization, visibility, count consistency, cursor validity and the deep-page SQLite seek budget. |
| 43 | Compare both pilots with step 27 and publish the actual dependency and timing changes. | Document remaining cycles, focused CI latency, costs, compatibility results and the first domain ready for Phase 5. |

#### Receipt and Quorum invariants

- Preserve existing target authorization before dispatch. Enforce the
  minimum revision on applicable reads. Keep initialization separate.
- Validate the mutation lifetime and digest as today. Look up a matching
  receipt before checking fresh-request expiry and archive policy. Reuse
  the recorded reply on a retry. Reject a reused ID with different input.
- Roll back rejected domain writes within their transaction scope while
  preserving the terminal reply where required. The Git log append path
  uses push receipts. Adding a second generic receipt changes its cost.
- Preserve ordinary ownership epochs and Quorum activation, namespace
  and history checks. Exercise both [Quorum tests](../../server/src/cells/quorum/tests.rs)
  and native restart tests. Keep the read-only operation allowlist exact.

**Checkpoint C.** Advance when a complete Cell domain compiles and tests
independently, the second pilot demonstrates a useful edit loop, and the
affected server paths pass. Resolve any replay, compatibility or request
budget regression before extending the pattern.

## Phase 5

### 44–47. Prove one HTTP workflow

Start with an issue search. The request enters the protected router, resolves
the caller and repository, runs a permitted query, then returns a page and
cursor. Give that router only the repository lookup, permission checks and
query operations it uses. Keep request authentication at the existing
boundary. The [search library](../../server/crates/discussion-search/src/lib.rs)
continues to own syntax and ordering without HTTP dependencies.

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 44 | Identify the HTTP error and response contracts shared by the pilot and its next consumer. | Compare status, headers, body and error redaction on success, invalid input and denied access. Keep protocol-specific responses local. |
| 45 | Separate authenticated identity values from token lookup, session storage and router state. | Test equivalent identities across supported credentials and preserve anonymous behavior. |
| 46 | Isolate repository authorization decisions from membership loading. | Exercise private visibility, revocation and organization and team grants through the existing request paths. |
| 47 | Replace `State<Arc<Server>>` for the pilot with a small domain state constructed by the application. | Run the real search route with allowed and denied callers. Show the domain no longer imports the application and unrelated services stay cached during a focused edit. |

**Review before scaling.** Keep HTTP handlers with their domain initially.
If the router still requires a universal service object, identify the exact
dependency cycle. Resolve it before duplicating the pattern.

### 48–55. Repository and collaboration

| Step | Proposed owner and scope | Check before moving on |
| --- | --- | --- |
| 48 | `catalog` for repository lookup and immutable views | Renames, missing repositories, stale views and visibility |
| 49 | `repository` for access and lifecycle operations | Archive, restore, grants and update ordering |
| 50 | `discussion` for search HTTP, qualifiers and pagination | Repeat step 42 through the extracted router. Keep the search library small. |
| 51 | `discussion` for issues, comments, labels and milestones | Edit history, transaction rollback and issue transfer |
| 52 | `pull-requests` for reviews and merge decisions | Exact head revision, required checks and stale approvals |
| 53 | `projects` for project membership and issue relationships | Cross-repository access, duplicate updates and recovery |
| 54 | Activity and notifications with their current producers | Cursor order, private events, watches and duplicate delivery |
| 55 | `checks` for statuses, check runs and integrations | Required checks and publication decisions for the same revision |

Keep shared issue and pull request invariants under one owner until both
callers can use a small contract. Separate preparatory work from mechanical
moves. Preserve transaction scope even when a change spans domains.

### 56–64. Data, automation and Git

| Step | Proposed owner and scope | Check before moving on |
| --- | --- | --- |
| 56 | `datasets` for discovery, indexing and API orchestration | Reuse schema, conversion and filter libraries. Preserve row order, exports and bounded shard reads. |
| 57 | `iceberg` for catalog and query orchestration | Keep metadata, placement, SQL protocol and isolated worker boundaries. Verify pinned snapshots, quotas and recovery. |
| 58 | `huggingface` for Hub and viewer routes | Verify declared names, filters, downloads and supported client flows on the optional listener. |
| 59 | `actions` for execution and APIs | Preserve [catalog inputs](../../server/src/actions/plan/catalog.rs), approval digests, cancellation and attempt recovery. |
| 60 | `agents` for admission, session lifecycle and recovery | Check lease loss, resource accounting, expiry and cleanup. |
| 61 | `packages` for registry operations | Keep native authentication challenges, methods, limits and download integrity. |
| 62 | `git-publication` for publication orchestration | Exercise per-ref serialization, staged data flush before refs, receipts, failed pushes and lock release. |
| 63 | `git-transport` for Git HTTP and imports | Compare clone, fetch, push, LFS and import behavior. Retain existing publication and permission checks. |
| 64 | Qualify the affected domain boundaries | Report focused timings, consumer checks, cross-domain traces and changed request counts against step 27. |

Use the existing [shared crate map](../../crates/AGENTS.md#code-map) for
Git, storage, staging and coordination. Keep Git publication late because
its callers span transport, policy, durable state and recovery. Measure
discovery, shard validation and scan planning separately before introducing
additional packages for them.

**Phase 5 exit.** A representative issue, dataset or Git change has an
owning package, focused tests and a known consumer check. Review a sample
of actual PRs for edits outside their domain. Keep a list of application
dependencies still blocking isolation and assign each to a Phase 6 owner.

## Phase 6

### 65–74. Complete service ownership

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 65 | Move authentication mechanisms and sessions behind the identity contract. | Login, token expiry, session revocation and logout |
| 66 | Move organization, tenant and directory operations. | Membership changes, tenant isolation and read consistency |
| 67 | Isolate billing and usage accounting. | Repeated submissions, reservations and exact accounting |
| 68 | Move GitHub REST and GraphQL integration. | Preserve [protected native dispatch](../../server/src/server/http/mod.rs), supported `gh` behavior and matching permissions. |
| 69 | Separate server-side S3 integration from the shared gateway. | Credentials, object permissions, range behavior and write publication |
| 70 | Move settings to domain owners and compose configuration at startup. | Existing defaults, validation errors, feature combinations and deployment examples |
| 71 | Isolate management endpoints. | Management listener exposure, permissions and operational responses |
| 72 | Narrow metrics and tracing dependencies. | Existing names, labels, redaction and request accounting |
| 73 | Measure [UI embedding](../../server/build.rs) and extract assets only if invalidation shrinks. | Change one UI asset. Verify generated inputs, served bytes, service version, Cellule revision and Docker cache behavior. |
| 74 | Move administrative command implementations to their owning services. | Preserve CLI parsing, output, exit status and the deployed executable name. |

### 75–79. Finish composition and qualify

| Step | Separate change | Evidence for review |
| --- | --- | --- |
| 75 | Move remaining background jobs to their domain owners. | Verify ownership fencing, admission, retries, cancellation and resource release. |
| 76 | Replace remaining broad application state dependencies. | Repeat the import map and identify any remaining domain access to `Server`. |
| 77 | Simplify startup, registration, router assembly and [shutdown](../../server/src/server/mod.rs). | Test the shutdown sequence before changing it. Preserve S3 drain before receive closure, worker cancellation, node outcome, management shutdown and peer drain deadlines. |
| 78 | Tune the build graph and CI using measurements collected since step 27. | Compare first focused feedback, affected consumers and total CI time. Verify negative cases for changed SQL, generated inputs, feature sets and integration targets. |
| 79 | Run [full qualification](#full-qualification) and publish results. | Compare matched samples with step 27, identify regressions and record remaining exceptions and owners. |

At exit, `crab-server` owns the executable, configuration assembly, dependency
construction, native startup, protected routing and shutdown. Keep a single
runtime owner. Update any source ownership gate in the same change as a
relocation. A small composition crate is a consequence of cohesive domains.
Use 15K production lines as a review prompt, never a reason to split a module.

## Evidence for every implementation PR

1. Name the current owner, destination, callers and reverse dependencies.
   Describe the behavior and storage contracts crossing the boundary.
   Include the source move, manifests, lockfile, architecture rules, test
   selectors and owning guide in the same PR where applicable.
2. Run [focused development checks](rust-workspace-migration.md#focused-development)
   from the repository root. Build the UI for the server consumer check.
   Add focused integration checks for the changed path. Verify that an
   exact test selector runs the intended tests, including ignored cases.
3. Compare the edit before and after. Report test counts, rebuilt targets,
   waits, timing range, diff size and any new public types. For storage
   changes, compare GET, HEAD, LIST, PUT and DELETE counts, retries, range
   bytes and retained bytes at typical and large sizes. Resolve unexplained
   growth before landing.
4. Keep each change independently revertible until another PR depends on
   it. If a checkpoint fails, stop dependent moves, fix the owner or revert
   in reverse dependency order. Never change fixtures to conceal drift.
   Review protocol or storage migrations separately from this roadmap.

Extend [affected-package selection](../../scripts/check_affected.py) and
[focused CI](../../.github/workflows/architecture.yml) as targets move.
Keep [application checks](../../.github/workflows/rust.yml) and required
integration coverage. A focused pass alone cannot establish server behavior.

## Measurement protocol

Use the [warm edit runner](rust-workspace-migration.md#repeat-a-warm-edit-on-the-current-workspace)
in clean disposable checkouts. Pin the revisions, hardware, compiler,
Cargo fork, features, profile, job count and UI inputs. Warm once and use
five alternating equivalent one-line edits. Retain the JSON Lines output
and Cargo timings. Report median, range, peak process memory, rebuilt units
and waits. Separate uncontended samples and report the warm-up independently.

| Scenario | Compare at step 27, relevant checkpoints and step 79 |
| --- | --- |
| No-op and application edits | Time the same `crab-server` library check before and after for a Cell operation, discussion, Git and datasets. |
| Focused edits | Time the owning package check and test separately. Record whether unrelated domains rebuilt. |
| Test-only changes | Compare library test compilation, standalone test compilation and execution of the same behavior. Include required binary builds. |
| Asset changes | Report UI build, Rust invalidation, application build and linking separately. |
| CI | Track runner queue time, time from job start to first focused result and total elapsed time, including required checks. |
| Cold build | Use a fresh isolated machine or runner with documented cache state. Never clear shared worktree caches. |

Provisional goals for comparable, uncontended runs follow. Establish
missing baselines before judging a change. Review any repeatable full-build
regression above 5% and investigate the critical path.

| Metric | Goal |
| --- | --- |
| Warm focused check | Under 3 s |
| Warm edit through focused tests | Under 1 s for lightweight libraries and 5 s for typical domains |
| Warm application check after a representative edit | Under 30 s and at least 50% faster than the matched baseline |
| First focused CI result | Under 2 min from job start |
| Durable identities, formats and storage budgets | No unintended changes |

## Full qualification

Schedule the comprehensive pass for step 79. Run targeted compatibility
tests throughout the migration. Record the revision, environment, command,
expected result and observed result for each scenario. Report failures,
skips and untested configurations separately.

| Surface | Required end-to-end evidence |
| --- | --- |
| Workspace and releases | Format, layout, architecture, lint, tests, supported platforms and features, Docker, Compose and packaged executable smoke tests |
| Git and LFS | Clone, fetch, push, concurrent and forced updates, upload, download, locks and byte-identical reconstruction |
| Cells | Ordinary and Quorum restart, replay, ownership transfer, fencing, rejected writes and recovery after lost responses |
| Identity and collaboration | Login, session and token revocation, organization and repository permissions, issues, reviews, search and merge decisions |
| Jobs and services | Actions and agent execution, cancellation and recovery, package publication, S3 access and billing reconciliation |
| Data | Dataset indexing, filtering, conversion and exports, Iceberg queries, distributed worker failure and recovery |
| Clients and UI | Supported GitHub CLI and Hugging Face workflows, browser flows and served assets against a running server |
| Delivery and cost | Compare build and CI samples, request counts, transferred bytes and retained data. Publish unresolved risks alongside the results. |
