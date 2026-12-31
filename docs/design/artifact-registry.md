# Artifact registry contract

Declare an artifact in `crab.yaml` with a canonical name, repository-relative
path and kind. Optional fields include a description, labels and bounded
scalar metadata. A declaration alone never runs a stage or creates a version.

```text
Clean output → immutable version ← candidate
                                 ← staging
                                 ← production
```

Each label can point at a different version. Promotion changes the label
without copying file bytes.

## Create and promote a version

1. Run `crab artifacts version create --help` in the repository to select
   the artifact. A missing or dirty path blocks creation.
2. Creation hashes the output with BLAKE3. The immutable per-worktree
   manifest records the declaration, commit, content identity, size,
   timestamp and annotations. A different identity cannot reuse it.
3. For concurrent promotion, supply the expected version. Compare-and-swap
   reports both current and expected versions on conflict.

## Recover and download

The CLI keeps a local mirror for recovery, but a configured primary `crab://`
remote is canonical: list, show, get, version create, promote, and history
read and publish the remote manifest, payload, stage, and promotion records.

Remote downloads stream into a verified, non-overwriting destination and
preserve directory trees and modes. Shared GC reachability and automatic old-
version retention are deliberately not enabled until the artifact GC gate
passes.
