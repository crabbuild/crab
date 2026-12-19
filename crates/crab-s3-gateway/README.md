# Crab S3 gateway

`crab-s3-gateway` exposes configured [Crab](https://crab.build)
repositories through the S3 REST API. Applications keep using their existing
S3 operations and configure the gateway endpoint, region, and credentials.

| Goal | Start here |
| --- | --- |
| Try two gateways with disposable data | [Local Compose stack](deploy/README.md) |
| Run a container against your own bucket | [Docker setup](#run-your-own-docker-container) |
| Connect an application | [Client settings and Boto3](docs/clients.md#configure-a-client) |
| Deploy or monitor an instance | [Operations](docs/operations.md) |

## Read an S3 address

```text
s3://analytics/main/tables/events.parquet
     │         │    └─ file path
     │         └─ ref
     └─ logical bucket (repository)
```

A read can select a branch, tag or full commit ID. Each write to a
writable branch publishes a Git commit. Follow the [key parser](src/namespace.rs)
and [namespace tests](src/namespace_tests.rs).

## When to use it

Use the gateway when an application already speaks S3 but the data should live
in a versioned, deduplicated Crab repository. The gateway is designed for data
tools, SDKs, and services that need ordinary object operations, listings, byte
ranges, checksums, conditional writes, or multipart uploads.

The gateway is not an AWS control-plane emulator. It intentionally does not
create buckets, manage IAM or bucket policies, issue STS credentials, or expose
AWS bucket version IDs. Git history remains the version model. See the
[protocol contract](../../crab/docs/architecture/s3-gateway-contract.md) for
the exact supported and excluded surface.

## Run your own Docker container

Only three settings are required: an existing AWS S3 bucket,
`AWS_ACCESS_KEY_ID`, and `AWS_SECRET_ACCESS_KEY`. The AWS identity needs bucket
listing and object read/write/delete permissions. Temporary AWS credentials
also need `AWS_SESSION_TOKEN`.

From the repository root, build the image:

```sh
docker build -f crates/crab-s3-gateway/deploy/Dockerfile \
  --build-arg "GIT_SHA=$(git rev-parse HEAD)" \
  -t crab-s3-gateway:local .
```

With your AWS credentials already exported in your shell, start the container:

```sh
docker run -d --name crab-s3-gateway --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -v crab-s3-gateway-state:/var/lib/crab/gateway \
  -e AWS_BUCKET=your-existing-bucket \
  -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN \
  crab-s3-gateway:local
```

The container discovers the AWS bucket region, generates separate gateway
client credentials, initializes an empty Crab v2 repository, and starts serving.
There is no TOML file, secret mount, ownership change, or separate initialization
command to prepare. Existing v2 data is reopened; incompatible or corrupt
repository data fails startup without being converted.

The defaults are:

| Setting | Value |
| --- | --- |
| S3 endpoint | `http://127.0.0.1:8080` |
| Client region | `us-east-1` (independent of the backend region) |
| Logical S3 bucket | `repository` |
| Default branch | `main` |
| Backing Crab repository | `crab://your-existing-bucket/repositories/default` |
| Local read cache | 2 GiB, disposable |
| Management listener | Container loopback only, port 8081 |

Retrieve the generated client environment into a private local file, then try
a signed upload and download:

```sh
umask 077
client_dir="$HOME/.config/crab-s3-gateway"
mkdir -p "$client_dir"
docker exec crab-s3-gateway cat /var/lib/crab/gateway/client.env > "$client_dir/client.env"

# Use a client subshell so your backend AWS credentials remain in the parent shell.
(
  . "$client_dir/client.env"
  aws --endpoint-url http://127.0.0.1:8080 \
    s3 cp ./example.parquet s3://repository/main/data/example.parquet
  aws --endpoint-url http://127.0.0.1:8080 \
    s3 cp s3://repository/main/data/example.parquet ./downloaded.parquet
)
```

Keep the generated client file private and outside source control. Keep the
named Docker volume when replacing or upgrading the container: it preserves
the gateway credentials and bucket binding. Repository contents and multipart
recovery state live in the backing bucket. A different backing bucket requires
a separate state volume.

Check backend readiness with:

```sh
docker exec crab-s3-gateway crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml --readiness-check
```

`AWS_REGION` or `AWS_DEFAULT_REGION` can explicitly select a backend region,
including environments that cannot reach AWS's global region-discovery endpoint.
For S3-compatible storage, also pass `AWS_ENDPOINT_URL_S3`; its default signing
region is `us-east-1`. Plain HTTP test endpoints additionally require
`AWS_ALLOW_HTTP=true`. These are backend settings; clients still use the gateway
endpoint and generated credentials.

For remote access, terminate HTTPS at your ingress and publish only port 8080
to that private network. The management port must remain private.

## Configuration

Use the [TOML settings](docs/configuration.md#configuration) for an explicit
setup, including [CDN qualification](docs/configuration.md#provider-cdn-qualification)
and [background maintenance](docs/configuration.md#background-maintenance).

## Follow a request

| Question | Reference |
| --- | --- |
| Which operations and ranges can I use? | [S3 compatibility](docs/clients.md#s3-compatibility) |
| How do branches and keys map to Git? | [Namespace and Git behavior](docs/publication.md#namespace-and-git-behavior) |
| When is a change visible? | [Batching and publication](docs/publication.md#mutation-batching-and-publication) |
| How do I verify a deployment? | [Health and observability](docs/operations.md#health-and-observability) and [qualification](docs/operations.md#development-and-qualification) |

## Further reading

- [Protocol contract](../../crab/docs/architecture/s3-gateway-contract.md) —
  canonical S3 behavior and exclusions
- [Architecture and implementation record](../../crab/docs/architecture/crab-s3-gateway.md) —
  ownership, data flow, and phased qualification
- [Compose qualification](deploy/README.md) — local packaged-image smoke and
  retained evidence
- [Operations runbook](deploy/operations.md) — production alerts and procedures
- [Example configuration](deploy/gateway.example.toml) — complete annotated
  configuration
- [Boto3 qualification client](../../crab/scripts/e2e/s3_gateway_boto3.py) —
  executable official-SDK coverage
- [Ecosystem qualification client](../../crab/scripts/e2e/s3_gateway_ecosystem.py) —
  executable data-tool, table-format, CLI, and SDK interoperability coverage
- [Sustained-write qualification](../../crab/scripts/e2e/s3_gateway_workload.py) —
  signed concurrent writes with integrity and time-window degradation gates
