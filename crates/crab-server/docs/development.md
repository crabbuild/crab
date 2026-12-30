# Run the current development build

Build the frontend before Rust because `build.rs` embeds `packages/ui/dist/index.html` and rejects symlinked assets.

## Meet the prerequisites

You need:

- Node.js 22.12 or newer
- Rust and the repository's locked Cargo dependencies
- An existing S3 bucket, GCS bucket, or Azure Storage account/container
- Storage credentials in the environment
- Writable temporary space for receive packs and index sidecars

Set `TMPDIR` to a writable volume with enough free space. On the shared Mac,
follow the [workspace build rules](../../../AGENTS.md#build-and-test).

## Build the embedded application and server

This sequence installs the locked frontend dependencies, builds the React bundle, and compiles the release server:

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build -p crab-server --release --locked
```

For qualification, use a clean checkout and set `GIT_SHA` to its full commit ID
before the build. An unset value reports `unknown`. Build the UI first, use
the default Rust toolchain with `--locked -j2`, then verify the binary's runtime
revision, UI, and SDK metadata. Provider qualification requires a live run.

## Configure one storage root

The process configuration selects listeners, one physical storage root, and
optional identity. Repositories are durable catalog records below that root;
they are not repeated in every pod's configuration. Shared xorbs, shards, and
their ref registry live below the same root in `.crab/`, so the configured root
is also the workload-identity and backup boundary.

Each process retains up to 64 MiB of verified immutable capsule metadata from
that root in memory. Later repository captures reuse unchanged run controls,
sections and pages after repeating their hash checks, instead of reading the
same ranges again. Mutable roots and refs always read the bucket.

Larger ranges, and pages that have left this memory, come from
[copies on the local disk](limits.md#disk-and-shutdown).

```toml
listen = "127.0.0.1:8788"
management_listen = "127.0.0.1:8789"

[cells]
data_dir = "/var/lib/crab/cells"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://localhost:8789"
failure_zone = "local"
peer_certificate = "/run/secrets/crab-peer/tls.crt"
peer_private_key = "/run/secrets/crab-peer/tls.key"
peer_ca = "/run/secrets/crab-peer/ca.crt"

[storage]
url = "s3://your-bucket/repositories"
```

The default [durability profile](#choose-a-durability-profile) is `bucket`.
Before upgrading nodes that previously omitted this setting, follow the
fleet migration steps below.

Choose exactly one URL form per deployment:

| Provider | URL | Ambient credential source |
| --- | --- | --- |
| Amazon S3 or compatible development service | `s3://bucket/root` | AWS SDK environment/container chain |
| Google Cloud Storage | `gs://bucket/root` | Application Default Credentials or metadata server |
| Azure Blob Storage | `az://account/container/root` | Azure environment, managed identity, or workload identity |

The root prefix is required. The server derives all catalog and identity-state
keys below it, so two deployments share a repository universe only when their
normalized provider, account/container, and root prefix match.

```text
Provider root
├── .crab/
│   ├── cellar/                Catalog partitions
│   └── http-server/v1/auth/   Authentication state
└── your-team/
    ├── service/               First repository
    └── docs/                  Second repository
```

Do not point the server at a bucket/container root. A nonempty application root
prevents catalog and session objects from colliding with unrelated workloads.

## Configure storage credentials

Production deployments should use workload identity. For local RustFS, set
these S3-compatible values in a private environment file:

```sh
AWS_ENDPOINT_URL=http://127.0.0.1:9000
AWS_ALLOW_HTTP=true
AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false
AWS_ACCESS_KEY_ID=your_access_key_here
AWS_SECRET_ACCESS_KEY=your_secret_key_here
```

Do not put storage credentials in `server.toml`, source files, logs, or frontend assets.

## Create or adopt repositories

Create initializes the canonical Git repository, publishes an
`empty_cell_pending` catalog record, publishes the repository application's
initial SQLite/LTX root, then marks the record `cell_ready`. Exact retries resume
the same catalog UUID.

Adopt authenticates the complete capsule-v2 view,
validates every embedded Git pack, performs a bounded walk of all reachable
refs, proves every reachable Crab pointer is represented by the authenticated
catalog, and hashes every shard/xorb body plus every reachable LFS object below
the configured root.

It then records `empty_cell_pending` and publishes a new
empty application Cell. A missing, corrupt, or conflicting dependency leaves
the catalog unchanged. Adopt never converts arbitrary object prefixes, and old
collaboration application data is not imported.

For [live staging](git.md#switch-publication-while-serving-reads), use
`repository adopt --from-generation <uuid>` on a new destination while
the standalone publisher stays active. This requires the current direct
generation, holds GC admission during verification and leaves the writer
binding unchanged. Start the destination and verify reads before activation.
Keep the existing catalog if returning to the same deployment.

For offline adoption, use `repository adopt --expected-state <digest>` to require the snapshot
identified by an [offline transfer](git.md#recovering-large-files). With or
without a pin, adoption rechecks the visible Git state after verification.
Keep writers and GC stopped until publication finishes. The Git state check
and catalog write are separate object-store operations.

The explicit initializer publishes schema using bucket durability, joins its
native node, and waits for its temporary lease to expire before marking the
catalog ready. Repeating create/adopt resumes the same repository identity.
Existing catalog-ready repositories require their native schema; missing state
fails startup. There is no previous-runtime storage reader or layout detector.

```sh
SERVER=./target/release/crab-server
"$SERVER" --config /secure/server.toml repository create \
  --owner your-team --name your-project --prefix your-team/your-project \
  --default-branch main --members-file /secure/members.toml
"$SERVER" --config /secure/server.toml repository list
"$SERVER" --config /secure/server.toml cells status \
  --owner your-team --name your-project
"$SERVER" --config /secure/server.toml cells capacity --json
"$SERVER" --config /secure/server.toml cells runtime
"$SERVER" --config /secure/server.toml serve
```

`cells status` uses the running server's private mTLS management listener and
returns the native runtime version, repository UUID, application revision, and
lifecycle. `cells capacity --json --live` inspects that server's startup envelope;
without `--live`, it calculates an envelope for the current process.

Release bootstrap, pinned-backup, and node-session commands are unavailable. Cellar
does not supply equivalent APIs. Keep the old deployment and complete storage
root until an explicit data migration has been verified. A new storage prefix
is a separate deployment, not an import of collaboration data.

## Upgrade an existing Git root offline

Existing Git root format 1 requires an explicit offline upgrade before this
release can write it. Stop and drain **all** serving replicas, mirrors, gateways,
maintenance, direct CLI/SDK and coordinated writers using that repository,
including older binaries. Keep object storage available and preserve the complete
storage root and matching external secrets before the transition. From a process
with the deployment's configuration and workload credentials, run:

```sh
./target/release/crab-server --config /path/to/server.toml \
  repository upgrade-format --owner team --name project
```

The command resolves one existing catalog placement; no prefix override is accepted.
It preserves the repository's existing identity, Git history and native content,
upgrades through exclusive writer admission and the conditional root publisher,
and prints JSON containing the resulting `format`, `root_digest` and `ref_epoch`.

Retain that receipt with the exact binary/source version. SIGINT/SIGTERM requests
cancellation and awaits owned cleanup; after a lost reply, repeat the same command
while writers remain stopped. A current-format repository is an idempotent no-op.

Pending creation/import entries with an existing root are supported; their
application and job state remain unchanged. A reserved import root must match its
existing repository UUID identity contract. Missing roots fail actionably and
are never initialized by this command.

A format upgrade alone cannot restore an
older import's missing full ref snapshot. Unpublished legacy jobs do not execute
Git; keep their pending root unupgraded and use the offline inspection procedure
in [Git imports](repository-apis.md#legacy-imports-and-offline-unpublished-retirement).

A matching already-ready catalog outcome can still reconcile read-only. New
full-snapshot jobs may resume through their original UI after any separately
required format upgrade.

The metadata/frontier bound is 2 GiB, matching repository adoption. This operation
does not prepare collaboration schemas, start Cellar/listeners, or provide a
rollback. Reopen traffic only with compatible binaries after every selected
repository has a successful receipt; see the
[coordinated replacement procedure](../deploy/operations.md#replace-a-version-or-restore-a-deployment).

## Understand local trust mode

Without browser authentication, the server accepts loopback listeners only. This mode trusts one
local operator and exposes every cataloged repository to that principal.

The public listener exposes `GET /livez` as a storage-independent load-balancer
liveness probe. It accepts an IP-valued `Host` because ALB health checks address
tasks directly, returns no runtime state, and never substitutes for readiness.
The private management listener owns `GET /healthz`, `GET /readyz`,
`GET /integrityz`, and `GET /metrics`.

The public listener does not expose management routes. Use
`healthcheck` to call readiness on the configured management address.

`healthcheck --liveness` instead checks private `/healthz`, using the same verified
mTLS identity and stable TLS name. Default readiness and the hosted gateway's
existing liveness check remain unchanged. Private liveness observes the captured
Cellar execution domain; catalog/storage readiness and reversible admission gates
are separate.

Explicit graceful drain remains live while its domain is open;
actual closure always returns unavailable, including after a later stop request.
Unexpected cancellation cannot be relabeled as a graceful drain.

## Choose a durability profile

Set `durability` in `[cells]` consistently on every node.

| Value | What Cellule waits for |
| --- | --- |
| `bucket` (default) | The transaction log reaches object storage |
| `fleet` | The required follower logs reach disk or the transaction reaches the bucket |

The single-container profile in `v2.0.0-alpha.4` wrote `object` to the
persisted `server.toml`. Crab accepts that spelling as `bucket` so setup can
verify the previous bucket binding before refreshing the file. Use
`bucket` in new configurations.

**Before upgrading a deployment that omitted this setting**, treat it
as an existing fleet. To keep its behavior, set `durability = "fleet"`
explicitly before upgrading. HTTP replicas with `dataset_workers = 0`
require this mode.

To switch to bucket, stop writes and gracefully drain all fleet owners.
Verify successful shutdown, bucket coverage of acknowledged transactions
and retirement of the old logs. Preserve every data directory until then.
Start every node in bucket mode together. Changing the mode cannot supply
[missing follower history](../CELLAR.md#fleet-durability).

Reads use the authoritative owner; configurable replicas and explicit replica
reads are retired in the Cellar migration.

## Understand repository initialization

`repository create` publishes the initial native Cell before marking its catalog
entry ready. `repository adopt` initializes an empty collaboration Cell for an
existing Git repository; it does not import application data from another runtime.

`cells capacity --json` reports admission limits. `cells runtime` reports the
native runtime version. Existing native repositories require
`cells rebuild-search --owner OWNER --name NAME` against the running private
mTLS listener before admitting traffic with the indexed discussion lists.

The
command resumes an interrupted rebuild without changing domain records.
Before serving account profiles or nonempty issue/PR lists, run
`cells initialize-directory` against that same running listener. It initializes
a separate native Directory and leaves
repository records unchanged; users enroll their own profiles afterward.

The supported management surface and retired commands
are listed in [CELLAR.md](../CELLAR.md).

The bucket or container must already exist. `repository adopt` can publish an
existing canonical repository; it does not convert arbitrary objects into a
Crab repository. Every replica discovers catalog changes without a restart.
