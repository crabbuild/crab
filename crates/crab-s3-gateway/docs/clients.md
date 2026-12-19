# Connect an S3 client

[Back to crab-s3-gateway](../README.md)

## Configure a client

Configure clients with four values:

- endpoint: the gateway's S3 listener
- region: the gateway's configured `region`
- access key and secret: a gateway credential, not backend cloud credentials
- addressing style: path-style, unless `endpoint_domain` and wildcard DNS/TLS
  are configured for virtual-hosted requests

For example, Boto3 needs no Crab-specific adapter:

```python
import boto3

s3 = boto3.client(
    "s3",
    endpoint_url="http://127.0.0.1:8080",
    region_name="us-east-1",  # Source the generated client.env before running this script.
)

s3.put_object(
    Bucket="repository",
    Key="main/data/example.json",
    Body=b'{"ready":true}\n',
    ContentType="application/json",
)

response = s3.get_object(
    Bucket="repository",
    Key="main/data/example.json",
    Range="bytes=0-14",
)
print(response["Body"].read())
```

Temporary SigV4 credentials also require the configured session token. The
gateway accepts SigV4 headers, presigned SigV4 queries, signed streaming
uploads, and legacy SigV2 headers and queries. It does not support SigV4a or
issue/refresh STS credentials.

## S3 compatibility

The supported data-plane surface includes:

| Area | Operations and behavior |
| --- | --- |
| Bucket discovery | `ListBuckets`, `HeadBucket`, `GetBucketLocation`, `GetBucketVersioning` |
| Objects | `GetObject`, `HeadObject`, `PutObject`, `DeleteObject`, `CopyObject`, `GetObjectAttributes` |
| Listings | `ListObjects`, `ListObjectsV2`, delimiter and continuation semantics |
| Metadata | user metadata, standard content headers, tagging, ETags, modeled checksums |
| Conditions | read ETag/date conditions; atomic strong `If-Match` for writes, copies, and deletes; `If-None-Match: *` for object creation/replacement |
| Ranges | one open, closed, or suffix byte range; multipart part-number reads |
| Batch delete | `DeleteObjects`, including quiet mode and per-key results |
| Multipart | create, upload, upload-copy, list, abort, and complete with durable recovery |

Single PUTs and multipart parts may be as large as 5 GiB. Completed multipart
objects may be as large as 50 TB, subject to the backing provider's own object
and multipart limits. Checksums are validated before publication. Unsupported
modeled fields fail explicitly rather than being silently ignored.

Notable exclusions include bucket creation/deletion, ACLs, bucket policies,
AWS version IDs, browser POST policies, Select, object lock, retention,
replication, notifications, and server-side-encryption request headers. The
[protocol contract](../../../crab/docs/architecture/s3-gateway-contract.md) is the
canonical compatibility reference; this README is only an overview.

## Large objects, range reads, and deduplication

Large uploads use bounded temporary spools and Crab's verified LFS path.
Each content spool owns one temporary file, avoiding per-upload directory
creation and recursive cleanup; scratch accounting follows the file's lifetime.
`git_blob_max_bytes` is configured per repository, defaults to 1 MiB, and
accepts values through 64 MiB.

Objects at or below that limit remain ordinary
Git blobs; larger PUTs and copies use LFS. Literal upload bytes that parse as a
Crab or LFS pointer also use LFS, so downloading a pointer-text file returns its
original text rather than the referenced content.

PUT, COPY, and multipart
completion share this representation rule.

Multipart completion does not
assemble objects above the configured limit into a second full-size local file;
it validates and replays durable parts directly into LFS. Configure the same
limit on every gateway instance serving a repository so writers use one
representation policy.

Objects already represented by Crab/Xet keep their deduplication. A byte-range
GET reconstructs only overlapping Xet chunks and streams the selected bytes
through bounded backpressure. It does not hydrate the complete logical file or
create response-sized scratch.

Complete GETs retain whole-file verification.
Every Xet response withholds its final chunk until reconstruction reaches
successful EOF, including range responses. Multipart range copies use the same
verified stream directly into their upload spool, avoiding a second on-disk copy.

GET, HEAD, and listing share lazy attribute replay for each immutable commit.
A lookup stops at the newest delta that answers its path; other paths reuse
inspected changes and checkpoints. Blob-ID checks prevent a Git edit from
inheriting metadata for older content.

The process uses a required local read cache shared by its configured
repositories. Put the cache on a private, capacity-limited volume separate from
request scratch. Cache contents are disposable; Crab repository state remains
authoritative.
