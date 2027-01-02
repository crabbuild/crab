# Phase 3 Rust feedback times

Developers can now test discussion search, dataset conversion, viewer
filters and workflow declarations without compiling Crab Server or building
its UI. A full server check still compiles the application. We have no
paired measurement of that path yet. See the [Phase 4 Cell baseline](phase-4/README.md) for follow-up measurements.

## What changed

From `f78540bebf4` to `9d14e77d441`, Rust files under `server/src/` went
from 604,069 to 601,122 lines, including tests. The full locked server graph
grew from 773 to 777 packages. Before extraction, each of the four edits
below belonged to the server library test target. The new targets have
8–49 packages each.

| Focused package | Packages | Tests | Median | Range |
| --- | ---: | ---: | ---: | ---: |
| `crab-server-discussion-search` | 8 | 5 | 0.193 s | 0.191–0.200 s |
| `crab-server-dataset-conversion` | 49 | 19 | 0.348 s | 0.337–0.359 s |
| `crab-server-dataset-filter` | 25 | 8 | 0.285 s | 0.283–0.289 s |
| `crab-server-actions-plan` | 26 | 7 | 0.339 s | 0.321–0.397 s |

Counts include the target and dev dependencies. Deduplicate the first two
fields of `cargo tree --locked -p PACKAGE --prefix none --format '{p}'`.
Filtering uses the DuckDB dialect of sqlparser and builds Crab conditions
directly. DataFusion remains in SQL execution and Iceberg.

The timings cover direct `rustc --test`, linking and running the tests on
Apple silicon with rustc 1.100.1. Each run used cached dependencies from
the server build, one warm-up and five alternating edits in a scratch copy.
Each edit added or removed an explicit integer suffix of the same type.
These figures exclude Cargo overhead, dependency builds and the server.
The shared Cargo memory queue blocked the discussion search warm-up.
Do not use these figures to claim a speedup over Cargo or a full build.

Earlier in Phase 3, five warm `cargo check --locked --lib -j1` edits rebuilt
only the selected library. Query placement took 0.282 s median
(0.280–0.287 s), and SQL protocol took 0.383 s (0.378–0.500 s).
The protocol warm-up took 1,009 s including a compiler memory wait.
Keep warm-up, queue and compiler times separate.

## Compare the same edit through Cargo

Use the [warm edit runner](rust-workspace-migration.md#repeat-a-warm-edit-on-the-current-workspace)
from the repository root in clean, disposable checkouts. Build the UI once
for each server checkout. For example, run the first command at
`f78540bebf4` and the second at `9d14e77d441`.

```sh
python3 scripts/measure_rust_edit.py --edit server/src/cells/repository/search/mod.rs 'MAX_TERMS: usize = 64' 'MAX_TERMS: usize = 64_usize' test -p crab-server --lib -j1 -- cells::repository::search::
python3 scripts/measure_rust_edit.py --edit server/crates/discussion-search/src/lib.rs 'MAX_TERMS: usize = 64' 'MAX_TERMS: usize = 64_usize' test -p crab-server-discussion-search --lib -j1
```

These commands exercise different test sets. For a direct comparison, use
`check -p crab-server --lib -j1` after both edits. Record the focused
`check` separately. Repeat for each row using the source paths below.

| Constant | Before, under `server/src/` | After, under `server/crates/` |
| --- | --- | --- |
| `MAX_TERMS` | `cells/repository/search/mod.rs` | `discussion-search/src/lib.rs` |
| `LINE_BYTES` | `api/datasets/index/convert.rs` | `dataset-conversion/src/lib.rs` |
| `MAX_ORDER` | `huggingface/viewer/filter.rs` | `dataset-filter/src/parse.rs` |
| `MAX_LEVELS` | `actions/plan/source.rs` | `actions-plan/src/source.rs` |

## Follow-up Cargo measurements

At `1c89788d087` on the Phase 3 branch, the Cargo queue cleared. The
[runner](rust-workspace-migration.md#repeat-a-warm-edit-on-the-current-workspace)
used the edits above with `test -p PACKAGE --lib -j1`, default features,
rustc 1.100.1 and the huacnlee Cargo 1.102.0 fork on Apple silicon.

| Package | Median | Range |
| --- | ---: | ---: |
| `crab-server-discussion-search` | 0.383 s | 0.373–0.395 s |
| `crab-server-dataset-conversion` | 0.548 s | 0.539–0.559 s |
| `crab-server-dataset-filter` | 0.477 s | 0.463–0.659 s |
| `crab-server-actions-plan` | 0.527 s | 0.513–0.576 s |

All five timed edits per package rebuilt only its library test target.
Cargo reported no blocking in the 20 timed samples. These numbers include
Cargo and test execution. A matched application comparison remains open.

## Phase 4 priorities

The [server roadmap](server-modularization.md#phase-4) turns these
priorities into separate PRs and review checkpoints.

1. Capture paired server checks, library test compilation and binary links
   with Cargo timings on an idle host. Check the rebuilt targets. Compare
   CI time to first focused result with total runtime and queue time.
2. Compare the [standalone peer test](../../server/tests/peer.rs) with the
   library harness before moving more peer tests. Include the binary build
   in end-to-end timing. The peer suite changed in 36 of 141 commits.
3. Profile [repository Cells](../../server/src/cells/repository/) and
   [dataset APIs](../../server/src/api/datasets/) before choosing another
   boundary. They changed in 69 and 35 commits respectively. Prioritize
   frequent edits that can run without storage, transaction or admission
   wiring. Keep those responsibilities with the server.

Counts use first-parent commits touching the former server source directory
in `64a5ea7fab0..382629d3b07`. Areas overlap. Search changed in 14 commits,
the dataset index in 14 and Actions planning in two. Change frequency helps
choose what to profile. It does not measure compiler cost.
