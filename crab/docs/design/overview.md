# How the Crab CLI stores a Git repository

For team hosting, see the [Crab Server architecture](../../../crates/crab-server/docs/architecture.md).
This guide follows a file through a serverless `crab://` remote. The
[CLI setup guide](../../../crates/crab-cli/README.md) covers installation
and the first push.

![On add, the filter stages file data and gives Git a pointer. On push, the helper uploads dependencies before updating the ref.](../../../diagram/crab-cli/git-paths.svg)

## From a working file to object storage

1. [Track](../guides/track.md) a path pattern. Git uses the Crab filter for
   matching files. When you [add a file](../guides/add.md), Git records a
   pointer and Crab stages the data needed to reconstruct it.
2. Crab splits the content into chunks. The [Xet crate](../../../crates/crab-xet/README.md)
   packs chunks into objects called xorbs. Shard metadata records how to
   reconstruct the file. Identical chunks can share stored bytes.
3. A Git commit records the tree containing the pointer. Until publication,
   [staging](../guides/staging.md) may hold the only copy of new file data.
4. On push, Git starts `git-remote-crab`. The helper sends the required
   objects and metadata before publishing the new ref. The
   [publication protocol](capsule-publication-protocol.md) describes how
   writers coordinate updates and recover interrupted operations.

## Reading the file

A [lazy clone](../guides/clone.md) can leave pointers in the working tree.
Use [fetch](../guides/fetch.md) to warm the cache or
[hydrate](../guides/hydrate.md) to replace a pointer with file contents.
The [read layer](../../../crates/crab-read/README.md) resolves the selected
revision, locates the chunks, and checks that reconstruction matches the pointer.

## Troubleshooting

| Symptom | Start here |
| --- | --- |
| Git cannot find the remote helper | [Check the installation](../guides/doctor.md) |
| A file still contains a pointer | [Check hydration state](../guides/status.md) |
| Local disk usage is high | [Inspect disk usage](../guides/du.md) and [cache retention](../guides/cache.md) |
| A push stopped before completion | [Inspect recovery state](../guides/recovery.md) before removing local data |
| Stored content fails verification | [Check repository integrity](../guides/fsck.md) |
