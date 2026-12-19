# Prepare and read a staged push

[Back to crab-staging](../README.md)

```text
Deferred batch → compare every path with the locked Git index
  ├─ All match → publish the batch and consume delegation markers
  └─ Mismatch  → retain the lease
```

## Git handoff and push retirement

Native add owns its batches until its Git-index transaction succeeds or rolls
back. Git-clean cannot acknowledge Git's subsequent index replacement. It
instead delegates a complete verified lease after payload flush, before returning
a pointer.

Native `--defer` delegates the same way. Delegation freezes the
completed batch and requires all of its paths to be handed off, with no active
preparation. It does not create a published path head.

Explicit staging maintenance holds Git's index lock, checks bounded pointer
blobs and publishes only batches whose every path matches the index. A missing
or different index entry retains its lease, including native `--defer` work and
older unpushed history. Publication consumes its delegation markers atomically.

Push discovers pointers in selected Git history, loads only
their published or delegated recipes, then captures exact eligible leases.

Retirement releases only captured owners after remote publication; newer handoffs
and active native transactions survive. Publishing a newer head never cancels
another caller's open lease. Failed Git conversion can leave a retained handoff;
reconciliation and abandoned-handoff reclamation still need qualification.

`StagingPushSnapshot::begin` fences retirement before recipe selection;
`capture` pins exact selected leases. Call `commit` only after confirmed remote
publication. It records a committed journal before retiring captured owners.
Drop clears the reader marker and discards an uncommitted snapshot when no
sibling reader prevents cleanup. Deferred journals remain for exclusive
maintenance; native and uncaptured leases remain owned throughout.

Mounted commits publish single-file batches with
`StagingAreaReadOnly::mark_batch_history_published`. Their distinct history
owners preserve earlier unpushed versions instead of replacing a worktree path
head. Publication is transactional, rejects active native/delegated handoffs,
and preserves the existing prohibition on rolling back published batches.
Push snapshots retire these owners after confirmed remote publication.

`StagedFileReader` captures a retained recipe and fences concurrent push
retirement for one read operation. It locates recipe pages by byte range and
uses the bounded coalesced reader, opening each selected prepared source once
per operation.

Returned ranges verify chunk identities and coverage; complete
files additionally verify their BLAKE3 hash. Reads require local authority for
the selected terms. Its temporary pin journal is removed even while sibling
readers remain active; payload reclamation belongs to push or exclusive
maintenance.
Shared-open filesystem/index admission runs off the Tokio worker.

File readers queue asynchronously behind an active clean writer using the existing
120-second staging admission budget. `open_with_cancel` interrupts that queue
without blocking a runtime thread and joins started metadata work before return.

The tokenless `open` API shipped in `v2.0.0-alpha.1` delegates to the same path;
cancellation-aware CLI, desktop and VFS owners supply their existing read token.
Selected corruption and admission exhaustion remain errors, never origin fallback.

`StagedFileReader::into_pin` transfers the captured recipe into a
`StagedFilePin` for an open unpublished file. It retains a metadata connection
and an individually locked ready marker, releasing ordinary shared staging
admission. Writers and confirmed push retirement can proceed while the file
remains open.

Read snapshots retain recipe metadata without capturing path
leases or granting publication authority. Later reads reacquire shared staging
admission and verify bytes through the same recipe reader.

Maintenance preserves a ready pin while its OS lock is held, including across
PID namespaces. Dropping the pin releases its journal and marker; physical
payload reclamation stays with maintenance. Interrupted cleanup is recoverable
after the marker lock is released. Ownership IDs retain their opaque 64-hex
shape and use UUID entropy rather than process-local PID/clock counters.

## Bounded residual reads

The coalesced residual reader uses `CoalescedChunkReadPlan::read_next_bounded` after all
selected requests are appended. One prepared source is opened and fully verified
once, then retained as a format-bounded serialized body while decoded batches obey
the caller's count and byte limits. A single oversized chunk may exceed the byte
target to make progress; its format limit still applies. Returned chunks own their
allocations.

Source descriptors are pinned before worker admission, and cancelling
a pending read preserves its result for the next call.

The public `read_next`
method retains the complete-source behavior shipped in v1.2.4; it shares the same
source and chunk verification. Canonical callers should migrate to the bounded
method; removing the released method requires a breaking library release.

Native intent recovery may preserve caller-attested committed recipes under
canonical history owners before rolling back an old Git index state.
`preserve_publication_history` accepts only verified recipe roots belonging to
that unresolved intent. It leaves the original intent intact on cancellation or
error, so interrupted preservation can be retried before rollback.
