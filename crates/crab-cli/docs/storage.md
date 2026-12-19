# Direct object storage

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Create and ship a repository

Use a bucket you can write to and a new prefix. This example creates
a local directory and publishes a commit to S3. Replace `my-bucket` first.

```sh
mkdir my-project
cd my-project
printf '# My project\n' > README.md
crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
git remote -v
git log -1 --oneline
```

Look for a `crab://` remote and the commit **Initial commit**.
`crab configure` discovers credentials, initializes Git, installs the filter
and detects large files. `crab ship` stages, commits and pushes.

For Google Cloud Storage or Azure, substitute the matching
[provider URL](#supported-storage-backends) in the configure step.

### Choose tracking rules

Pass explicit tracking rules when you do not want automatic detection:

```bash
crab configure s3://my-bucket/my-project --no-auto-track
crab track '*.safetensors'
crab track 'datasets/**'
crab ship . -m "Track model and dataset files"
```

For separate Git steps, use Crab for large-file staging, then push through Crab's concurrent pipeline:

```bash
crab add .
git commit -m "Add project data"
crab push
```

A normal `git push` also works because Git invokes `git-remote-crab` for a `crab://` remote.

Preview a large operation with `crab ship . --dry-run -m "Preview"`.

## Why use the CLI

- **Own your storage:** Keep repository data in a bucket governed by your organization
- **Keep Git:** Clone, branch, commit, merge, push, fetch, and review with familiar commands
- **Upload changed chunks:** Content-defined chunking and content-addressed deduplication reuse content across file versions
- **Download on demand:** Lazy clones keep pointer files until you hydrate the files your workspace needs
- **Recover disk space:** Dehydrate clean files back to pointers without deleting their remote content
- **Automate with stable output:** Long-running commands support JSON, JSON Lines (JSONL), error codes, progress events, and cancellation

## How the CLI works

For a tracked `model.bin`, the Git commit contains a pointer. The local
staging area holds the bytes until the helper can publish them.

```text
model.bin
  └─ Git filter (.gitattributes)
       ├─ pointer → Git commit
       └─ chunks  → local staging
```

```mermaid
sequenceDiagram
    participant Git
    participant Helper as git-remote-crab
    participant Store as Object storage
    Git->>Helper: Push committed branch
    Helper->>Store: Upload required chunks and metadata
    Store-->>Helper: Confirm stored data
    Helper->>Store: Publish ref update
    Store-->>Helper: Confirm publication
    Helper-->>Git: Report push result
```

A push must leave the remote branch unchanged if required content fails to
upload. To follow the reverse path, see [hydration](workflows.md#lazy-clone).

## Move large files between storage roots

Crab CLI can host a serverless Git remote without Crab Server. For managed
repositories, use [Crab Server over HTTPS](repositories.md) so the server
authorizes reads and coordinates writes. Both products read the same Git
snapshot. Changing the storage root also changes where they look for shared
Xet data.

Use `crab storage copy-content` for an **offline operator handoff** within
one trust boundary. The operator needs provider credentials for both roots.
Keep writers and garbage collection stopped on both sides through verification
and cutover. Retain the original backup until the new location passes checks.

1. Restore the same consistent Git snapshot (`v2/`, including its referenced
   objects) at the destination if the physical repository changes. Keep that
   destination private. The command neither copies Git nor publishes refs.
2. Set each root to the bucket URL for a standalone remote or the full
   `storage.url` for a managed deployment. Supply the physical repository
   prefix relative to each root. Use provider URLs and credentials from the
   environment. A hosted access token cannot authorize this operation.
3. Copy dependencies. For example, to restore a managed backup to a new
   standalone S3 bucket, run the following after restoring Git.

```sh
crab storage copy-content \
  --from-root s3://managed/repositories --from-prefix team/project \
  --to-root s3://recovered --to-prefix team/project --json
```

4. Verify with a clean client restricted to the new bucket. Compare refs,
   commit IDs and file contents with the backup. Check the provider and any
   replication settings before enabling writes.

```sh
crab clone --no-lazy crab://recovered/team/project restored
cd restored
git fsck --strict
crab lfs fetch --all
```

When a direct clone names a different location from the tracked `crab.toml`,
Crab records the clone URL in `.crab/local.toml` before checkout. Git history
and tracked policy stay unchanged. Native hydration and LFS use this local
location while it matches the direct Git `origin`. An HTTPS origin cannot
activate that override. The command does not migrate provider credentials,
replication settings or access policies.

For the reverse direction, [pin server adoption to the reported snapshot](../../crab-server/docs/git.md#recovering-large-files).
The command checks the visible Git state before and after copying. A state
digest identifies that snapshot. The handoff spans several independent writes.
If it changes, stop writers and restore matching snapshots before retrying.

The transfer verifies catalogued shards and xorbs, checks native pointer
bindings and copies each distinct reachable LFS version, including past
commits. It never enumerates the shared bucket. Catalogued objects can
contain deduplicated data shared with other repositories. Treat them as
whole objects and keep them inside the same trust boundary.

An interrupted transfer can leave verified objects in place. Retry the same
command. Conflicting content fails the transfer. The JSON report separates
objects checked (`xet_objects`, `lfs_objects`) from new writes (`xet_created`,
`lfs_uploaded`). A retry can still transfer bytes to check existing content.
For full service recovery, preserve the [durable Cellar state](../../crab-server/CELLAR.md#object-storage-layout)
as well.

## Supported storage backends

Crab accepts provider-prefixed URLs during setup, then records a canonical `crab://` Git remote:

| Backend | Configure with | Common credential sources |
| --- | --- | --- |
| Amazon S3 | `crab configure s3://bucket/repository` | AWS shared profiles/SSO, web identity, ECS or EC2 role, access-key environment variables |
| S3-compatible storage | `crab configure crab://bucket/repository --provider s3` | Access-key environment variables and `AWS_ENDPOINT_URL` |
| Google Cloud Storage | `crab configure gs://bucket/repository` | Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS` |
| Azure Blob Storage | `crab configure azure://container/repository` | Workload or managed identity, connection string, account key, Shared Access Signature (SAS) credentials |

Never commit cloud credentials or place secret values in `crab.toml`. Read the [authentication guide](https://crab.build/docs/cli/authentication/configuration) for provider-specific setup.
