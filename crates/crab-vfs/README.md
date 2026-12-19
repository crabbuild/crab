# crab-vfs

`crab-vfs` mounts local or remote Git repositories through FUSE or NFS.
It combines a stable Git snapshot with a writable overlay and reads large
files on demand.

## Architecture

A **snapshot** records the Git tree at one commit. The **overlay** records
local changes. The [resolver](src/resolver.rs) combines them when an
application opens a path. Try the three cases in the [resolver tests](src/resolver_tests.rs).

![An unchanged README comes from the snapshot, an edited model comes from the overlay, and a deleted CSV disappears from the mounted view.](../../diagram/crab-vfs-architecture/overlay.svg)

Start with [mount preparation](docs/mounts.md) for source selection.
For unexpected file contents, follow [a read](docs/reads.md) from the
captured snapshot to the bytes returned to the client.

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
