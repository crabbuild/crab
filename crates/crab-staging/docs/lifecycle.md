# Staging lifecycle and recovery

[Back to crab-staging](../README.md)

## Payload ownership and compaction

Ownership retirement removes each unowned file batch in one SQLite transaction,
including chunk rows, segment live counts and unreferenced payload inventory.
Prepared bodies are unlinked only after that transaction commits. A database
failure rolls back the batch; an unlink failure leaves an orphan for recovery,
not a missing live payload.

This shares one cleanup path across publication,
rollback and push, avoiding repeated per-file commits and inventory scans.

A direct-stream preparation retains each reused prepared Xorb in the same
transaction that selects its locator. The original recipe can then retire
without deleting bytes needed by the unsealed recording. Sealing transfers
retention to recipe leases; abort releases preparation retention and reclaims
only bodies with no other owner. Selection failures roll back these pins.

Segment payload inventory is also independent of file occurrence rows. An
in-flight recipe recording or sealed recipe retains reused segment bytes when
the original file retires. Reads and deduplication use that inventory; recipes
preserve every ordered occurrence separately. Batch rollback releases recording
retention, and cleanup removes inventory only after the last owner retires.

Compaction copies each retained payload once, then atomically moves inventory
and all committed/pending occurrence locators. Output reservation remains in
that transaction until the new body is durable. Readers capture file handles
with their locators, so unlink and reader-pool eviction cannot invalidate an
already captured segment read. Recovery reclaims unindexed compaction bodies
only after checking both segment registry and canonical payload ownership.

## Layout upgrades

Staging layout v3 upgrades the released v1 layout transactionally on writable
or shared open. It repairs inventory using the locators v1 readers used and
creates explicit external-publication ownership in the same transaction.

Old writers reject v3. Payload encoding stays unchanged. Missing dependencies or
failed schema installation leave v1 admission intact; deleted bytes cannot be
recovered by migration.

The unreleased v2 prototype is rejected and needs a
fresh staging root and restaging, rather than an implicit compatibility reader.

## Recovery contract

Opening writable staging runs recovery before creating or reusing its writer.
Recovery treats missing files differently from failed filesystem operations:

| Observed state | Recovery action |
| --- | --- |
| Sealed segment missing or shorter than its indexed size | Reject as staging corruption. |
| Current segment missing, with promoted chunks | Reject as staging corruption. |
| Current segment missing, with only pending rows | Discard those rows and reset its durable boundary. |
| Current segment has a torn tail | Keep complete recoverable records, truncate the tail, and update SQLite's boundary. |
| Current segment metadata lookup fails for another reason | Return the I/O cause before changing that segment's rows or boundary. |
| Orphan `current.seg.tmp` entry | Remove the entry; an already absent entry is harmless. |

`flush_pending` is the durability barrier before publication. `close` performs
that flush explicitly; dropping staging only releases handles. Recovery is not
a substitute for flushing a successful operation.

## Multipart cleanup

The multipart journal records provider sessions separately from chunk staging.
`find_abandoned` selects only expired leases whose last update predates the
grace cutoff. Invalid scan times return an error rather than a candidate list.

Cleanup must acquire the observed row revision with `claim_abandoned` before
contacting the provider. A scan result alone does not grant ownership; a
concurrent resume can make that result stale.
