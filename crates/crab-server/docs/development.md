# Run the current development build

Build the frontend before Rust because `build.rs` embeds `packages/ui/dist/index.html` and rejects symlinked assets.

## Meet the prerequisites

You need:

- Node.js 22.12 or newer
- Rust and the repository's locked Cargo dependencies
- An existing S3 bucket, GCS bucket, or Azure Storage account/container
- Storage credentials in the environment
- Writable temporary space for receive packs and index sidecars
- A unique Cargo target directory on the mounted workspace volume

Set `TMPDIR` to a suitable volume when the system temporary directory is small or read-only. Follow the repository disk policy and never fall back to a local `target/` directory.

## Build the embedded application and server

This sequence installs the locked frontend dependencies, builds the React bundle, and compiles the release server:

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-server-dev" \
  cargo build -p crab-server --release --locked
```

## Configure one storage root

The process configuration selects listeners, one physical storage root, and
optional identity. Repositories are durable catalog records below that root;
they are not repeated in every pod's configuration. Shared xorbs, shards, and
their ref registry live below the same root in `.crab/`, so the configured root
is also the workload-identity and backup boundary.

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

`[cells] durability` defaults to `"fleet"`, which permits follower-fsynced
proof before an exact object root is published. For a fresh S3 deployment that
requires object-root proof before every acknowledgement, set
`durability = "object"` on every node. The object profile still retains the
follower store and log transport for recovery of older log epochs. Do not roll
an active fleet to object mode until all fleet owners have drained, every
accepted ticket has exact object coverage, and their node logs have retired.

Choose exactly one URL form per deployment:

| Provider | URL | Ambient credential source |
| --- | --- | --- |
| Amazon S3 or compatible development service | `s3://bucket/root` | AWS SDK environment/container chain |
| Google Cloud Storage | `gs://bucket/root` | Application Default Credentials or metadata server |
| Azure Blob Storage | `az://account/container/root` | Azure environment, managed identity, or workload identity |

The root prefix is required. The server derives all catalog and identity-state
keys below it, so two deployments share a repository universe only when their
normalized provider, account/container, and root prefix match.

```mermaid
flowchart TB
    Root[(provider root)]
    Catalog[.crab/http-server/v1/catalog.json]
    Auth[.crab/http-server/v1/auth/...]
    Service[your-team/service]
    Docs[your-team/docs]
    Root --> Catalog
    Root --> Auth
    Root --> Service
    Root --> Docs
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
the same catalog UUID. Adopt authenticates the complete capsule-v2 view,
validates every embedded Git pack, performs a bounded walk of all reachable
refs, proves every reachable Crab pointer is represented by the authenticated
catalog, and hashes every shard/xorb body plus every reachable LFS object below
the configured root. It then records `empty_cell_pending` and publishes a new
empty application Cell. A missing, corrupt, or conflicting dependency leaves
the catalog unchanged. Adopt never converts arbitrary object prefixes, and old
collaboration application data is not imported.

The explicit initializer publishes schema using object durability, joins its
native node, and waits for its temporary lease to expire before marking the
catalog ready. Repeating create/adopt resumes the same repository identity.
Existing catalog-ready repositories require their native schema; missing state
fails startup. There is no previous-runtime storage reader or layout detector.

```sh
SERVER="$CARGO_TARGET_DIR/release/crab-server"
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

Release bootstrap, pinned-backup, and node-session commands are unavailable. Cellar 0.1.2
does not supply equivalent APIs. Keep the old deployment and complete storage
root until an explicit data migration has been verified. A new storage prefix
is a separate deployment, not an import of collaboration data.

## Understand local trust mode

Without browser authentication, the server accepts loopback listeners only. This mode trusts one
local operator and exposes every cataloged repository to that principal.

The public listener exposes `GET /livez` as a storage-independent load-balancer
liveness probe. It accepts an IP-valued `Host` because ALB health checks address
tasks directly, returns no runtime state, and never substitutes for readiness.
The private management listener owns `GET /healthz`, `GET /readyz`,
`GET /integrityz`, and `GET /metrics`. The public listener does not expose management routes. Use
`healthcheck` to call readiness on the configured management address.

## Choose a durability profile

For a new S3-backed Cell deployment that requires every acknowledged mutation
to have an exact object root, set `durability = "object"` in `[cells]` on every
node. This uses the existing object publication proof and does not recruit
durability-log followers. The default `fleet` profile can acknowledge a
follower-fsynced cut before the object root is published.

Switching a running fleet requires draining its old owner sessions, proving object coverage of
their accepted cuts, and retiring their logs before relying on the all-node-loss
contract.

Reads use the authoritative owner; configurable replicas and explicit replica
reads are retired in the Cellar migration.

## Understand repository initialization

`repository create` publishes the initial native Cell before marking its catalog
entry ready. `repository adopt` initializes an empty collaboration Cell for an
existing Git repository; it does not import application data from another runtime.
`cells capacity --json` reports admission limits. `cells runtime` reports the
native runtime version. Existing native repositories require
`cells rebuild-search --owner OWNER --name NAME` against the running private
mTLS listener before admitting traffic with the indexed discussion lists. The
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
