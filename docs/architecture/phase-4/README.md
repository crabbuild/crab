# Phase 4 Cell baseline

At `2e396faf681`, start with bounded record encoding. Move the two repository
implementations of `StoredRecord` beside their types before extracting the
codec. Keep operation registration and native startup in the application.
The focused measurements below establish controls. **Application edit
times remain open**, so there is no measured end-to-end speedup yet.

See [checkpoint C](checkpoint-c.md) for the two pilots and remaining checks.

## Where the cycles are

Arrows show selected source dependencies inside `crab-server`.

```text
api/issues -> CellClient -> application <-> repository -> discussion-search
api/agents <-> cells/agents                 repository <-> records
runtime <-> application <-> Xet index
            application -> server
```

[Source edges](imports.tsv) group paths by top-level area and first Cell
submodule. Of 55 areas, 40 can reach each other in this projection. These
are candidates for review, not Cargo cycles. Counts below are distinct
importing files in each direction.

| Pair | Forward / reverse | What ties them together |
| --- | --- | --- |
| records / repository | 1 / 5 | [PullMerge and ReleasePublication](https://github.com/crabbuild/crab/blob/2e396faf681/server/src/cells/records.rs) use bounded big-endian records in SQLite and submission digests. |
| application / repository | 8 / 52 | Dispatch calls domain handlers. Handlers use transaction, read and mutation contracts. |
| application / Xet index | 1 / 1 | A small pilot still needs dispatch and SQL access in opposite directions. |
| api / cells/agents | 14 / 1 | [Commands](../../../server/src/cells/agents/command.rs) call API input, output and workspace capture helpers. |
| application / server | 2 / 5 | [Transaction and LocalOwner](../../../server/src/cells/application/mod.rs) couple storage, epoch and executor access with application wiring. |

[Server references](state.tsv) count 28 mentions across ten files.
The one direct `Arc<Server>` argument is in [client](../../../server/src/cells/client.rs).
LocalOwner and [enrollment](../../../server/src/cells/enrollment.rs) also
hold weak references. Moving the client alone would retain those callbacks.
[Address](https://github.com/crabbuild/crab/blob/2e396faf681/server/src/cells/address.rs) imports Actions and agent keys
plus Catalog and Xet partitions. Preserve its tagged JSON and namespace mapping.

No other workspace package directly depends on `crab-server` in locked
Cargo metadata. Its executable, library tests and process tests still
consume the package. Cells use private Actions plan, discussion search and
SQL protocol packages. [Build inputs](../../../server/build.rs) include UI
assets and service metadata derived from the lockfile. Track included SQL,
agent scripts and the peer Compose fixture with their Rust owners.
Run `python3 scripts/check_product_sources.py` after moves.

## Trace two requests

1. [Hub deduplication](../../../server/src/huggingface/dedup.rs) submits
   `Write` to a partition, retaining mutation identity across initialization.
   The client encodes the command and sends it through Cellule ingress.
   Application execution checks replay before expiry. [Xet Write](../../../server/crates/xet-index/src/lib.rs)
   writes chunks or xorb descriptors with first revisions in `XET_INDEXES`.
   The application records the reply in `xet_index_command_receipts` and
   returns the result and revision. See [projection recovery tests](../../../server/src/cells/xet_index_tests.rs).
2. [Issue listing](../../../server/src/api/issues/mod.rs) resolves the principal
   and repository, binds filters and submits `ListDiscussions`. After the
   minimum revision check, [Repository read 3](../../../server/src/cells/repository/dispatch.rs)
   selects the [search handler](../../../server/src/cells/repository/search/results.rs).
   The index pages matching numbers, loads issue summaries and returns the
   page with a revision. The API enriches the response. Read 427 has the same
   Rust type name in a different module.

[Operations](operations.tsv) lists 942 keys across eleven classes, including
71 fixture entries. Match class, kind and number together. Initialization
(0), owner lookup (u32::MAX) and the test billing batch envelope (7) sit
outside these typed definitions. This snapshot predates [the proposed ID
cutover](https://github.com/crabbuild/crab/pull/1184). Re-inventory registrations
if that lands before characterization. Do not use this list as a runtime table.

- Organization and tenant authorization precede replay. Check identity
  lifetime, then look up the digest including operation and input. Replay
  precedes fresh expiry. Preserve both successful and rejected replies.
  Git log append uses push receipts. Test [lost replies, conflicts and restart](../../../server/src/cells/native_tests.rs).
- [Quorum queries](../../../server/src/cells/quorum/queries.rs) admit Catalog
  ReadView and Organization Applicable and GetBinding through `read_image`.
  Neither trace above exercises that path.
- Webhook macros generate event metadata. The operation IDs here are
  literal trait constants. The Linux engine and provider-cdn branches in
  [runtime fixtures](../../../server/src/cells/runtime.rs) affect setup.
  Neither changes these two operation keys.

## Timings

Apple M2 Max, 12 CPUs, 32 GiB, Darwin arm64. Rust 1.100.1, huacnlee Cargo
1.102.0, default features and profiles, locked, one job. One warmup then
five alternating equivalent edits per row. Times in seconds.

| Package and action | Warmup | Median | Range | Maximum sample RSS, MiB |
| --- | ---: | ---: | ---: | ---: |
| discussion-search check | 0.352 | 0.292 | 0.291–0.294 | 172.2 |
| dataset-filter check | 0.468 | 0.304 | 0.302–0.315 | 173.0 |
| discussion-search test | 0.632 | 0.431 | 0.427–0.433 | 172.2 |
| dataset-filter test | 0.896 | 0.526 | 0.519–0.528 | 172.7 |

[Raw runs](timings.jsonl) include exact commands, input edits, process
memory and waits. No Cargo blocking messages appeared. Each run rebuilt
only its own library or library test. [Cargo unit durations](units.tsv)
are extracted from the timing reports, with warmup as sample 0. The
slowest warm unit was the dataset filter test binary at 0.27 s.

The application library warmup was interrupted at 715 s. Its rustc process
had run for 669 s and occupied 5.2 GiB RSS at interruption. No Cargo wait
was reported. This is an incomplete warmup, excluded from all comparisons.
The no-op, application edits, executable build and CI queue remain unmeasured.
Repeat with the same UI inputs and toolchain before drawing conclusions.

[Standalone peer probe](peer.tsv) used rustc directly with cached tempfile,
toml and serde_json libraries. With sample 0 excluded, metadata alone took
0.049 s median and test compilation including linking took 0.185 s median.
The timed cc invocation within that build took 0.055 s median. Four tests
were enumerated. This excludes building and running the server. For the
pilot compare [peer host override](../../../server/src/config_tests.rs)
with [process coverage](../../../server/tests/peer.rs). Replace the final
`17` in the first IPv4 host input with literal Rust escapes `\x31\x37`.
The process test currently checks the runtime name. Require observable port
preservation before moving the assertion.

## Reproduce

Use a disposable checkout of the pinned revision with the [UI built](../../../server/README.md#from-source).
Run the following from the repository root. For the inventory, copy the
[scanner](../../../scripts/map_cell_sources.py) into that checkout's
`scripts/` directory. It counts rooted paths and grouped imports, excluding
dedicated test files from the graph. Inline tests, aliases, comments, macro
expansion and conditional compilation can affect lexical counts. The
operation scan includes test files and rejects duplicate slots.

```sh
for report in imports state operations; do
  python3 scripts/map_cell_sources.py "$report"
done
python3 scripts/measure_rust_edit.py check -p crab-server --lib -j1
python3 scripts/measure_rust_edit.py --edit server/crates/xet-index/src/lib.rs \
  'CHUNK_BATCH: usize = 2048' 'CHUNK_BATCH: usize = 2048_usize' \
  check -p crab-server --lib -j1
```

Repeat the last command for these paths relative to `server/src/`.

| Path | Original | Replacement |
| --- | --- | --- |
| cells/repository/search/mod.rs | `MAX_DEPTH: usize = 5` | `MAX_DEPTH: usize = 5_usize` |
| api/datasets/mod.rs | `DISCOVERY_WINDOW: usize = 16` | `DISCOVERY_WINDOW: usize = 16_usize` |
| git/receive/mod.rs | `MAX_BUFFERED_BODY: u64 = 1024 * 1024` | `MAX_BUFFERED_BODY: u64 = 1024_u64 * 1024` |
