# Multi-tenant S3 access to crab-server repositories

Any S3 client can read and write the repositories a `crab-server` hosts, using
an account's own S3 access key, without a Crab-specific adapter. This document
records the design, the reasons behind each decision, and the delivery phases.
The operator and client contract is in
[the server reference](../../../crates/crab-server/REFERENCE.md#serve-s3-to-accounts).

## Goals and non-goals

Goals:

- Unchanged S3 clients and libraries (AWS CLI, Boto3 and the other AWS SDKs,
  rclone, DuckDB, Arrow, Spark S3A) reach every repository that an account can
  reach in the browser, under the same permissions.
- One server serves every tenant: users, organizations, and their repositories
  appear without per-repository configuration.
- The wire protocol stays valid S3: legal bucket names, path-style and
  virtual-hosted addressing, SigV4 and presigned requests, standard XML errors.
- Writes are ordinary crab-server publications, so rulesets, protected
  branches, archive state, LFS locks, attribution, notifications, and Cell
  projections apply exactly as they do to a Git push.

Non-goals: AWS IAM and bucket policies, ACLs, object versioning, lifecycle
rules, replication, website hosting, Object Lock, SigV4a, and STS. Requests
for them fail with `NotImplemented`.

## Relationship to the S3 gateway

`crab-s3-gateway` serves operator-configured repositories, one bucket per
repository, from a static catalog with operator-issued keys. It remains the
product for deployments without crab-server, and crab-server can host it for
repositories outside its catalog (`s3_gateway`).

This design differs in each dimension that multi-tenancy changes: the catalog
is crab-server's own, keys belong to accounts, authorization is crab-server's
membership, and publication is crab-server's. It is therefore a protocol
adapter inside crab-server (`src/s3/`), in the same way as the GitHub API, not
a second gateway deployment. Making the gateway's engine pluggable instead
would move crab-server policy into the gateway and lose Cell bookkeeping.

The two surfaces share one key grammar and one set of S3 rules. The gateway
exports them as `crab_s3_gateway::namespace` (refs and paths) and
`crab_s3_gateway::protocol` (conditions, listing encoding, ordered tree
listing, and unsupported extensions), so a key and a condition mean the same
thing on both.

## Namespace

```text
s3://<owner>/<repository>/<ref>/<path>
```

| Part | Meaning |
| --- | --- |
| Bucket | The repository owner: a user or organization handle, or a namespace address such as `user-<32 hex>`, `org-<32 hex>`, or `local` |
| First key segment | The repository name, exactly as crab-server addresses it |
| Second key segment | The Git ref, in the gateway's grammar below |
| Rest of the key | The file path inside that ref |

The bucket is the tenant, because a bucket cannot name a repository. Bucket
names allow neither `/` nor uppercase letters or `_`, and stop at 63
characters, while repository names allow all three and reach 100 characters.
An owner, in contrast, is a DNS-safe handle or namespace, and it is the
natural tenant boundary.

Ref grammar, shared with the gateway:

| Ref segment | Git ref | Writable |
| --- | --- | --- |
| `main` | `refs/heads/main` | Yes, unless policy forbids it |
| `feature%2Fdata` | `refs/heads/feature/data` | Yes, unless policy forbids it |
| `refs%2Ftags%2Fv1` | `refs/tags/v1` | No |
| 40 hexadecimal digits | That commit | No |

Examples:

| Request | Meaning |
| --- | --- |
| `s3://acme/datasets/main/train/part-0001.parquet` | A file on `main` of `acme/datasets` |
| `https://s3.crab.example.com/acme/datasets/main/README.md` | The same addressing, path-style |
| `https://acme.s3.crab.example.com/datasets/main/README.md` | Virtual-hosted, with `[s3] url` |
| `s3://acme/datasets/refs%2Ftags%2Fv1.0/schema.json` | A file in tag `v1.0` |

Listing follows the hierarchy. Each level answers with folder prefixes until
the request reaches a ref:

| Listing prefix | Result |
| --- | --- |
| empty | One folder per readable repository of the owner (`datasets/`) |
| `datasets/` | One folder per branch (`main/`, `feature%2Fdata/`) |
| `datasets/main/` and deeper | The files and folders of that ref, in S3 order |

Above the ref level a listing always returns folders, with or without a
delimiter, because an unbounded walk of every branch of every repository is
not a meaningful S3 result. Within a ref, recursive listings are complete and
ordered by key bytes; Git's tree traversal already yields that order.

Rules that keep the namespace valid S3:

- Owners whose address is not a valid bucket name (1-2 character handles) are
  not reachable as buckets; listing buckets omits them.
- Keys are UTF-8 and at most 1024 bytes. Paths that are not UTF-8 are omitted
  from listings and cannot be addressed.
- Renames and transfers move the address. S3 has no redirects, so an old
  address answers `NoSuchKey` or `NoSuchBucket`.
- A key ending in `/` is a folder marker. Git cannot store an empty folder, so
  PUT and DELETE of a marker succeed without a commit, as on the gateway.

## Identity

S3 requests authenticate with **S3 access keys**: one access key ID and one
secret per key, issued to an account.

- **Issuance:** only an interactive browser session can create, list, or revoke
  keys, as with personal access tokens. A key cannot mint keys.
- **Scope:** `read` or `write`. A read key never publishes, whatever the
  account's role.
- **Lifetime:** 1-366 days, at most 50 keys per account. Issuance pins the
  account's lifecycle revision, so suspension or a SCIM change revokes every
  key for good.
- **Secrets:** SigV4 derives signing keys from the secret itself, so the server
  must know each secret; a stored digest cannot verify a signature. The server
  derives every secret with a keyed BLAKE3 hash, keyed from
  `auth.state_key_file`, of the key's ID and a random per-key salt. Storage
  holds only the salt, so it never holds a secret, and every replica derives
  the same one. A key recreated under the same ID gets a new salt, so a
  revoked secret never becomes valid again. Without a state key the server
  serves no S3. Personal access tokens cannot double as S3 secrets because
  only their digests are stored.
- **Format:** the access key ID is `CRAB` and the key's UUID in 32 uppercase
  hexadecimal digits, within IAM's 16-128 character `[A-Z0-9]` shape; the
  secret is 40 hexadecimal digits.
- **Grants:** a key acts as its account with individual, organization, and team
  grants. Like tokens, it carries no identity-provider group claims.
- **Verification:** every request reads the key's record and its account
  state, as browser sessions do. Nothing caches a verified key across
  requests; revocation applies to the next request.

Keys and personal access tokens share one credential store
(`auth/account_credentials.rs`): the per-account index written before the
record, the bounded listing that collects orphaned index entries, revocation,
and the browser-session-only management rule.

Unsigned requests are rejected. Anonymous reads of public repositories are a
later phase.

## Authorization

Every request resolves its repository first, then authorizes against the
account's current membership, exactly as the browser API does:

1. Resolve the bucket to an owner and the first key segment to a repository.
2. Admit the repository and refresh the account's current grant
   (`app::membership`), with public repositories readable.
3. Require read for reads and write for writes, capped by the key's scope.

A repository the account cannot read is indistinguishable from a missing one:
listings omit it and object requests answer `NoSuchKey`. Writes to a missing,
unreadable, or read-only repository all answer the same `AccessDenied`.

`ListBuckets` lists the owners whose repositories the account is granted:
public repositories alone never make another owner one of its buckets. Any
bucket with a repository the account can read, public ones included, exists
for `HeadBucket`, `GetBucketLocation`, and listings. Both answers come from
one catalog snapshot (`api::catalog::visible_matching`) rather than a
membership read per repository.

## Reads

A read pins one commit of the requested ref. Content, size, ETag, and
`Last-Modified` come from that commit. Reads revalidate the repository first,
so a read observes every write that completed before it.

- **ETag:** the Git object ID of the stored blob, quoted. It changes exactly
  when the content changes, costs nothing to compute in listings, and a PUT
  returns the ETag a later GET reports. Its 40 digits keep clients from
  mistaking it for an MD5 digest. `If-Match` and `If-None-Match` compare it.
- **Last-Modified:** the commit time of the pinned commit. Per-path change times
  would need a history lookup per key.
- **Ranges:** single byte ranges, served from the blob or, for stored content,
  from the verified LFS object or Crab artifact.
- **LFS and Crab pointers:** a path whose blob is a pointer reads as the
  referenced content, through the same verified path as the browser's stored
  file downloads (`api::artifact_content::stored_content`).

## Writes

Each successful PutObject, DeleteObject, or DeleteObjects request publishes
one commit (per repository branch for DeleteObjects) through crab-server's
native publication path. The server builds the blob, trees, and commit in
process and publishes them exactly like the browser editor does
(`receive::publish_objects`). Every policy that applies to a Git push therefore
applies to S3 writes, and a refused publication returns `AccessDenied` with its
reason.

- **Commits:** authored by the key's account, with a message such as
  `Put data/train.csv` that names the operation and path.
- **New branches:** a write to an absent branch creates it with a root commit,
  as on the gateway.
- **Concurrency:** a write builds on the current branch head and publishes with
  that head as the expected old value. When another writer moves the branch
  first, the server rebuilds on the new head, up to four attempts. Unrelated
  concurrent writes all succeed; S3's last-writer-wins rule holds per key.
- **Conditions:** `If-None-Match: *` creates only, and `If-Match` replaces or
  deletes only the expected object. Both evaluate against the head the commit
  builds on.
- **Refs:** tags and commit IDs are read-only.
- **Representation:** phase 1 stores Git blobs up to 32 MiB and rejects larger
  single-part uploads with `EntityTooLarge`. A path that holds a Git LFS or
  Crab pointer can be deleted but not replaced, so S3 never silently turns a
  stored file into a Git blob.
- **Capacity:** content stays in memory until publication packs it, so four
  writes run at a time per server.

## Serving

The S3 surface has its own listener, configured in `[s3]`:

```toml
[s3]
listen = "0.0.0.0:9000"
url = "https://s3.crab.example.com"  # optional; enables virtual-hosted addressing
```

Path-style requests at `/<owner>/...` would collide with the browser routes at
`/<owner>/<repository>`, so S3 never shares the public listener. `url` is also
what the settings page shows clients. Hosts below it select a bucket; every
other host is path-style, so clients that reach an address directly keep
working. Buckets report `us-east-1`, and signatures verify under any region.

The listener starts after Cell verification, stops the server if it fails, and
drains on shutdown before Git publication closes. The process log filter from
the gateway applies, so signed requests never reach logs.

## Phases

| Phase | Scope |
| --- | --- |
| 1 | Account S3 keys and their settings page; the tenant namespace; ListBuckets, HeadBucket, GetBucketLocation, ListObjectsV2 and ListObjects, HeadObject and GetObject with ranges and conditions, PutObject up to 32 MiB, DeleteObject and DeleteObjects through native publication |
| 2 | Large objects and pointer paths through Git LFS with `.gitattributes` rules; multipart upload; CopyObject; checksum headers and user metadata; per-path `Last-Modified` |
| 3 | Anonymous reads of public repositories; stable ID-namespace bucket aliases for short handles; S3 request metrics |

Phase 1 acceptance: an unchanged S3 client lists the tenants, repositories,
branches, and files an account can read; reads return byte-identical content
for plain and LFS files; writes appear as attributed commits that Git clients
fetch; a member without write access cannot publish; and a read key cannot
publish.
