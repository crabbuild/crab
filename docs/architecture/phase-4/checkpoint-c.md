# Phase 4 checkpoint C

**Open.** Xet placement and issue pagination have independent test targets.
Keep application integration as a merge gate. The first Phase 5 candidate
is issue listing after the server paths below pass.

## What an edit rebuilds

Compare the [step 27 baseline](README.md) at `2e396faf681` with the
pilot tree at `88b092f3717`. Counts include the root package and
deduplicate Cargo package identities. The second column in each pair
includes build and development edges.

| Target | Baseline normal | All | Pilot normal | All |
| --- | ---: | ---: | ---: | ---: |
| crab-server | 754 | 777 | 759 | 782 |
| crab-server-xet-index | In server | In server | 256 | 278 |
| crab-server-discussion-search | 8 | 8 | 17 | 31 |
| crab-server-cell-client | In server | In server | 25 | 29 |

Use `cargo tree --locked -p PACKAGE --edges normal --prefix none --format '{p}'`,
strip repeat markers and count unique lines. Repeat with `normal,build,dev`.
The application gained five private libraries. Search gained cursor codecs
and a development dependency on SQLite. Xet still pulls in metadata.

For a single change to [Xet](../../../server/crates/xet-index/src/lib.rs),
[a cursor](../../../server/crates/discussion-search/src/page.rs) or the
[ordering schema](../../../server/crates/discussion-search/src/issue_order.sql),
[affected selection](../../../scripts/check_affected.py) returned exactly
the owning library and `crab-server`. Workspace manifest and lock changes
have broader impact. Both libraries build without UI assets.

From the repository root, check one pilot and run both suites including
the SQLite integration tests.

```sh
cargo check --locked -p crab-server-xet-index
cargo nextest run --locked -p crab-server-xet-index -p crab-server-discussion-search
```

## Warm edit time

On the same M2 Max host and toolchain as step 27, the [runner](../../../scripts/measure_rust_edit.py)
alternated one equivalent literal edit five times after warmup. Default
features, locked, one job, library check or library tests. Times in seconds.
Each row rebuilt the named library or its unit test three times. Cargo
reused artifacts for the other two edits. See [raw samples](checkpoint-c.jsonl)
for exact commands, edits, rebuilt targets and waits.

| Edit | Action | All five median | All five range | Rebuild median | Peak MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| Xet chunk batch | check | 0.549 | 0.413–0.777 | 0.550 | 191.5 |
| Xet chunk batch | test | 0.930 | 0.444–2.209 | 0.965 | 298.4 |
| Cursor length | check | 0.303 | 0.244–0.707 | 0.321 | 172.8 |
| Cursor length | test | 0.538 | 0.251–0.699 | 0.568 | 174.1 |
| Search term limit | check | 0.309 | 0.244–0.321 | 0.311 | 172.9 |
| Search term limit | test | 0.493 | 0.253–0.547 | 0.510 | 173.7 |

The matched term-limit control rose from 0.292 to 0.309 s for checks and
0.431 to 0.493 s for tests. All five baseline samples rebuilt. The new
library covers more behavior, with a small cost to that existing loop.
Neither pilot had an isolated target for the new edit at step 27.

An earlier Xet check took 182.286 s including a compiler memory wait
during a concurrent server check. The repeat above had no reported Cargo
waits. Shared host activity can still affect the range. At 19:03 UTC on
2026-12-31, [the first stacked PR](https://github.com/crabbuild/crab/pull/1235)
had waited over 18 minutes without a focused CI result. Execution time
and time to first result remain unknown.

## Compatibility and costs

The six private libraries passed 25 focused tests together. The
architecture and affected-selection suites passed 43 and 6 tests.
Scratch probes below supplement the committed tests.

- [Operation IDs](../../../server/crates/cell-protocol/src/lib.rs) changed
  in [the earlier cutover](https://github.com/crabbuild/crab/pull/1184).
  Compare steps 37–42 with `12edaa5919c`, after that cutover. Across
  eleven Cell families all 944 macro registrations matched by family,
  read/write kind, handler, wire name, derived number and test scope.
  This includes 73 test entries, 470 repository entries and 17 Xet entries.
  Only the release handler module prefix was normalized. The historical
  numerical inventory is unsuitable for this comparison.
- [Receipt replay](../../../server/src/cells/application/receipts.rs)
  and Xet placement ran in a scratch native Cellar harness with unrelated
  services stubbed. Rejected writes rolled back and replay after expiry
  returned the recorded bytes. The push receipt exception remains.
  Scripted ingress covered bounded retries and admission closure.
- Both server Xet scenarios passed against a scratch SQLite client
  exercising the extracted dispatch. The child process was killed after
  publication and a new client resumed candidate sharing from disk. This
  bypassed native owner replacement and object-store recovery.
- [Archive collection](../../../server/src/cells/agents/archive.rs) still
  syncs its next wake before deletion. Scripted storage exercised early
  wake, absent owner, cancellation, lost acknowledgement, retry from
  saved locators, development root retention and the eight-delete cap.
  A missing object completes its locator. A failed delete retains it.
- The Xet and issue order schemas are byte-identical to their predecessors.
  [SQLite tests](../../../server/crates/discussion-search/tests/issue_order.rs)
  tracked counts across moves and deletion. A 31-row seek among 8,192
  tied issues stayed below 2,000 VM steps for both sort keys and directions.
  Cursor tests covered wire bytes, scope changes and expiry. Source
  comparison confirmed identical visibility digest inputs and unchanged
  authorization calls in issue and pull list handlers.
- No added object operations identified by inspection. The Xet database
  budget remains 5,000,000,000 bytes. Request counts, transferred bytes
  and enforcement under load still need measurement.

## Remaining application work

The [Xet adapter](../../../server/src/cells/xet_index.rs) implements the
store on the current transaction. The domain has no dependency back to
the application. Repository dispatch and handlers still depend on each
other through transaction access. Agent commands still call API helpers.
The [owner](../../../server/src/cells/application/mod.rs) still holds a
weak server reference for callbacks. Ingress, Quorum and registry queues
remain in the [client](../../../server/src/cells/client.rs).

The server library check hit a 260 s cutoff during type checking.
It surfaced an obsolete release re-export, removed in the dispatch change.
The step 27 check was interrupted at 715 s. Neither attempt establishes
an application timing or a speedup. Strict package lint passed with
`--no-deps`. Dependency lint still flags the same two unused metadata
methods reproduced on `12edaa5919c`.

Before widening the split, run the server's [restart and replay tests](../../../server/src/cells/operation_tests.rs),
[Quorum](../../../server/src/cells/quorum/tests.rs), native ownership and
alarm recovery, [cold Xet replacement](../../../server/src/cells/xet_index_tests.rs)
and [scoped issue listing](../../../server/src/cells/repository/search/results_tests.rs).
Verify authenticated access, public visibility and membership changes at
the HTTP boundary. Start Phase 5 with the [issue handler](../../../server/src/api/issues/mod.rs)
and its existing repository, principal and membership checks. Keep policy
out of the query library. Full-system qualification remains deferred.
