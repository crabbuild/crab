# crab mirror

Mirror a Git repository into a Crab remote backed by object storage.

```text
Source Git remote → mirror clone → Crab remote with original refs
Raw file prefix   → crab import  → new repository history
```

## Synopsis

```text
crab mirror [OPTIONS] <SOURCE> <DESTINATION>
```

## Description

`crab mirror` copies the full Git namespace from any Git remote or local Git
repository into a `crab://` remote. It preserves commit SHAs and refs exactly by
using Git's mirror clone, fetch, and push behavior. It does not rewrite history
or convert repository contents into Crab-native tracked files.

Full mirroring initializes a genuinely empty destination prefix before reading
its refs, preserving the source's symbolic HEAD as its initial default branch.
Existing repositories still require a valid authenticated v2 root;
mirroring does not repair missing or invalid metadata in place. Integrity
inspection (`--check`) remains read-only and requires an initialized destination.

All source refs are preserved, including `refs/remotes/crab/*`. The destination
remote does not write tracking refs into the source cache after a push, so those
names cannot be overwritten or mistaken for destination-only data during planning.

On later runs, the same command syncs the existing mirror. Crab updates the
bare cache from `SOURCE`, compares the cache refs with `DESTINATION`, and skips
the Git push when the refs already match. In that no-op case Crab also skips the
LFS scan by default.

Relative local source paths are resolved from the invocation directory before
the persistent cache is created, so later cache updates keep using the same
repository regardless of the cache directory's location.

When refs changed, Crab mirrors Git LFS payloads before publishing refs. It
fetches LFS objects for changed source tips and uploads only the changed LFS
object IDs that are missing from `DESTINATION`.

`crab clone --eager` detects those LFS pointers and configures Crab's LFS
transfer agent before checkout, so mirrored LFS files are materialized from the
destination object store during the first checkout. Lazy clones retain pointer
files until `crab lfs pull` or a later LFS checkout.

This is different from `crab init --mirror`, which configures a normal
developer repository to keep GitHub or GitLab for code review while Crab stores
large-file content.

## Options

| Option | Default | Description |
|--------|---------|-------------|
| `--cache-dir <DIR>` | Crab cache root | Exact bare mirror cache directory to use |
| `--no-atomic` | `false` | Push refs without Git's `--atomic` option |
| `--skip-lfs` | `false` | Skip Git LFS object mirroring |
| `--force-lfs-check` | `false` | Verify all LFS objects even when refs are already in sync |
| `--json` | `false` | Emit one structured result envelope |
| `--jsonl` | `false` | Emit a JSONL stream with the terminal result |

## Behavior

On the first run, Crab creates a persistent bare mirror cache. The cache root
and files created by child Git processes are private to the current user; an
existing cache that does not meet that ownership boundary is refused.

Crab initializes the cache, records a mirror refspec, and fetches an exact
source advertisement:

```text
git -C <CACHE> init --bare --object-format=sha1
git -C <CACHE> config remote.origin.url <SOURCE>
git -C <CACHE> config remote.origin.fetch '+refs/*:refs/*'
git -C <CACHE> config remote.origin.mirror true
git -C <CACHE> fetch --no-auto-gc --prune origin '+refs/*:refs/*'
```

On later runs, Crab replaces those three owned settings and repeats the exact
advertisement and fetch. It does not retain extra source URLs or refspecs from
an earlier invocation.

It then points a `crab` Git remote at `DESTINATION` and compares source refs
with destination refs:

```bash
git show-ref
git ls-remote --refs crab
```

If the refs match, Crab skips the Git push. Pass `--force-lfs-check` to run a
full LFS verification anyway.

If refs differ, Crab mirrors changed LFS objects unless `--skip-lfs` is set,
then pushes Git refs and objects with:

```bash
git push --mirror --atomic crab
```

`--mirror` is destructive by design: destination refs that no longer exist in
the source are deleted.

## Examples

Mirror GitHub to Crab:

```bash
crab mirror https://github.com/org/repo.git crab://my-bucket/mirrors/org/repo
```

Reuse an explicit cache directory:

```bash
crab mirror \
  --cache-dir /var/tmp/crab-repo-mirror.git \
  git@gitlab.com:org/repo.git \
  crab://my-bucket/mirrors/org/repo
```

Mirror Git refs only:

```bash
crab mirror --skip-lfs https://github.com/org/repo.git crab://my-bucket/org/repo
```

Repair or verify LFS content without changing already-mirrored refs:

```bash
crab mirror --force-lfs-check https://github.com/org/repo.git crab://my-bucket/org/repo
```

## Requirements

- `git` must be installed.
- Git needs `git-remote-crab` on `PATH`. From the Crab source checkout,
  run `make -C crab install` to install the CLI and helper.
- `git-lfs` must be installed unless `--skip-lfs` is used.

## Related Commands

- [`crab clone`](clone.md) - clone a Crab repository.
- [`crab lfs`](lfs.md) - inspect or transfer Git LFS objects.
- [`crab init --mirror`](mirror-mode.md) - configure GitHub/GitLab coexistence
  for a developer repository.
