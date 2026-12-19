# Docker Compose qualification

This isolated Compose stack tests whether one gateway can finish another
gateway's multipart upload. For one container with an AWS bucket, use
the [Docker quick start](../README.md#run-your-own-docker-container).

```text
Local S3 client
  ├─ :18080  primary  ─┐
  └─ :18082  standby  ─┴─ RustFS :19000
                           ├─ repository data
                           └─ upload catalog and parts
```

Each [gateway](compose.yaml) has its own disposable persistent cache,
bounded scratch and private management port. Both run as non-root with
read-only root filesystems and dropped capabilities.

Use only synthetic credentials and disposable data in this stack.

The image includes native Git. Capsule checkpoint admission and physical
maintenance invoke Git against private scratch repositories; omitting Git
causes sustained v2 writes to fail when the frontier needs maintenance.

The checked ECS Fargate deployment profile is in [`ecs/`](ecs/), with the
CloudFormation template, parameter example, static lint contract, and live-
qualification boundary documented in [`ecs/README.md`](ecs/README.md).

## Start the local stack

From the repository root, choose an untracked working directory and create the
synthetic gateway secret with mode `0600`:

```sh
mkdir -p /path/to/crab-s3-gateway-smoke
umask 077
printf '%s' 'gateway-qualification-secret' > /path/to/crab-s3-gateway-smoke/gateway-secret
sudo chown 10001:10001 /path/to/crab-s3-gateway-smoke/gateway-secret
chmod 0600 /path/to/crab-s3-gateway-smoke/gateway-secret
```

Set the smoke environment. All credentials below are synthetic and valid only
for the isolated stack:

```sh
export RUSTFS_ACCESS_KEY=crab
export RUSTFS_SECRET_KEY=crab
export CRAB_S3_GATEWAY_IMAGE=crab-s3-gateway:local
export CRAB_S3_GATEWAY_CONFIG="$PWD/crates/crab-s3-gateway/deploy/compose.gateway.toml"
export CRAB_S3_GATEWAY_SECRET_FILE=/path/to/crab-s3-gateway-smoke/gateway-secret
```

Build and validate the exact assets, then start RustFS:

```sh
docker build -f crates/crab-s3-gateway/deploy/Dockerfile -t "$CRAB_S3_GATEWAY_IMAGE" .
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml config --quiet
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml up -d rustfs
```

Create only the isolated physical bucket, initialize the empty Crab prefix, and
start the gateway:

```sh
AWS_ACCESS_KEY_ID="$RUSTFS_ACCESS_KEY" \
AWS_SECRET_ACCESS_KEY="$RUSTFS_SECRET_KEY" \
AWS_DEFAULT_REGION=us-east-1 \
aws --endpoint-url http://127.0.0.1:19000 s3api create-bucket \
  --bucket crab-s3-gateway-qualification
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml \
  --profile initialize run --rm gateway-init
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml up -d gateway
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml exec gateway \
  crab-s3-gateway --config /etc/crab/s3-gateway.toml --readiness-check
```

## Connect a client

Use any unchanged S3 client at `http://127.0.0.1:18080` with access key
`gateway-qualification`, secret `gateway-qualification-secret`, region
`us-east-1`, and path-style addressing. The management listener is bound only
to `127.0.0.1:18081`.

To exercise the two-instance path locally, start `gateway-standby` alongside
`gateway`, use `http://127.0.0.1:18082` and its management listener at
`127.0.0.1:18083`, and continue an upload through either endpoint. Each
instance has its own disposable cache; RustFS-backed Crab metadata and staged
multipart parts are the shared recovery boundary.

## Check metrics

Verify the private Prometheus endpoint after generating traffic:

```sh
curl --fail --silent --show-error http://127.0.0.1:18081/metrics
```

The endpoint contains only fixed method, outcome, and admission-class labels.
Treat a repository name, ref, key, upload ID, principal, access key, or secret in
that response as a security defect.

`crab_s3_gateway_cache_limit_bytes` must match `[cache].max_bytes`. The image
fails startup if the configured cache root cannot privately create, publish,
sync, and remove a probe file. Keep the cache volume separate from
`/var/lib/crab/tmp`; the former is app-evicted reusable data while the latter is
capacity-reserved live request state.

The canonical alert rules and their trigger, diagnosis, safe-action, and
recovery-proof procedures live in the [operations runbook](operations.md).
Keep that runbook and the PrometheusRule from the same source revision.
Provider-internal retries still require provider or load-balancer telemetry
because gateway metrics count complete logical object-store operations.

## Stop the stack

Stop containers without deleting repository data:

```sh
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml down
```

**Data loss:** the command below deletes the RustFS data volume and both
gateway caches. Run it only to discard an isolated smoke fixture.

```sh
docker compose -f crates/crab-s3-gateway/deploy/compose.yaml down --volumes
```

## What CI verifies

The [packaged-image workflow](../../../.github/workflows/s3-gateway.yml)
checks that uploads survive instance replacement. RustFS owns repository data
and the upload catalog. Scratch files and gateway caches are disposable.

```mermaid
sequenceDiagram
    participant Client
    participant Primary
    participant Standby
    Client->>Primary: Start upload and send first part
    Primary-->>Client: Confirm durable part
    Note over Primary: Replace container
    Client->>Standby: List parts for the same upload
    Standby-->>Client: First part present
    Client->>Standby: Send final part and complete
    Client->>Primary: Read object
    Client->>Standby: Read object
    Note over Client: Compare both reads with source bytes
```

### Recovery and transfer checks

| Test | Required result |
| --- | --- |
| Restart during cleanup | Remove the eligible missing-session orphan and release capacity within two completed scans. Preserve live and frozen parts until teardown. |
| Multipart state | For 8 MiB and 64 MiB parts, each record stays within 64 KiB. Sizes differ by at most 64 bytes. Abort removes both payloads. |
| Boto3 | Upload 512 MiB as eight sequential 64 MiB parts. Verify full and cross-part reads against the SHA-256 fixture. Record all three timings. |
| Streaming SigV4 | Check decoded bytes and `Content-Encoding` for a multi-chunk PUT. A bad signature must prevent publication. |
| AWS CLI | Test header and presigned requests with temporary credentials. Missing or incorrect session tokens return `InvalidToken`. Scan logs and metrics for credential material. |

### Listing budget

Traverse 10,032 deduplicated Xet keys in eleven pages of up to 1,000 keys.
Stay within both two minutes and 125% of direct RustFS traversal time.

- Preserve byte order without duplicates.
- Resume a late prefix exactly and collapse delimiter subtrees.
- Write no Xet reconstruction scratch.

### Client coverage

Boto3 checks empty and ordinary Git blobs, literal Crab/LFS pointer text,
COPY and small multipart completion. The job supplies an SDK-published
`--xet-fixture` and `--xet-key` alongside the large LFS fixture.

- Compare full, closed, open and suffix Xet reads, conditions, full COPY
  and multipart range copy with the source.
- Initialize a separate native Capsule repository through the gateway.
  Adopt and publish through the CLI. Repeat Boto3 byte and listing checks.
- Clone through Git and verify S3-authored ordinary and LFS files. CLI Xet
  hydration and LFS pull must reproduce the source bytes.

The [ecosystem runner](#ecosystem-qualification-runner) checks each client's
normal writes and reads, including rows, aggregates, ranges, listings,
snapshots or transaction versions as applicable.

| Area | Clients |
| --- | --- |
| Object storage | AWS CLI, Boto3 including presigning, MinIO, s3cmd, Java and Go AWS SDK v2 |
| Dataframes and files | PyArrow, Pandas, Polars, fsspec/s3fs, Dask, smart_open, awswrangler |
| Queries and tables | DuckDB CLI and Python, LanceDB, Spark S3A, PyIceberg, Delta Lake |

### Evidence

- Retain `crab.s3-gateway-evidence` for 90 days. Bind it to the exact source
  and image digest. Record checks, versions, fixture digest, requests, bytes,
  latency, resident working set, disk usage and terminal state.
- Keep `boto3-native-proof.json` and the native soak metrics and last 100
  warning/error records before restart.
- Record dependency versions and timings per client in `crab.s3-gateway-ecosystem`.
  Exclude endpoint, repository, object and credential identities from reports.

## Sustained-write qualification runner

The repository includes a dependency-free signed-request workload runner for a
dedicated gateway, with an optional direct S3-compatible baseline. It sends
deterministic 4 KiB `PutObject` requests from 16 concurrent writers, paginates
the resulting keys, and records p50/p95 latency, throughput, failed requests,
duplicate listing entries, missing acknowledged keys, and unexpected keys.

It also retains complete time windows and compares the first and terminal
cohorts so an acceptable aggregate cannot hide progressive degradation.
Credentials are read only from the environment; they are never command-line
arguments or written to the report:

```sh
export S3_GATEWAY_WORKLOAD_ACCESS_KEY=...
export S3_GATEWAY_WORKLOAD_SECRET_KEY=...
python3 -B crab/scripts/e2e/s3_gateway_workload.py \
  --gateway-endpoint https://gateway.example.invalid \
  --gateway-bucket logical-repository \
  --duration-seconds 900 \
  --window-seconds 60 \
  --report <external-workspace>/s3-gateway-workload.json
```

Use an isolated prefix and bucket for every run. Add `--baseline-endpoint` and
`--baseline-bucket` plus the `S3_BASELINE_WORKLOAD_*` credentials when a direct
transport comparison is useful. That baseline is not a substitute for direct
Crab SDK committed-write evidence. The report excludes identities.

The runner fails if no write succeeds, any request fails or listing results
contain missing, unexpected or duplicate keys. It also checks these thresholds.

| Comparison | Minimum throughput | Maximum p95 latency |
| --- | --- | --- |
| Last vs. first cohort on each endpoint | 80% | 150% |
| Full gateway run vs. optional direct baseline | 90% | 125% |

## Ecosystem qualification runner

Install the pinned Python dependencies into an isolated environment, then run
the full client matrix against a dedicated gateway:

```sh
python3 -m venv <external-workspace>/s3-gateway-ecosystem-venv
<external-workspace>/s3-gateway-ecosystem-venv/bin/pip install \
  --requirement crab/scripts/e2e/s3_gateway_ecosystem_requirements.txt
export PATH="<duckdb-cli-directory>:<external-workspace>/s3-gateway-ecosystem-venv/bin:$PATH"
export S3_GATEWAY_ECOSYSTEM_ACCESS_KEY=...
export S3_GATEWAY_ECOSYSTEM_SECRET_KEY=...
python3 -B crab/scripts/e2e/s3_gateway_ecosystem.py \
  --endpoint https://gateway.example.invalid \
  --bucket logical-repository \
  --work-dir <external-workspace>/s3-gateway-ecosystem-work \
  --report <external-workspace>/s3-gateway-ecosystem.json
```

The full matrix also requires the AWS CLI, DuckDB CLI, s3cmd, Maven with Java
17 or newer, and Go. The runner validates required commands before traffic,
uses a random per-run prefix, suppresses child-process output on failure, and
stores no endpoint, repository, prefix, or credential identity in its report.
