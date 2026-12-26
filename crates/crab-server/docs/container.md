# Run the container

For a first run, [start Crab Playground](../deploy/README.md#try-a-published-image)
with one Docker command. It includes sample repositories and local storage.
Use the following instructions to build or configure your own container.

The checked-in image builds the locked React application and Rust server from
digest-pinned bases. Its build context excludes environment files, private-key
formats, repository metadata, Terraform state, dependency trees, and local
build output so those inputs cannot enter a remote BuildKit cache. The runtime
installs no packages, runs as UID/GID 10001, embeds the frontend, and uses a
dedicated temporary directory.

## Use your existing AWS bucket

The [single-container quick start](../deploy/README.md#run-one-container-with-your-aws-bucket)
requires only `AWS_BUCKET` and standard AWS credentials. The no-argument image
entrypoint generates config and a stable private TLS identity, prepares Directory
through the explicit management command, and supervises the server and bundled
proxy. Configured S3 signing regions are shared by the Git/catalog store and
native Cellar, including administration through `docker exec`.

This is a local single-operator profile with host-loopback publication. Explicit
`--config` deployments retain their authentication, TLS, initialization and
orchestrator lifecycle contracts.

## Start the complete local stack

Docker Compose provides the shortest path from checkout to a usable server:

```sh
docker compose --file crates/crab-server/deploy/compose.yaml \
  up --detach --build --wait
```

The stack provisions its own private RustFS bucket and durable catalog, then
idempotently creates `crab/hello`. Open
<http://127.0.0.1:8788/crab/hello> or inspect discovery directly:

```sh
curl --fail http://127.0.0.1:8788/api/repos
```

Only Caddy's public port is published, and only on host loopback. Caddy shares
the server container's network namespace and forwards streaming bodies to
Crab's `127.0.0.1:8788` listener. Crab therefore retains the same local-trust
security rule as a direct development process; its `127.0.0.1:8789`
management listener and RustFS remain unreachable from the host network.

```text
host loopback                  shared container namespace       private network
127.0.0.1:8788 ──> Caddy :8080 ──> Crab 127.0.0.1:8788 ──> RustFS :9000
                                      │
                                      └──> management 127.0.0.1:8789
```

The named `repository-data` volume survives `docker compose down` and server
recreation. Use `down --volumes` only when intentionally deleting the local
catalog and repositories. This profile has synthetic credentials and no OIDC;
never expose it remotely. Use the orchestrator profiles below for team service.

The complete command set, image overrides, port and scratch sizing, repository
administration, and teardown behavior live in `deploy/README.md`.

## Build the image

Build from the repository root so Docker can access the workspace and frontend inputs:

```sh
docker build \
  --file crates/crab-server/deploy/Dockerfile \
  --tag crab-server:local \
  .
```

## Prepare runtime files

Copy `crates/crab-server/deploy/server.example.toml` outside the checkout.
Replace its identity and storage-root values.

Keep these inputs separate:

- `server.toml`: listeners, storage root, and browser authentication configuration
- `crab-storage.env`: private storage credentials
- `oidc-client-secret`: optional confidential-client secret
- `state-key`: at least 32 random bytes, stable across every replica and rollout
- `/var/lib/crab/tmp`: writable transient pack and index space

## Initialize and run the container

Use the [deployment profiles](../deploy/README.md) to mount configuration, private
TLS identity, and writable native cache directories. The binary inside the image
uses the same `repository create`, `repository adopt`, and `serve` commands as the
local build.

The Compose `repository-init` service initializes application schema before its
server starts. `directory-init` prepares the shared account Directory over
private mTLS before the proxy admits browser traffic. The guided Compose profile
gives this initializer its own writable Cell scratch mount. Team deployments must
initialize cataloged repositories explicitly and provide a stable, node-specific
advertised peer endpoint.

## Probe health and scrape metrics

The public listener serves `/livez`. Private mTLS management serves `/healthz`,
`/readyz`, `/capacity`, `/integrityz`, and `/metrics`. Readiness checks catalog and
native admission health plus repository read readiness. Startup verifies every
ready repository's existing native application schema before public serving.

`cells metrics` fetches the private Prometheus sample. Crab exports HTTP,
transfer, admission, catalog, and Git projection metrics; native event metrics
come from Cellar. `crab_cellar_pending_events`,
`crab_cellar_retired_events_total`, `crab_cellar_rss_bytes`, and
`crab_cellar_open_file_descriptors` use actual SDK samples. Native gauges report actual observations.

## Attribute acknowledged Cell writes

Repository mutations and their replay receipts commit atomically. Rejected
application writes roll back through a nested SDK transaction while retaining
their decision. Native response construction uses Cellar's ownership and
durability output gate. HTTP delivery may still fail after commitment: retry
with the same submission ID and payload to recover the original outcome.

Use the native event metrics, product HTTP logs, and durable process smoke test
to attribute current runtime behavior. The
[Cellar contract](../CELLAR.md) describes the two durability settings and shutdown
modes. Mixed-version rollout and protected cloud fault matrices remain unqualified.

## Keep metric cardinality bounded

Metrics use bounded `method`, `outcome`, and `class` labels. They never include
repository names, paths, principals, request IDs, or storage keys. Request
duration and in-flight gauges retain ownership through the response body, so a
long Git, LFS, archive, or release stream remains visible after its handler has
returned.

Body errors and client aborts have separate counters.
The `git_transfer` and `git_receive` available-permit gauges show the current
process's free slots for transfers and for pushes. The
`crab_server_transfer_admission_rejections_total` counter separates requests
that found no slot in time (`capacity`) from failed storage leases for dataset
projections (`coordination`).

## Choose an orchestrator

Use the portable Helm chart for an EKS, GKE, or AKS team deployment. The
provider Terraform roots create dedicated versioned storage and workload
identity for an existing cluster.

| Boundary | Enforced contract |
| --- | --- |
| Image | Immutable digest only |
| Availability | At least three replicas, disruption budget, and hard node/zone spread |
| Container | Non-root, no Linux capabilities, read-only root, and bounded scratch |
| Network | Public application port only, ingress NetworkPolicy, and optional TLS ingress |
| Identity | Provider ServiceAccount integration; no static credentials or credential-source overrides in `extraEnv` |
| Storage transport | No custom provider endpoint, signature bypass, or cleartext override in `extraEnv` |
| Admission | Dedicated namespace pinned to the Restricted Pod Security policy |
| Observability | Optional autoscaling, `PodMonitor`, and alert rules; management port remains private |
| Shutdown | 15-second route-convergence delay plus a 630-second application drain budget |

`AWS_REGION` and `AWS_DEFAULT_REGION` are the only provider-prefixed
environment values accepted because EKS needs explicit routing without static
credentials. Cluster egress policy must still allow DNS, workload-identity
exchange, object storage, and OIDC endpoints.

S3 and GCS retain noncurrent versions for a configurable 90-day recovery
window and abort one-day-old incomplete multipart uploads. Azure versions
remain unexpired because its lifecycle API cannot express the same safe
noncurrent-age boundary.

The chart rejects disruption budgets that leave no minimum replica evictable
and requires hard placement across at least three nodes and two zones. Use atomic
Helm upgrades with bounded revision history so a failed readiness rollout
returns to the previous release state.

The ECS Fargate task definition remains an evaluation profile. Fargate limits a container stop timeout to 120 seconds, which can interrupt Crab operations that run for up to ten minutes. Prefer the Kubernetes chart until abrupt-process-crash qualification closes that gap.

```text
One Helm chart
  ├─ EKS + Pod Identity                 → S3
  ├─ GKE + Workload Identity Federation → GCS
  └─ AKS + Workload ID                  → Azure Blob

ECS/Fargate task role                   → S3
```

See `deploy/README.md`, `deploy/terraform/README.md`, `deploy/helm/crab-server/README.md`, and `deploy/operations.md`. Lambda is intentionally excluded from the full data plane because Git and LFS require long streaming requests, large bodies, and bounded scratch that do not preserve the same contract through Lambda/API Gateway buffering and limits.
