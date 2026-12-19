# crab-git

Git discovery, refs, object traversal and pack processing live here.
Callers decide who can access a repository and how to publish changes.

## Follow a file

```text
Revision → commit → tree entry → Git blob
                                  ├─ ordinary bytes
                                  ├─ Crab pointer
                                  └─ Git LFS pointer
```

Start with [pointer detection](src/pointer_detect.rs) and the
[classification tests](src/pointer_detect_tests.rs). A pointer identifies
external content. The caller selects the authorized reader.

| Task | Reference |
| --- | --- |
| Open a worktree and locate objects | [Repository and pack mechanics](docs/repositories.md) |
| Walk files with bounded reads | [Pointer discovery and checkout](docs/pointers.md) |
| Validate incoming packs and install thin packs | [Receive and scratch limits](docs/receive.md) |

## Usage

```rust
use crab_git::{PointerKind, RepositoryUrl, classify};

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let repository = RepositoryUrl::parse("s3://models/team/repository")?;
    assert_eq!(repository.bucket, "models");
    assert_eq!(repository.repo_prefix, "team/repository");

    let blob_bytes = b"ordinary Git content";
    match classify(blob_bytes) {
        PointerKind::Crab(pointer) => println!("Crab file: {} bytes", pointer.size),
        PointerKind::Lfs(pointer) => println!("LFS object: {} bytes", pointer.size),
        PointerKind::NotAPointer => println!("ordinary Git blob"),
    }
    Ok(())
}
```

For a local repository, use `discover_git_dir_from` and the ref helpers before
walking objects. `walk_reachable` returns the Git objects and Crab pointers
needed by the push pipeline; it does not upload anything.

## Feature flags and boundaries

- Default features keep the crate on the focused `gix-*` building blocks.
- `process` exposes `process::OwnedChild`: Unix process-group and Windows job
  ownership with non-releasing exit polling, tree signalling and reaping. Callers
  select cancellation/grace/output limits and join pipe workers after stopping
  on errors. The CLI and desktop share its Darwin exit-race handling.
- `facade` enables the optional high-level `gix` repository facade for callers
  that need it.
- LFS pointer parsing belongs here, but LFS object bytes belong to
  [`crab-lfs`](../crab-lfs/README.md).
- Object-store paths and transport belong to [`crab-storage`](../crab-storage/README.md).
- Filesystem-free remote reads belong to
  [`crab-remote-git`](../crab-remote-git/README.md).

Errors preserve the distinction between malformed Git input, invalid refs,
pack corruption, and unsupported fetch conditions so higher layers can make a
user-facing decision without re-parsing error strings.
