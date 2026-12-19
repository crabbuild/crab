# Run and verify the gateway

[Back to crab-s3-gateway](../README.md)

## Initialize and run

Native Git must be available on `PATH` for capsule checkpoint and repack work.
The packaged image includes this runtime dependency.

Build from the repository root. Keep Cargo artifacts on the mounted workspace
volume:

```sh
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo build --release -p crab-s3-gateway --locked

/Volumes/Workspace/crabbuild-target/crab-s3-gateway/release/crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml --initialize
/Volumes/Workspace/crabbuild-target/crab-s3-gateway/release/crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml
```

`--initialize` creates native v2 capsule roots only for empty configured
prefixes, then exits. Existing v2 roots are adopted without changes. Nonempty
prefixes without a v2 root are rejected, including stored pack-v1 repositories. Normal serving never initializes, migrates, or converts storage.

SIGTERM and SIGINT trigger graceful connection draining.

## Health and observability

The management listener is intentionally separate and unauthenticated. Keep it
private.

| Endpoint or command | Purpose |
| --- | --- |
| `GET /livez` or `--healthcheck` | Process can accept requests |
| `GET /readyz` or `--readiness-check` | Every configured repository has a fresh, safe read view |
| `GET /metrics` | Prometheus request, admission, mutation-batch, multipart, backend, cache, and scratch metrics |

Readiness returns `503 Service Unavailable` with `Retry-After: 5` when any
repository cannot be served safely. Metric labels never contain repository
names, refs, keys, upload IDs, principals, access keys, or secrets.

Requests use bounded control, read, and transfer admission pools. A saturated
pool waits for bounded capacity, then returns S3 `SlowDown` with
`Retry-After: 1`. Standard S3 SDK retry policies handle this response; custom
clients should use exponential backoff with jitter. Scratch capacity is also
reserved before work begins so overload fails predictably instead of filling
the filesystem.

For write-efficiency diagnosis, compare
`crab_s3_gateway_mutation_batch_requests_total` and
`crab_s3_gateway_mutation_batch_commits_total` with
`crab_s3_gateway_mutation_batches_total`. The first ratio is requests drained
per local execution and the second is commits amortized over each durable pack.
Compare `crab_s3_gateway_mutation_fence_burst_batches_total` with
`crab_s3_gateway_mutation_fence_bursts_total` to see how many consecutive
ordinary batches amortize one GC-fence acquisition. The ratio is bounded by
eight; a value near one means traffic is too sparse to benefit.

`crab_s3_gateway_mutation_queue_wait_seconds` and
`crab_s3_gateway_mutation_batch_duration_seconds` separate collection/admission
delay from object-store publication latency. These metrics use no repository,
ref, key, principal, or credential labels.

Operational alerts, capacity guidance, credential rotation, maintenance,
backup/restore, upgrades, and rollback are documented in the
[operations runbook](../deploy/operations.md).

## Deployment

The gateway runs standalone, or inside `crab-server` so that one process also
serves the browser, the APIs, and Git. Both use the same configuration file and
behave the same way; see
[Host the S3 gateway](../../crab-server/docs/s3.md#host-the-s3-gateway).

Build the checked container from the repository root:

```sh
docker build -f crates/crab-s3-gateway/deploy/Dockerfile -t crab-s3-gateway .
```

Production deployments should terminate TLS at a trusted ingress, load
balancer, or service mesh. Expose the S3 listener only through that ingress and
the management listener only to the workload's probe network. Run the container
as its non-root user with a read-only root filesystem, a bounded scratch mount,
a separate bounded cache mount, and read-only credential files.

Deployment assets are available for:

- [Docker Compose](../deploy/README.md)
- [Kubernetes and EKS](../deploy/helm/crab-s3-gateway/README.md)
- [ECS Fargate](../deploy/ecs/README.md)

Static validation of an artifact is not evidence of a live cloud deployment.
The deployment guides state their current qualification boundary.

## Development and qualification

Run focused crate checks from the repository root, with a target directory
dedicated to this checkout:

```sh
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo test -p crab-s3-gateway --locked
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo clippy -p crab-s3-gateway --all-targets --locked -- -D warnings
cargo fmt --check -p crab-s3-gateway
```

The packaged-image qualification exercises signed AWS CLI and Boto3 requests,
checksums, streaming uploads, multipart restart and multi-instance recovery,
large-object full and range reads, Xet deduplication, bounded listing, and
cleanup.

The Boto3 client exercises all 23 supported operation names, including
bucket discovery, selective object attributes, V1/V2 listing pages, multipart
listing, part replacement through range copy, and abort visibility.

The packaged
job also runs write/read fixtures through DuckDB, LanceDB, Spark S3A,
Arrow and dataframe libraries, table formats, alternative S3 clients, and the
Java and Go AWS SDKs.

The on-demand workflow can also run the time-window
degradation gate for fifteen, thirty, or sixty minutes. The accepted release
matrix and the distinction between checked-in, local, and live-cloud evidence
are defined in the protocol contract.
