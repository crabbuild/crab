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

### Reduce requests for repeated branch pushes

Upgrade all clients, servers and maintenance tools that read this repository
before enabling [branch grants](../../crab-coordination/docs/leases.md#revocable-branch-grants).
Older readers can reject the new control and ref records. Use a consistent
object-store endpoint with conditional writes and full-object SHA-256 support.

```sh
git config --local crab.directRefGrants true
crab push origin main
```

The first eligible fast-forward registers the branch. Later Git-only pushes
can use two reads and two writes, including a verified capsule upload.
Registration, compaction, shared files, retries and missing checksum receipts
can cost more.

For an explicit remote with a single unchanged URL, the CLI reads the
effective Git configuration once. Eligible fast-forwards can build a pack in
memory from up to 1,024 verified objects totaling 32 MiB. Each object and
the compressed pack are limited to 4 MiB. At 2 MiB of input and above,
up to four groups can compress independently, each with a 4 MiB output
limit. Crab reconstructs the ordered pack and checks every object against
the local walk before uploading it.
For short merge branches, Crab checks both parents of prior merges to
identify the exact incoming commits. If the bounded walk cannot prove
the fork, Git lists the full incoming range. Shallow history, Xet or LFS
pointers and over-budget updates use the full Git path.
After a sweep or handoff the writer registers again.

To stop creating grants, unset the setting in each writer. Existing grants
remain until an upgraded exclusive sweep or handoff revokes them. Keep
the upgraded tools for other control format changes as well.

### Defer compaction on a standalone test remote

Experimental root format 3 keeps each new ref head within 4 KiB. It moves
Git packing of historical runs and catalog checkpointing to maintenance.
It needs no background service. Readers follow one history page per three
older updates until the last checkpoint.

In an existing checkout, protocol v2 can list tips and finish an unchanged
fetch without reading these pages. A fetch or pull that needs objects uses
the heads captured for that advertisement. Within one session, Crab can
retain up to 8 MiB of verified reads of at most 64 KiB each and rechecks
the evidence on reuse. For a single advertised ref, small visibility
sections can share one read across header and full-section verification.
Read admission and mutable discovery still contact storage.

In addition to that range cache, direct fetches and applied repacks can
reuse an authenticated capsule for history, Git metadata and pack data.
Each operation admits up to 64 MiB of read-ahead, including cache overhead,
for capsules up to 1 MiB each. This
reduces requests on long runs of small pushes. A selective read can transfer
extra bytes. Larger capsules retain range reads. The cache expires with the
operation and never supplies mutable refs or credentials.

**Older clients cannot open format 3.** Keep managed, protected and replicated
repositories on format 2. Initialization, upgrade preview and apply reject
configured replication, including read replicas. There is no in-place downgrade.

For a new standalone test remote, run the following from a Git checkout,
replacing the bucket and prefix with an unused location.

```sh
crab init --linked-refs crab://bucket/new-repository
crab recover history upgrade-format --linked-refs --json
```

The preview reports format 3. Initialization writes the linked root directly.
An existing remote in a different format fails the explicit request without
changing its root.

For an existing format 2 test repository, take a complete backup first.

1. Follow the [offline upgrade precautions](../../../crab/docs/guides/repository-recovery.md#offline-storage-format-upgrade).
   Stop every writer and upgrade all readers and maintenance tools.
2. From the checkout, preview the change. Confirm the repository ID and target 3.

   ```sh
   crab recover history upgrade-format --linked-refs --json
   ```

3. Apply once. Check that the repository ID stayed the same, the epoch changed
   and a fresh clone has the expected tips and file bytes.

   ```sh
   crab recover history upgrade-format --linked-refs --apply --json
   ```

4. Resume compatible writers.
   Check `git ls-remote origin` and verify a cold clone after maintenance.
   The per-ref safety limit is 32,768 uncheckpointed leaves. Repack well
   before that limit to bound read time and checkpoint work.

### Automatic repack after a push

On a standalone Format 3 checkout, `crab push` and `git push` through the
Crab helper can schedule a one-shot repack. When the largest updated ref
reaches a multiple of 128 pending updates, a successful CLI session can
start one worker as it exits. A `--stdin` stream hands off on completion.
Push acknowledgment never waits for a checkpoint.

The worker waits for 12 quiet seconds in the local audit log, for up to
two minutes. Overlapping pushes share a worker in the same checkout.
It reopens the configured remote and checks the storage target, prefix
and root digest before applying the maintenance policy with two expected
readers. Keep the checkout and its credentials available after the push.

Before taking ownership of a due repack, the worker checks up to 16 reader
leases. If it finds an active reader, it waits eight seconds and checks
once more. A second busy result defers the pass. These checks cost up to
32 background GETs before retries. Explicit maintenance skips this delay.
Lease checks are advisory. Readers that arrive later can still overlap the
repack, and reads before publication still traverse pending history.

When a checkpoint covers every advertised ref, Git protocol v2 fetches can
reuse verified local ranges without rewriting the history cache. New pushes
resume history caching until the next checkpoint. When recording a new
fast-forward, the checkpoint skips objects already reachable from the
previous tip of that branch. Cold clones still receive the full history.

Automatic repack does not run GC. To disable it for this checkout, run
`git config --local crab.autoMaintenance false`. Use
`git config --local --unset crab.autoMaintenance` to restore the default.

### Schedule one Format 3 maintenance pass

Run from a standalone checkout after a batch of writes and before independent
readers fetch or pull when you need an explicit checkpoint decision.

```sh
crab maintenance plan --expected-readers 2 --json
crab maintenance run --expected-readers 2 --json
```

`plan` reads storage without publishing. `run` evaluates the current state
again, so a scheduler can call it directly. Both start with visible heads.
For each expected reader the planner estimates one request per pending
update before repack and 16 plus eight per checkpoint pack afterwards.
It repacks when the estimated savings exceed one request per update plus
32, or at 1,024 pending updates even with the default of one reader.
Shared history can inflate the initial count. Crab checks the verified,
deduplicated count before acting.

`--max-repack-bytes` defaults to 512 MiB of selected compressed Git packs.
It does not cap metadata, sidecars, dependencies or bytes read to plan.
Check `reason` and `published`. Retry a busy or changing repository later.
For `over_budget`, schedule a larger budget or use explicit `crab repack`
before reaching the per-ref limit.

**Schedule GC separately in a quiet window.** An applied repository sweep
can revoke direct writer grants. It requires a checkpoint with no pending
updates and enough eligible bytes after the grace period. For example,
preview a 64 MiB minimum, then run if appropriate.

```sh
crab maintenance plan --gc-min-bytes 67108864 --json
crab maintenance run --gc-min-bytes 67108864 --json
```

Each invocation can list the repository. An eligible run rechecks the
root and tips, then recomputes reachability under the normal GC fences.
A preview never authorizes deletion.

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

## Direct push admission

Upgrade all clients and services that read GC control before enabling
direct pushes with this version. Older strict readers reject the new
writer history after a sweep. Grant write, LIST and delete access to
repository publication pins. Use storage with strongly consistent LIST.
Never manually remove pins during a handoff.

An ordinary single-branch `crab push` that proves a Git-only fast-forward
uses a short-lived repository pin. An interrupted push or uncertain
commit can delay a switch or collection for up to five minutes plus a
24-hour quarantine, longer with clock skew. Retry after that window.
See [direct Git publication](../../crab-coordination/docs/leases.md#direct-git-publication)
for the recovery rules.

### Ordinary direct pushes

Each `crab push origin main` reads the root and branch together after
admission. The CLI still checks publication authority and releases the pin
before exit. No background service is required.

For format-2 Git-only fast-forwards, Crab keeps up to 15 small Git capsules in
`crab-push-leaf-*` files in the worktree Git directory (960 KiB total).
These files can contain committed content. Remove them to discard the
cache. During compaction, missing or mismatched entries cause a verified
read from storage. The cache never supplies remote tips or permissions.

### Stream consecutive Git updates

For a producer that needs each commit published independently, keep one
CLI process open for an existing branch. In a checkout with two new
linear commits on top of the remote tip, run the following.

```sh
git rev-parse HEAD^ HEAD | crab push origin --stdin refs/heads/main
git ls-remote origin refs/heads/main
```

Send one full lowercase commit ID per line. Wait for `ok <id>` before
sending the next ID. The final remote tip should match `git rev-parse HEAD`.
With local branch grants, the stream reads the root and ref together at
startup and renewal. An existing grant and a verified upload allow four
requests for that update. After acknowledgment, a successor can use
just the capsule PUT and conditional head PUT. A stale receipt
cannot overwrite another writer. A resumed grant must reread the head
and root before acknowledging a repeated tip. A changed head version or
restore epoch stops that stream.
Close stdin when done. The first failure stops the process. Earlier
acknowledgments remain committed. If the connection breaks, check the
remote tip before resuming.

Use a separate push for new branches, rewrites, new Xet or LFS content,
protected remotes and active-active replication. The stream keeps its
startup configuration and reopens storage admission after one second
idle or before the next update after ten seconds of continuous use.
Closing the stream lets a waiting handoff or collection proceed.

## Hand off a live repository

Crab Server and the standalone CLI can switch publication in place when
both address **the same bucket and physical repository**. Git and LFS stay
at their original keys. The operator copies verified native Xet shards and
xorbs between shared prefixes. The object store holds both the Git history
and the current writer generation. The active publisher can keep serving
during the copy.

| Before you start | Requirement |
| --- | --- |
| Writers | Upgrade all participating clients, helpers and servers first. Drain older processes. Exclude uncoordinated writes, protected remotes and active-active replication. |
| Credentials | Use provider credentials for both roots within one trust boundary. Enforce access with bucket policy. Anyone able to rewrite coordination records could bypass the switch. |
| Routing | Prepare credentials and remotes for the new endpoint. Clients must switch endpoints. The old root can lack new Xet data after cutover. |
| Recovery | Preserve the complete repository including its coordination records. Keep durable [Cellar data](../../crab-server/docs/git.md#git-storage-and-recovery) for managed identity, policy and collaboration. |

For example, use the existing standalone repository
`crab://example/repositories/team/project` and a new managed deployment with
`storage.url = "s3://example/repositories"`. Run the commands in one operator
shell with `jq`, the [server configuration and grants](../../crab-server/docs/development.md#create-or-adopt-repositories)
and both binaries available.

1. Prepare the managed root. The returned generation identifies the current
   writer. Normal pushes can advance refs without changing that generation.

```sh
set -eu
copy_project_content() {
  crab storage copy-content \
    --from-root s3://example --from-prefix repositories/team/project \
    --to-root s3://example/repositories --to-prefix team/project "$@" --json
}
report=$(copy_project_content --live prepare)
generation=$(printf '%s' "$report" | jq -er '.data.generation')
```

2. Stage the repository on the new server before starting that deployment.
   The standalone remote remains active. If a push changes the snapshot or
   adds a dependency during adoption, repeat preparation and adoption.

```sh
crab-server --config server.toml repository adopt \
  --owner team --name project --prefix team/project \
  --members-file members.toml --from-generation "$generation"
```

3. Start Crab Server. Check readiness, grants, an authenticated clone and
   [pinned file reads](repositories.md#browse-hosted-files). Keep traffic
   on the source until activation. The destination cannot publish Git yet.
4. Activate after confirming the destination is ready. Activation verifies
   current history again, including pushes after preparation. It briefly
   gates new writers to recheck Git state and switch authority in one
   conditional object update. Readers can continue. A busy repository or
   pending Cell decision can delay the switch. Retry after it clears.

```sh
copy_project_content --live activate --generation "$generation"
copy_project_content --live status
```

5. Confirm `active_root` is `repositories/.crab` and the generation changed.
   Route clients to HTTPS and revoke direct write access. Retry rejected
   pushes on the active endpoint after fetching. Verify refs, a test push
   and large-file contents from a fresh client.

If the result is uncertain, run `--live status` before retrying. It reads
the durable binding. A stale generation cannot switch authority back.
Preparation and activation each make up to three verification passes when
refs advance. Each pass can read the full reachable history. See the
[request budget](../../../crab/docs/architecture/crab-server-git-performance.md#live-handoff-cost).

### Return to standalone storage

Keep Crab Server running. Swap the two root and prefix pairs. Verify the
direct remote with a clean client after preparation, then activate with the
current generation. Prepare direct access only for trusted clients.

```sh
return_project_content() {
  crab storage copy-content \
    --from-root s3://example/repositories --from-prefix team/project \
    --to-root s3://example --to-prefix repositories/team/project "$@" --json
}
report=$(return_project_content --live prepare)
generation=$(printf '%s' "$report" | jq -er '.data.generation')
crab clone --no-lazy crab://example/repositories/team/project verify-direct
git -C verify-direct fsck --strict
return_project_content --live activate --generation "$generation"
return_project_content --live status
```

Confirm `active_root` is `.crab`, move clients to the direct remote and
verify a push and a fresh checkout. The standalone CLI can operate without
a running server. Returning to the same catalog-ready server requires a
fresh prepare and activate in the other direction. Skip adoption for that
existing identity.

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
