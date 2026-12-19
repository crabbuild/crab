# crab-vfs

`crab-vfs` mounts local or remote Git repositories through FUSE or NFS.
It combines a stable Git snapshot with a writable overlay and reads large
files on demand.

## Architecture

```text
MountSource
  ├── local .git / bare repository
  └── remote crab://, s3://, gs://, az:// source
          │
          ▼
blobless Git clone or local Git directory
          │
snapshot SQLite + overlay reconciliation + read-tree
          │
crab-read hydrator + shared chunk cache
          │
resolver (snapshot + overlay) → VFS engine → FUSE or NFS
```

`MountPipelineBuilder::execute` resolves the selected ref, prepares the
snapshot and overlay, then builds the indexes, hydrator, resolver and engine.
It starts workers only after preparation succeeds.

| Feature | Enables |
| --- | --- |
| `fuse` | FUSE sessions and mount lifecycle |
| `nfs` | NFS server |
| `gix-facade` | Optional Git facade |

Both mount backends require operating-system support.

## Mount lifecycle

| Task | Contract |
| --- | --- |
| Choose a source and pin a snapshot | [Mount preparation](docs/mounts.md) |
| Read Git, Xet or LFS bytes | [Verification and caches](docs/reads.md) |
| Update an open file | [Protocol read leases](docs/reads.md#protocol-read-leases) |
| Inspect changes or publish | [Overlay controls](docs/mounts.md#inspect-a-live-overlay) and [publication](docs/mounts.md#choose-paths-for-publication) |
| Stop a mount | [Task ownership](docs/lifecycle.md) and [control deadlines](docs/lifecycle.md#nfs-control-deadlines) |

Keep the pipeline owner alive through shutdown. A detached kernel mount alone
does not prove that callbacks, reads and cache cleanup have finished.

## Usage

Source detection requires `fuse` or `nfs`. This crate is not published to the
registry. Enable the backend in a consuming Crab workspace member.

```toml
[dependencies]
crab-vfs = { workspace = true, features = ["fuse"] }
```

Check how the parser distinguishes remote and local sources.

```rust
use crab_vfs::source::MountSource;

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let source = MountSource::parse("crab://models/team/project")?;
    assert!(matches!(source, MountSource::Remote { .. }));

    let local = MountSource::parse("./working-copy")?;
    assert!(matches!(local, MountSource::Local { .. }));
    Ok(())
}
```

For a real mount, construct a `PipelineConfig`, run
`MountPipelineBuilder::new(config).execute()`, and hand its engine/resolver to
the selected FUSE or NFS lifecycle. Use a `CancellationToken` and shut down
hydration workers before releasing the snapshot, overlay, or Git resources.

## Captured literal Git intent

Use the same captured catalog for the snapshot generation and its
`PointerReader`. Preserve the raw bytes of authenticated literal Git blobs.
See the [source adapter contract](docs/reads.md#captured-literal-git-intent).

## Native verification

The ignored `native_mount` tests require a dedicated Linux environment with
FUSE, the native NFS client and mount privileges. They perform OS file
operations through real mounts, including selected-ref/source-index checks,
canonical pointer reads and writable descriptor lifetime checks. Their in-memory
origin and shard hint do not establish Capsule catalog or hosted-provider
qualification.

From the repository root, run

```sh
cargo test -p crab-vfs --locked --lib --features fuse,nfs native_mount:: \
  -- --ignored --nocapture --test-threads=1
```

## Boundaries

- [`crab-read`](../crab-read/README.md) owns verified pointer reconstruction;
  VFS supplies it with mount context.
- [`crab-git`](../crab-git/README.md) owns repository URL and Git mechanics;
  VFS owns mount lifecycle and filesystem presentation.
- [`crab-cache`](../crab-cache/README.md) owns reusable chunk/cache contracts;
  VFS owns per-mount integration and invalidation.
