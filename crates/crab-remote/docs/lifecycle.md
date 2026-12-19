# Shared helpers and lifecycle

[Back to crab-remote](../README.md)

`objects` owns bounded tree reads, deterministic tree edits and encoding,
commit encoding, and Git object identities. `prepare` owns normalized packs and
hydrated content artifacts used by remote commits and recovery. File bodies and
caller admission policy stay outside the object helpers.

Capsule publication preparation queries only outgoing file bindings and
candidate shard/xorb identities from its captured catalog roots. All three key
sets and their dependency pages share one query budget. Candidate identities
still need collision checks when a new file reuses historical artifacts; they
cannot be inferred only from existing file bindings.

The caller retains its ref leases and GC fences through lookup, payload verification and commitment.
This does not change physical content-proof limits or authorize a newer view.
Full catalog inspection remains an explicit maintenance operation.

## Run local Git commands

The `local` feature owns explicit Git and Crab subprocesses, capabilities
handshake, bounded I/O, cancellation, hook isolation, repository leases, filter
configuration, and exact command-path quoting. `transfer` owns direct clone and
fetch snapshots used by the SDK while local ref, shallow, and worktree state
remain under Git locks.

Nested Git calls use the compatible Crab executable's `git-forward` capability
and the launcher's process-scoped `CRAB_INTERNAL_GIT_EXECUTABLE` binding. Git
runs at its selected installation path; copying a Windows installation wrapper
loses its relative payload and custom Unix wrappers can require adjacent files.

Forwarding preserves argv and standard streams before CLI configuration loads.
The launcher owns a Unix process group or Windows kill-on-close job and stops
the owned tree before draining pipes on explicit cancellation.

## Drain publication callbacks

Every publication callback retains its terminal outcome while leases and
heartbeats drain. Missing historical proof stays indeterminate; current ref
equality never invents attribution. Protected receive remains server-authorized
and cannot be invoked as a client-authorized commit.
