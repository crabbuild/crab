# crab recovery

Crab scans interrupted operations internally. For an operator-initiated
repair, start with [`crab recover`](repository-recovery.md).

## Synopsis

```text
Interrupted upload → internal marker scan
Damaged content    → recovery plan and verified restore
Older root format  → offline upgrade with a backup
```

## Description

A crash can leave an in-flight marker in remote storage. The recovery
scan checks the outcome before retrying the operation or clearing stale state.

## Explicit Repository Format Upgrade

Inspect a configured direct repository without changing its format.

```sh
crab recover history upgrade-format --json
```

Follow the [offline upgrade procedure](repository-recovery.md#offline-storage-format-upgrade)
before applying. Stop writers, reconcile outstanding version-6 attempts
and preserve the entire root and matching keys. Managed authorities
require their own operator. Missing roots remain uninitialized.

## How It Works

1. Lists all inflight markers in the remote store.
2. For each marker:
   - Checks if the upload was actually committed (completed despite the marker).
   - If committed: cleans the marker.
   - If the marker is stale (from a dead process): cleans the marker.
   - If the marker is live (from a running process): retries the upload.
3. After recovery, runs post-ref cleanup:
   - Moves staging data to the cache.
   - Installs shard metadata.
   - Deletes files-DB rows for completed uploads.
   - Clears the inflight marker.

## When Does Recovery Run?

Recovery is triggered automatically:
- During push operations, before starting a new push.
- During `crab fsck --repair`, which detects and cleans stale markers.

## Related Commands

- [`crab fsck`](fsck.md) — detect and repair stale markers.
- [`crab staging clean`](staging.md) — clean local staging state.
