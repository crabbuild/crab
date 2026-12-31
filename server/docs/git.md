# Git transport

## Git storage and recovery

Git and the signed-in Crab CLI speak Git over HTTPS. The client sends ref
commands and a Git pack. Crab Server validates the update and prepares the
capsule. The Repository Cell then decides the exact update under the owner
epoch. An uploaded pack alone cannot advance a branch.

The owner can show a branch or tag as soon as the Cell commits it. Git
success waits for the refs and capsules to reach object storage for direct
`crab://` readers. A disconnect during that wait leaves the outcome
uncertain. A replacement owner can still finish the push.
[The push log](../DESIGN.md#log-branch-and-tag-pushes-in-the-cell) lists
which pushes take which path. [Publication and recovery](cellar-architecture.md#end-to-end-read-and-write-path)
describes how an owner resolves an interrupted decision.

The direct `crab://` helper reads the same capsule-v2 repository from its
physical storage prefix. Clone and fetch resolve the committed refs and
install Git objects locally. Pull then integrates the fetched history.
The operator must use the actual catalog placement under `storage.url`.
Renaming a repository can leave its storage prefix unchanged.

| What needs recovery? | Required source |
| --- | --- |
| Git refs, commits, trees and blobs | The consistent repository view, including its root, ref heads, transaction records, capsules, checkpoints and referenced packs |
| Large file contents | The referenced LFS objects or Crab shards and xorbs. Shared objects can live outside the repository prefix |
| Git browse history and attribution | A verified Git snapshot. Background maintenance can rebuild the [browse indexes](browser.md#browse-indexing) |
| Repository identity, grants, pending decisions, issues and reviews | Durable [Cellar state](../CELLAR.md#object-storage-layout), including the catalog. Git history alone cannot reproduce these records |

For a replacement node with `cells.durability = "bucket"`, preserve the
complete storage root, deployment configuration and keys. Cellar restores
its durable state into the new local data directory. For an offline Git-only restore,
stop direct writers and [adopt the existing repository](development.md#create-or-adopt-repositories)
with explicit grants. Adoption verifies dependencies and initializes an
empty collaboration Cell. Never initialize a replacement Cell over a missing
catalog-ready repository.

Keep managed writes on HTTPS. Direct bucket writes bypass branch rules,
Cell decisions and webhook reservations. Use scoped storage access for
operator recovery only.

### Switch publication while serving reads

Use the [live handoff procedure](../../cli/docs/storage.md#hand-off-a-live-repository)
when the managed and direct remotes share the same physical repository.
Stage a new server with `repository adopt --from-generation` while the
standalone writer serves traffic. Check HTTPS reads before activation.
The object-store writer gate blocks a switch while a publication or
unresolved Cell decision holds the repository. Activation changes the
authorized shared prefix and generation together. Clients still need
the active remote and its credentials. The command never redirects clients
or changes bucket policy.

To return to standalone, reverse the transfer while Crab Server is up.
Retain the catalog and Cells to resume the same managed identity later.
Use offline recovery when the bucket or physical Git prefix changes.

### Recovering large files

For a repository-only restore, stop writers and garbage collection. Take a
consistent copy of the canonical Git data and its dependencies across all
reachable history, including older versions and other branches. In the
table, `repo` is the physical repository prefix and `shared` is the shared
content prefix. Preserve the suffix after each prefix.

| Git representation | Objects to restore |
| --- | --- |
| Native Crab/Xet pointer | Git capsule pointer catalog plus its referenced `shared/shards/` and `shared/xorbs/` bodies |
| Git LFS pointer, including uploads via `crab-xet` | `repo/lfs/objects/aa/bb/<sha256>` for each referenced object, where `aa` and `bb` encode the first two bytes of the hash |

An unscoped direct store uses bucket-level `.crab/` for `shared`. Crab Server
uses `storage.url/.crab/`. When changing roots, place the required shared
objects under the destination root before adoption. Keep shared buckets
isolated by copying only the repository's authorized dependencies. The server
does not search outside its configured root. A copy of `v2/` alone can retain
the Git history while losing the data behind pointers.

For example, a standalone repository at `s3://example/repositories/team/project`
can become a managed repository under `storage.url = "s3://example/repositories"`.
Here the Git and LFS paths stay in place and the Xet root changes. For an offline restore, stop the
service, direct writers and GC. Follow the [offline copy procedure](../../cli/docs/storage.md#move-large-files-between-storage-roots)
with operator storage credentials, then pin adoption to its result.

```sh
set -eu
report=$(crab storage copy-content \
  --from-root s3://example --from-prefix repositories/team/project \
  --to-root s3://example/repositories --to-prefix team/project --json)
state=$(printf '%s' "$report" | jq -er '.data.state_digest')
crab-server --config server.toml repository adopt \
  --owner team --name project --prefix team/project \
  --members-file members.toml --expected-state "$state"
```

Revoke direct write access before starting managed writes. The server can
also adopt an already complete snapshot independently of the CLI. It verifies
the reachable objects before publishing the catalog entry. A missing shard,
xorb or historical LFS object blocks adoption. Restore the missing bytes
from backup and retry. Verify commit IDs and file contents from a clean client.
A Git checkout uses Git LFS for LFS pointers. For native pointers, use
[`crab repo read-file --content xet`](../../cli/docs/repositories.md#browse-hosted-files)
with a full commit ID. Use `--content lfs` for a pinned LFS download.
Each command issues one authenticated HTTPS GET for the selected path.
The server reuses the [download](downloads.md) reader. Budget for the
Git snapshot and pointer lookup, then the LFS payload or the selected shard
and xorb reads. Native reads also publish temporary retention metadata
to protect against concurrent garbage collection. Downloads create no
additional permanent copy of the payload.

Run the [interoperability scenario](../../scripts/e2e/hosted_interop.py)
on isolated RustFS with the [development prerequisites](development.md#meet-the-prerequisites),
Git, Git LFS, the AWS CLI, Caddy and OpenSSL. The fixture publishes directly,
stages HTTPS reads, switches writers in both directions and rejects retired
writers. It adds native Xet data and another LFS version between preparation
and activation. It kills the server immediately after Git reports an atomic
branch creation, annotated tag and deletion. Before any server restart, a
fresh CLI checks those refs, Git history, native Xet bytes and three LFS
versions in an isolated recovery bucket. The scenario continues with
a cold restart and separate adoption without browse indexes. The recovered
CLI clone can access only the destination bucket. The scenario also checks
an unrelated xorb, missing content, retries and stale snapshots.

```sh
python3 -B scripts/e2e/run_serverless_git_rustfs.py \
  target/debug/crab target/debug/crab-server --interop
```

## Git HTTP reads

The Clone menu exposes `/git/{owner}/{name}.git`. Git uses protocol version 2 for ref discovery, shallow and deepen requests, object filters, and pack streaming.

### Create a scoped Git token

Signed-in members create a repository-scoped token under **Git access**. Read scope permits fetch, LFS download, and [Python dataset reads](browser.md#use-a-dataset-in-python). Write scope also permits push, status reporting, and LFS upload when membership permits those actions.

Use `crab` as the username and the token as the password. Store the credential in a credential manager.

Git credential helpers ignore HTTP paths by default. Enable path matching before saving repository tokens:

```sh
git config --global 'credential.https://git.example.com.useHttpPath' true
```

`POST /api/git-token` accepts a JSON body up to 2 KiB:

```json
{
  "owner": "your_team",
  "repository": "your_project",
  "access": "read"
}
```

The response contains the secret, target, permission, and remaining session
lifetime. Shared storage retains only token hashes.

A write token for an organization repository can opt in to closing related
issues with Git commit messages. Select the option under **Git access** or
send `"close_related_issues": true` when generating the token. Crab checks
the account's current Write access on each issue repository before publishing
the default branch. The option grants no other access to those repositories.

Token rules:

- Scope binds one owner, repository, and `read` or `write` permission
- Effective access intersects token scope with current membership
- A read token never inherits write capability
- Each session retains at most 10 tokens
- Sign-out, replacement sign-in, and explicit revocation invalidate tokens
- Explicit revocation clears the session's token index before token object
  cleanup. Authentication rejects any token missing from the current index.
- Revocation is enforced on the first request after it is reported, which takes
  about two seconds. An already admitted request drains

If the repository or organization credential store is unavailable, Git and LFS
requests with a deploy or automation token receive HTTP 503. Retry after the
service recovers. The server does not prompt for replacement credentials.

### Create a deploy token for CI

In **Settings → Deploy tokens**, a signed-in repository administrator can
create a named, read-only credential that lasts 1, 7, or 30 days. Use the
username `crab` and store the displayed password in the CI secret store.

Deploy tokens allow Git fetch and Git LFS download. They cannot push, upload
LFS objects, or publish status checks. The secret appears once on creation.
If the reply is lost, reload the token list, revoke the new entry if present,
and create another.

Deploy tokens belong to a repository UUID. Signing out, changing the
creator's access, renaming the repository, or transferring ownership leaves
them active until expiry or revocation. An administrator can revoke each
token individually, including on an archived repository. Revocation applies
to new Git and LFS requests and to the next repository permission check on
every replica. A transfer past its last check can finish.

`GET /api/repos/{owner}/{name}/settings/deploy-tokens` lists active metadata
and returns the current `version`. Use it as `expected_version` when posting
`{"edit":{"kind":"create","name":"Nightly build","days":7},"expected_version":0}`
to the same endpoint. Revoke with `edit.kind` set to `revoke` and `edit.id`
set to the token's ID. A stale version returns HTTP 409. A repository can
have up to 32 active deploy tokens.

Issue/revoke and their security-audit outbox commit in the same Repository Cell
transaction. Events use `source: deploy_token`, `target: null`, the actual browser
sign-in UUID and a typed change naming repository/credential UUIDs (plus issuance
expiry). Neither the secret nor digest is exported. Native source revisions are
the deploy ledger version, independently of the Directory recording sequence.
Only real grant changes create events; repeated/no-effect revoke creates none.

Ledger format2 requires stopped-writer preparation for existing repositories via
`cells prepare-deploy-audit --repository UUID`; the corresponding
`deploy-audit-status` inspects readiness. These private mTLS controls also accept
catalog-deleted repository UUIDs. Preparation preserves legacy grants and invents
no issue/revoke history.

Malformed/oversized ledgers or insufficient future revoke
revision capacity stop preparation actionably; serving does not decode legacy.
Retain source/native data until exact acknowledgement. The background sweep and
`accounts reconcile-security-audit` deliver at most one deploy event per frame,
even with browser authentication disabled.

Deleted repository retention and
restoration semantics remain unchanged; a restore-window deadline cannot justify
purging an undelivered source. Large-fleet delivery latency is not qualified.

### Fetch through smart HTTP

The server rejects Git protocol versions older than version 2. Override a conflicting client configuration with `git -c protocol.version=2`.

```sh
git -c protocol.version=2 clone \
  https://git.example.com/git/your_team/your_project.git
```

The server supports buffered, gzip-compressed, and chunked upload-pack requests. Authentication and membership checks precede command handling. An empty
authentication probe needs no Git storage reads. Protocol v2 `ls-refs` and
receive advertisements resolve current visible refs without opening packs or
browse indexes. An import fetch uses its pinned capture. Discovery never
authorizes an object request. Fetch still opens the verified repository and
checks visibility.

#### Negotiate a push from an older branch

If the remote has advanced and your checkout lacks its advertised tips,
Git can resend history the server already has. From the checkout, try
negotiation for one push to a remote named `origin`.

```sh
git -c push.negotiate=true push origin HEAD
```

Git asks for common history before building its pack. This costs an extra
exchange and can save bandwidth when branches diverge. The server advertises
protocol v2 `wait-for-done`. It answers negotiation-only rounds with visible
common object IDs or `NAK`, without sending a pack. Acknowledgment here
does not publish a ref. Receive still checks the incoming pack, dependencies,
leases and current policy before making the ref visible in storage.

#### Slow replies behind a proxy

Load balancers close a connection that stays silent for their idle timeout,
often 60 seconds. While a push or fetch is still working, the server sends an
empty packet every five seconds, as stock Git does.

After five quiet seconds the server starts its reply with HTTP 200. A failure
after that point reaches the client as a fatal Git message instead of an HTTP
status.

This needs the `side-band-64k` capability for a push and `sideband-all` for a
fetch. Stock Git sends both. Other clients get the reply only once it is ready.

#### Admission and transfer limits

Concurrent `ls-refs` and push advertisements on the same repository owner
can share a capture if they join before the first storage read. Each request
still applies its own visibility scope and protocol options. A request arriving
during a capture starts a new group. Git negotiation and LFS batch requests
do not wake the webhook sender.

Upload command parsing and receive advertisements share a per-process
limit. A fetch request takes its slot once its body has arrived, so a client
that sends nothing holds none. A body above 64 KiB takes a separate slot while
it arrives. Fetch releases its slot after parsing and must take a transfer slot
before planning.

Push has its own slots, so clones cannot use up the capacity for pushes.

| A push waits for | How long | And keeps it until |
| --- | --- | --- |
| A place among those in progress, eight per slot | 30 seconds | It ends |
| A second place if its pack is above 1 MiB or of unknown size, two per slot | The same 30 seconds | It ends |
| Disk space for its pack | 30 seconds each time that the pack outgrows it | It ends |
| A slot, once the pack has arrived | As long as the whole push may take | It waits for its commit in the [push log](../DESIGN.md#log-branch-and-tag-pushes-in-the-cell) |

A fetch waits up to 30 seconds for its slot. A request that waited too long fails with
HTTP 429. Git reports that and does not try again.

Slots belong to one server process, and taking one makes no storage request.
Each process has 4 to 64 of each kind: half of its memory divided by 256 MiB.
A fetch gives its slot back once its pack is complete on local disk.

A fetch takes the disk space of its files before it writes them, and returns it
once the client has the pack. While Git builds a pack from other packs, that is
twice their size, or more if the result outgrows them. The server stops Git when the
disk is full or the client is gone. If a repository is too large for that, the server
selects the objects of a long fetch one by one, which takes longer.

All fetches of a process share three quarters of its
[local disk budget](limits.md#disk-and-shutdown), so clones cannot use up the disk that pushes
need. A fetch waits up to 30 seconds for space. Then it fails and asks the user
to retry. While it waits, it ends a download whose client took less than 8 MiB in the
last minute. Packs that the server builds for itself, as for a merge between forks,
can use the whole budget.

Fetches that need many objects at once wait for memory, and other reads keep half of
it. The memory for all reads of a process is 256 MiB with 1 GiB of memory, 384 MiB with
2 GiB and at most 417 MiB. The largest object has to fit, so use at least 2 GiB if an
import stored one of nearly 256 MiB.

Fetches of the same commits share one pack if their clients name the same history
or none, as when the jobs of a pipeline start together. The first request builds
it, and the others wait without a slot. The pack stays on local disk for up to five
minutes, unless anything else needs the space. Every request still has to see the
commits that it asks for.

Git lists refs first and asks for their commits in a second request. When a force
push or a deletion takes a commit away in between, the repository's owner still
serves it for 30 seconds. Later requests for that commit get HTTP 403.

When validating a push, Crab checks that existing objects are visible
before looking up their Git types. For a pack with an authenticated kind
sidecar, the first lookup reads the sidecar once per capture. Later lookups
use its pack-offset order and the verified pack index. If type metadata is
unavailable, the server verifies the object body.

Fetch request rules:

| Resource | Limit |
| --- | ---: |
| Upload parsing, probes and ref advertisements | 4 to 64 per process, by memory |
| Concurrent fetches, LFS transfers and archives | 4 to 64 per process, by memory |
| Concurrent pushes | 4 to 64 per process, by memory |
| Disk space of all fetches | Three quarters of the process's disk budget |
| One Git object | 256 MiB |
| Wait for disk space | 30s |
| Download without progress | 60s |
| Slowest download while others wait for disk space | 8 MiB per minute |
| Commits that a push replaced or deleted | 30s, for the last 16 such pushes |
| Request body deadline | 30s |
| Transmitted or decoded body | 4.25 MiB |
| Parsed command payload | 4 MiB |
| Transfer profile | 2 hours |

Unknown content encodings return HTTP 415. Invalid gzip returns HTTP 400. Oversized bodies return HTTP 413. Gzip expansion runs on a bounded blocking worker.

HTTP responses end with a flush packet and end-of-file. They do not send the response-end packet used by the standard-input remote helper.

A server that has to stop during a response fails it at the HTTP level. So neither a client nor a proxy can take a part of a pack for a complete response.

### Fetch Go modules

A repository serves as a Go module whose path is its address, such as
`git.example.com/your_team/your_project`. Go commands request that path, or a
package path beneath it, with `?go-get=1`. The server answers with a
`go-import` tag that names the repository's Git URL.

It builds the answer from
the path alone, so the answer reveals nothing about private repositories. Go
then fetches over Git, which checks access as usual.

Tag releases `vX.Y.Z`. For private repositories, keep Go off the public proxy
and checksum database. Go runs Git without prompts, so store the repository's
credential first, as described in [Create a scoped Git token](#create-a-scoped-git-token).

```sh
go env -w GOPRIVATE=git.example.com
go get git.example.com/your_team/your_project@v1.2.3
```

Module paths cannot include a port, so the public URL must use the default
HTTPS port.

### Repeat native fetch qualification

Configure a credential helper or `GIT_ASKPASS`, then run:

```sh
python3 server/tests/verify_git_transport.py \
  --url http://127.0.0.1:8788/git/your_team/your_project.git \
  --source /path/to/read_only_source \
  --revision 0123456789012345678901234567890123456789 \
  --workdir "$HOME/Workspace/Github/crab-qualification"
```

The work directory must already exist on the mounted workspace volume. The verifier leaves two native Git client repositories for inspection.

The isolated native process harness can also publish an exact-size object with
stock Git LFS, resume a byte-range download, restart the server and verify a
fresh clone's bytes:

```sh
python3 server/tests/qualify_cellar_process.py \
  --binary "$CARGO_TARGET_DIR/debug/crab-server" \
  --large-file-bytes 3221225472 \
  --artifacts "$CARGO_TARGET_DIR/large-file-process-proof"
```

The byte count is a qualification input, not a product limit. The harness checks
scratch capacity before generating data and uses its own disk-backed Docker
volume, which it removes on exit. The reusable container workflow accepts the
same `large_file_bytes` input and requires matching completed evidence.

## Git LFS transfers

Git discovers LFS at `/git/{owner}/{name}.git/info/lfs/objects/batch`. No separate `lfs.url` is required.

### Understand the LFS protocol

The batch API supports SHA-256 `basic` transfers. Read tokens download; write tokens upload. By default, every action URL uses the configured canonical origin and the same scoped token.

```mermaid
sequenceDiagram
    participant G as Git LFS client
    participant H as HTTP server
    participant T as Temporary file
    participant S as Object storage

    G->>H: POST batch request
    H-->>G: Scoped upload or download action
    G->>H: PUT object bytes
    H->>T: Stream private body
    H->>H: Verify size and SHA-256
    H->>S: Publish multipart object
    H-->>G: Success
```

Uploads stream to a private temporary file, then use `crab-lfs` for verified bounded-memory multipart publication. Full downloads hash the delivered object through successful end-of-file. Partial-range downloads verify the complete object or a matching durable verification receipt, bind that proof to the provider's strong object validator, and only then open a backpressured response. A range that spans the complete object uses the full-delivery hash contract.

Already verified objects omit upload actions. Missing or corrupt downloads return per-object errors. A successful upload needs no separate verify request. Git receive proves referenced LFS content again before publishing a commit.

### Upload changed chunks with Crab

Crab CLI offers the `crab-xet` transfer adapter for personal token uploads.
The server selects it for a batch with at least one object of 1 MiB or
more when every object is nonempty and at most 4 GiB. Other batches and
downloads use Git LFS `basic`. Xet supplies content-defined chunk boundaries
and hashes. The server stores an ordinary SHA-256 Git LFS object.

Under the repository's `info/lfs` URL, the adapter uses three operations.

- `POST crab-xet` supplies the repository UUID, LFS OID and size, ordered
  pairs of chunk hash and length, and optional prior object or resume ID.
  The server returns a session ID and ordered indices of missing chunks.
  Recipes are limited to 12 MiB and 131,072 chunks of at most 1 MiB each.
- `PUT crab-xet/{session}?first={index}` supplies complete missing chunks
  in order, up to 8 MiB. The server verifies the hashes before advancing
  the batch cursor. Repeated chunks need one copy.
- `POST crab-xet/{session}` requires complete coverage, rechecks the grant
  and publishes through the same LFS verification and GC guards as basic.

Each call requires write access and the same personal token. A locally staged session
reserves the object size on the serving process for up to 30 minutes.
Each process admits up to 16 staged sessions and four per grant.

A restart,
expiry or ownership move can require sending the object again. No session
can publish a Git ref. The optional base is read from this repository alone.

### Delegate large LFS transfers to S3

By default Crab Server streams LFS bytes. To let clients reach the same
bucket through a separate path-style HTTPS origin, set this option on each
serving peer. The internal storage endpoint can remain private.

```toml
[storage]
url = "s3://bucket/repositories"
lfs_transfer_origin = "https://objects.example.com"
```

Use an authenticated deployment with a dedicated storage origin, matching
region and bucket, and a provider that enforces conditional writes and
SHA-256 checksums. Preserve the signed host, path, query and headers.
Keep the bucket private.

Redact query strings from logs. An action is a
bearer URL for one method and key, valid for up to 300 seconds. Revocation
blocks new actions and publication, but an issued URL can still be used
until it expires.

Expire abandoned or replayed staging objects under
`.crab/http-server/v1/lfs-staging/` within the storage root using a bucket
lifecycle rule longer than the 30-minute session lifetime.

- For personal tokens, verified downloads of at least 1 MiB get an
  authenticated basic action with no Crab authorization header. Git LFS
  checks the downloaded SHA-256. Each full download moves one object GET
  to the client. The server verifies up to four objects at a time in a
  delegated download batch and returns actions in request order. A matching
  checksum HEAD replaces the receipt lookup for that object.
- For a new Crab Xet recipe with `direct: true`, no base and no repeated
  chunks, a 1 MiB through 4 GiB object can receive an `upload` action
  instead of chunk indices. The client sends one PUT with `If-None-Match: *`
  and `x-amz-checksum-sha256` to a private session key. Completion checks
  the grant, size and SHA-256 before conditional copy to the canonical key.
  Ref publication still requires Git receive.
- The private S3 endpoint must support checksum-enabled multipart copy.
  Crab compares the staging and destination sizes and provider SHA-256
  checksums before acknowledging completion. It binds the receipt to the
  validator from the same destination response. Git receive still hashes
  the canonical bytes independently before publishing a ref.
- Budget for a staging PUT, two verification HEADs, a one-part conditional
  copy (initiate, copy part, complete), a receipt PUT, staging cleanup
  and the Git receive GET. The initial upload batch also probes for an
  existing object. A missing or unusable checksum requires ordinary byte
  or receipt verification, which can add full reads. On encrypted buckets,
  grant the server the permissions needed to retrieve checksums.
- A create conflict ends that copy attempt. The server verifies the
  existing object, reuses a valid winner and streams a repair from staging
  only when needed. Repair verifies size and SHA-256 before multipart
  completion. A failed integrity check cannot publish a Git ref.
- Incremental or repeated chunks retain Xet reuse. Basic uploads, small
  objects and repositories subject to organization billing retain the
  server transfer path. No client needs bucket credentials.

### Apply LFS limits

| Resource | Limit |
| --- | ---: |
| Batch objects | 200 |
| Batch JSON | 64 KiB |
| Batch body budget | 30s |
| One LFS object | Storage-provider multipart object limit |
| Aggregate dependency content | No separate logical-byte cap; bounded receive work |
| Verification or byte transfer | 30 minutes |
| Shared fetch, LFS and archive transfers | 4 to 64 per process, by memory |

Repository capacity and individual transfers are separate. Crab does not impose a
10 GiB file limit or a TB/PB repository byte limit. LFS objects follow the selected
provider's multipart profile; S3-compatible implementations may impose a lower
ceiling than AWS S3.

Xet files span bounded xorbs and retain the existing shard,
recipe and chunk-count bounds. Every pointer still receives full origin content
verification before Git publication; a matching receipt cannot replace that proof.

Large-object uploads currently reserve and spool the complete body on node-local
staging before multipart publication. A node must have sufficient admitted disk
capacity for that object, and transfer concurrency and thirty-minute operation
budgets still apply.

These are resource and operation limits, not repository-size
limits. Multi-TB/PB production scale needs representative object-count, metadata,
throughput, recovery and provider qualification; passing a multi-GB transfer does
not establish that scale. Release assets retain their independent 512 MiB limit.

A started multipart operation keeps its permit and temporary file while it completes or aborts. This drain can extend beyond the thirty-minute request budget and server shutdown.

LFS object `GET` supports one RFC 9110 byte range in closed (`bytes=0-99`),
open (`bytes=100-`), or suffix (`bytes=-100`) form. A partial response returns
HTTP 206 with `Accept-Ranges`, `Content-Range`, `Content-Length`, and a strong
OID-based `ETag`.

A matching `If-Range` resumes the transfer; a stale validator
returns the complete HTTP 200 representation so the client replaces its partial
copy. Malformed or unsatisfiable single byte ranges return HTTP 416 with
`Content-Range: bytes */size`.

Unknown units and multi-range field values are
ignored, returning the complete HTTP 200 representation rather than creating an
unbounded multipart response.

`HEAD` describes the complete representation and ignores `Range`, as required
for methods whose range semantics are undefined.

The container gate uploads a 1 MiB LFS object, downloads an initial range through
Caddy, resumes into the same file, and compares the completed bytes with the
source. Browser blob downloads continue to return exact pointer bytes.

### Coordinate edits with LFS file locks

The server implements the Git LFS File Locking API below the repository's
automatically discovered LFS URL:

| Method and route suffix | Permission | Result |
| --- | --- | --- |
| `POST /locks` | Write | Create one exclusive repository-path lock |
| `GET /locks` | Read | List active locks, optionally filtered and paginated |
| `POST /locks/verify` | Write | Partition active locks into `ours` and `theirs` |
| `POST /locks/{id}/unlock` | Write | Release the caller's lock, or another lock with `force: true` |

```mermaid
sequenceDiagram
    participant A as Alice / git-lfs
    participant H as crab-server
    participant S as Object storage
    participant B as Bob / git-lfs

    A->>H: POST /locks {path}
    H->>S: Conditional create by path hash
    S-->>H: Stable lock ID
    H-->>A: 201 lock
    B->>H: POST /locks/verify
    H->>S: List active records
    H-->>B: theirs: Alice's lock
    Note over B: Standard pre-push hook gives early feedback
    B->>H: receive-pack changes the locked path
    H->>S: Acquire repository LFS-lock guard
    H->>S: Recheck active locks before ref commit
    H-->>B: Reject every updated ref
    A->>H: POST /locks/{id}/unlock
    H->>S: Owner + ID checked CAS tombstone
    H-->>A: 200 released lock
```

Lock ownership stores the authenticated provider subject, not a mutable display
name. Responses resolve the current repository-member name and fall back to the
subject for an old or local record. A same-owner create is idempotent.

An exact
unlock retry returns the existing tombstone, while a stale ID cannot release a
replacement lock. `force: true` follows the Git LFS contract and requires write
access, not repository-administrator access.

The lock JSON body is limited to 16 KiB. Paths contain 1–4,096 UTF-8 bytes and
must be valid repository-relative Git paths. Page limits range from 1 through
100; IDs and cursors contain at most 128 bytes.

One request has a 30-second
budget and shares bounded server admission. `ref` and `refspec` remain
authorization hints as defined by version 1 of the protocol; locks are not
branch-scoped.

Lock create and unlock operations share one durable repository guard with Git
publication. Receive validates every newly introduced commit, hashes its exact
raw Git paths, and rechecks as many as 10,000 active lock records immediately
before committing the ref transaction.

Additions, deletions, content or mode
changes, tree/leaf replacements, and both sides of a rename count as changes.
Merge commits are compared with every parent. A change followed by a revert in
the same push still counts; comparing only the final trees would let an
intermediate locked edit bypass policy.

Storage, coordination, cancellation,
and lock-limit failures reject the push rather than skipping enforcement.

When `locksverify` is unset, Git LFS probes the endpoint and may print the exact
configuration command needed to enable enforcement. Teams should set the
URL-scoped value to `true`; the pre-push hook then reports the caller's locks,
fails closed on verification errors, and halts a push that changes a path in
`theirs`:

```sh
git config lfs.https://git.example.com/git/team/project.git/info/lfs.locksverify true
```

This client setting provides early feedback, but a modified client can bypass
it. The server-side receive rule remains authoritative and rejects the same
conflicting path before ref publication. An owner's own lock does not block
that owner.

Only the server workload identity should have write access to the storage root.
A principal with direct object-store write access is an operator outside the
HTTP authorization boundary and can mutate lock records or any other
repository state.

## Native Git push

`POST /git/{owner}/{name}.git/git-receive-pack` accepts exact Git commits and atomic ref updates. [Native Git write design](../DESIGN.md) documents the complete publication boundary.

### Know the supported operations

| Operation | Support |
| --- | --- |
| Initial branch push | Supported |
| Fast-forward branch update | Supported |
| Branch creation and deletion | Supported, except protected or default-branch deletion |
| Deletion of a missing ref | Succeeds with a warning, as in stock Git |
| Lightweight and annotated tags | Supported |
| Atomic multi-ref batch | Supported |
| Forced or non-fast-forward update | Rejected atomically unless a branch ruleset allows it |
| Protected-branch direct update | Rejected after repository initialization |
| Shallow-client push | Supported when omitted parents resolve from committed visibility |

The server preserves every submitted OID. It never synthesizes a replacement commit to make an update fit policy.

### Follow publication from request to readable ref

```text
Receive   Authenticate → spool → parse
Protect   Ref leases → GC fences → pin snapshot
Prepare   Quarantine → validate → plan pack and visibility
Upload    Prove dependencies → write immutable objects
Commit    Recheck policy → Cell decision → publish refs
Report    Invalidate local reads → queue maintenance → report status
```

The server acquires sorted ref leases, the shared namespace lease for creates or deletes, and both GC fence domains. It rechecks authorization and archive state immediately before commitment.

The owner queues recovery and final publication for each loaded repository.
Each wait has a 30-second limit. A timeout returns HTTP 429 before the new
decision. Different branches can prepare and upload immutable data concurrently.
Readers continue to use committed refs while a push is in progress. See
[Git publication and recovery](cellar-architecture.md#end-to-end-read-and-write-path)
for the owner and storage guarantees.

### Apply receive limits

| Resource | Limit |
| --- | ---: |
| Request body and prepared pack | 8 GiB |
| Cooperative receive budget | 30 minutes |
| Pause while the body arrives | 60 seconds |
| Incoming objects | 5,000,000 |
| One Git object | 128 MiB. An [import](repository-apis.md#git-imports) accepts 256 MiB. |
| Total inflation | 64 GiB |
| Delta depth | 128 |
| Ref commands | 1,024 |
| Graph traversal steps | 100,000,000 |
| Graph object bytes read | 64 GiB |
| Existing logical objects inspected while validating receive | 5,000,000 |
| Existing object-store requests while validating receive | 6,000,000 |
| Dependency pointers | 1,024 |
| One dependency file | Pointer format and storage-provider limits |
| Aggregate dependency content | No separate logical-byte cap |
| Publication lease lifetime | 5 minutes, renewed while owned work drains |

Receive staging shares the Cell local-disk budget. A push that declares its size
reserves that much. One that streams its body starts with 16 MiB. It doubles that
as the body arrives, in steps of at most 256 MiB. Admission covers the received
body and every simultaneously live quarantine, inflated-object, decoded-object,
prepared-pack and index-sidecar file. File growth reserves capacity first;
directory cleanup releases it after owned workers drain. Overwriting or renaming
an admitted file does not charge its bytes again.

Temporary disk use can exceed the wire limit because these files overlap. A
transfer that exceeds total staging capacity returns HTTP 413; temporary shared
disk pressure returns HTTP 429, for the body once it waited 30 seconds for space.
Those errors describe staging capacity rather
than the 8 GiB wire-body limit. Native receive reports them as HTTP failures,
preserving malformed-pack rejection as a separate Git protocol result.

### Handle rejection and uncertain outcomes

The server rejects the whole atomic batch for stale tips, namespace collisions, malformed commands, corrupt packs, missing bases, invalid graphs, missing pointer content, protected refs, or policy violations.

The current symbolic HEAD cannot be deleted. Git reports `deletion is prohibited`. Protected names report `protected branch requires a pull request`.

A disconnect or deadline signals cancellation. Owned workers count as pushes in progress and keep their GC protection until cleanup finishes. Cancellation before the commit leaves refs unchanged.

Most pushes commit in the Repository Cell before the installer publishes
them. See [which pushes use the log](../DESIGN.md#log-branch-and-tag-pushes-in-the-cell).
Later requests can see the push during that wait. The rest of this section describes
publications that write object storage directly.

After a marker attempt, the transaction can be committed even when the client loses the response.
The server binds the exact receive wire body, repository, and authenticated subject to a deterministic publication plan.

Retrying that identical wire request can resolve its durable plan receipt after a lost response or pod restart and return the normal Git success report without publishing a second transaction. The [push log](../DESIGN.md#recover) recognizes a repeated request for one hour.

An inconclusive outcome with no committed receipt still returns HTTP 503 without inventing a per-ref rejection; do not change the request and blindly replay it, because matching current refs alone do not prove which historical transaction committed.

After a confirmed commit or a proven replay, receive invalidates local browse
probes and requests background maintenance. The reply does not wait for a
second repository open or a browse projection. An immediate fetch opens its
own verified view from storage.

### Preserve unborn HEAD behavior

Tag-only initialization keeps the configured default branch unborn. The refs API returns `head: null` and its name in `unborn_head`. Git protocol version 2 preserves that symbolic name while fetching tags.

A later branch publication establishes a resolved default. The server never substitutes a tag as HEAD. Older tagged readers from releases v1.0.1 and v1.1.0 reject a nonempty repository with unborn HEAD, so deploy updated readers and writers together.

### Repeat isolated receive qualification

Use a fresh prefix because this ignored test creates a manifest and does not overwrite one:

```sh
QUALIFICATION_BUCKET=your_test_bucket \
QUALIFICATION_PREFIX=qualification/http-receive-your_run \
TMPDIR="$HOME/Workspace/Github/crab-qualification/scratch" \
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-server-dev" \
  cargo test -p crab-server --locked \
  native_http_push_rustfs -- --ignored --nocapture
```

Create the temporary directory first. Replace the test name with `receive_faults_rustfs` and use another fresh prefix to exercise lost marker replies, rejected marker writes, cancellation boundaries, and GC fence renewal.
