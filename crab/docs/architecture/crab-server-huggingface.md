# Hugging Face Hub access to crab-server repositories

The official Hugging Face clients (`huggingface_hub`, the `hf` CLI,
`HfFileSystem`, and the `hf_xet` transfer library) can download from and upload
to the repositories a `crab-server` hosts, with an account's personal access
token. This document records the design and the reasons behind each decision.
The operator and client contract is in
[the server reference](../../../crates/crab-server/docs/huggingface.md).

```text
Hub client → optional listener → check repository access
  ├─ Download → resolve revision → fetch missing chunks
  └─ Upload   → stage content    → apply Git publication policy
```

## Goals and non-goals

Goals:

- An unchanged client pointed at the listener with `HF_ENDPOINT` and a Crab
  personal access token in `HF_TOKEN` downloads files and snapshots, lists
  trees, and uploads files and folders.
- Crab files travel over the Xet protocol in both directions, chunk for chunk:
  downloads read Crab's stored xorbs, and uploaded xorbs become Crab xorbs with
  the same hashes, so the client's deduplication carries across uploads.
- Every write is an ordinary crab-server publication, as for S3 and Git.
- Every byte a client receives is verified first, as on every Crab read path.

Non-goals: Spaces runtime, model cards and metadata validation, discussions,
pull requests, gated repositories, collections, inference, search, likes, and
download counters. Requests outside the supported subset answer `404` or `400`
with the Hub's error headers.

## Namespace

A dedicated `[huggingface]` listener serves the Hub routes at the root, as the
Hub does, so client URLs need no prefix and the Hub's `/api/datasets/...` and
`/{owner}/{name}/resolve/...` routes never collide with the native API. The
repository `owner/name` is the Hub repository id. Models, datasets, and spaces
all name the same repository: Crab has one repository kind, and clients pick
the type only for URLs.

Revisions are branches, tags, and full commit ids, resolved as Git resolves
them. Responses report the resolved commit as the Hub's `sha` and
`X-Repo-Commit`, so the client caches by commit.

## Identity

The listener reads the `Authorization` header only. `Bearer` carries a Crab
personal access token, the credential the GitHub API surface already accepts;
no header is the anonymous principal, which reads public repositories. Cookies
never authenticate, so the surface needs no CSRF token. An invalid token
answers `401`, which the client reports as invalid credentials.

Xet transfers authenticate with a short-lived access token that the Hub
endpoint `xet-{read,write}-token` mints for one repository and scope. It is a
BLAKE3 keyed MAC, under a key derived from the shared state key, over the
repository UUID, the issuing PAT identity or anonymous marker, scope, and
expiry.

The listener requires the same `auth.state_key_file` on every
replica. The grant expires within five minutes and within the PAT lifetime.
CAS requests and signed chunk URLs recheck repository access and, for a PAT,
the live credential record. Revocation denies subsequent requests on either
replica. Write tokens only stage data, and publication checks the current
credential again.

## Authorization

Hub metadata, token, and publication requests admit through
`app::membership`, with public reads allowed,
exactly as the S3 listener does. A repository the principal cannot read
answers `RepoNotFound`, so the listener reveals no private repository.

Writes need `can_write`. Requests for a repository run on its owner node through the
peer dispatch, with their own `Surface`, so ownership, rulesets, and
publication run where they do for every other surface.

## Reads

Tree listings and `paths-info` report each file's Git blob id and logical
size. A Git LFS file also reports its SHA-256 as the Hub's `lfs` record. A
Crab file reports its BLAKE3 file hash as `xetHash`: the client treats the
Xet file id as opaque, so Crab's own identity serves without a second index.

`resolve` serves a file. Ordinary blobs answer with their bytes; Git LFS and
Crab files stream through `artifact_content::stored_content`, the native
download path, with its admission, retention, and verification. For a Crab
file the response also names the Xet file id and the token endpoint, so a
client with `hf_xet` downloads through Xet instead.

### Xet downloads

The token endpoint returns a CAS URL per repository,
`{listener}/xet/{repository-uuid}`. The client keys its local Xet caches by
CAS URL, so caches never mix repositories.

`GET /v2/reconstructions/{file-id}` looks the file up in the repository's
pointer catalog and reads the file recipe from its shard. The response lists
the xorbs and chunk ranges that reconstruct the requested file range.

It groups disjoint ranges from one xorb in a signed URL. The URL accepts the full
group as a multipart byte-range request or one advertised range as a
single-range request. Older clients use `/v1/reconstructions/{file-id}`,
which supplies one URL per contiguous range.

`POST /v1/reconstructions` handles full-file batches from one captured
catalog and returns one signed fetch table for the requested files.
Released clients can send repeated `file_id` parameters in a GET, which
returns the subset present in the repository.

A fetch URL is signed for the repository, xorb, and advertised ranges until it
expires. The fetch endpoint rechecks the originating credential, verifies
every chunk's hash, and streams Xet frames. Before responding, the server
takes a read retention lease over the capsule that names the file. The lease
protects the xorb from garbage collection until the fetch URLs expire.

## Writes

The native repository creation path seeds a default branch containing Hub
large-file attributes. `preupload` reads committed attributes with Git
precedence and checks size, pointer shape, and the current stored format.

Track rules apply even to small model and Parquet artifacts, which lets
clients preupload them before discarding local staging. Older clients
negotiate Xet over Git LFS batch. Basic HTTP uploads share native LFS
admission, staging and verification. Xet uploads use the CAS routes:

- `POST /v1/xorbs/default/{hash}` receives a xorb as Xet chunk frames. The
  server decodes every chunk, checks that the chunk hashes produce the xorb's
  name, rewrites the frames as a Crab xorb that keeps the compressed bytes
  as sent, and stages it. The xorb hash is the same in both formats.
- `POST /v1/shards` stages the client's shard, which arrives without its
  lookup tables and footer, and indexes each file entry that carries a
  SHA-256 as an empty object, `files/{sha256}/{shard-hash}`.
  Staged objects are immutable and created only if absent, so concurrent
  uploads never overwrite each other's records.
- `GET /v1/chunks/{prefix}/{hash}` uses the upload grant and the addressed
  repository's durable Cellar index. A hit returns a short-lived keyed Xet
  shard with chunk placements from one committed xorb. A miss returns `404`
  and the client uploads its new xorb. Reuse is scoped to the repository.
- `/v1/xorb-grants` and `/v2/shards` answer `404`, which selects the direct
  upload and version 1 shard upload.

Staging lives under `.crab/http-server/v1/hugging-face-uploads/{repository}`
in the storage root, apart from every repository layout, so garbage
collection and capsules never see unverified client content.

`POST /api/{type}s/{owner}/{name}/commit/{revision}` takes the Hub's NDJSON
commit. Regular files become Git blobs. A large file names its SHA-256: the
server reads the newest staged shard that records it, rebuilds the file from
the xorbs its segments name into local staging, and checks its size and
SHA-256.

It tries upload staging first, then resolves reused xorbs against that
repository's captured committed catalog and verifies their encoded bytes. The
client's shard is never trusted beyond that: only rebuilt, verified bytes are
kept. Then:

- At a path that holds a Git LFS file, the file stays LFS: its bytes go to the
  repository's LFS store before the pointer publishes.
- Otherwise it becomes a Crab file through `prepare_native_content`, the
  preparation the S3 listener uses, so chunks, xorbs, shards, and pointer are
  Crab's own. One preparation covers exactly the commit's Crab files, and
  `receive::publish_objects` attaches its artifacts to the capsule. A path
  that did not hold a Crab file gains a literal `.gitattributes` rule, as S3
  writes do.
- A basic HTTP upload publishes a native LFS pointer after verification.
- The commit builder compares the Git tree produced from server-prepared
  pointers with its parent to detect an unchanged commit.

Adopting the client's xorbs and shard as published content would cost less
CPU, but it would publish a recipe the server never verified and a second
xorb lineage beside Crab's chunker. Rebuilding keeps one canonical write path
and the rule that a reconstruction is byte-identical or fails. Its cost is
server CPU and local disk of about three times the commit's large files.

A commit without `parentCommit` that loses a race to another writer is
rebuilt on the new head and retried; with `parentCommit` a moved branch
answers `412`. Branch creation and the commit share publication's rules,
locks, and archive checks.

### Staging lifetime

`hf_xet` caches the shards it uploads for three weeks and references their
xorbs from later uploads without sending them again, so staged xorbs stay
22 days. Every upload session sends a shard with all its file entries, even
when every chunk deduplicates, so shards and the SHA-256 index stay one day.

The sweep streams the provider listing under a renewable lease for the
storage root. A durable completion timestamp lets all replicas share one
roughly hourly scan. A stopped replica leaves the scan eligible for retry.
A commit that names a file whose xorbs expired answers `400` and asks for
a fresh upload.

Each repository UUID has a quota record in staging. A renewable lease
serializes reservation and object writes for that repository. Its 20-second
duration allows a replacement replica to recover after a writer stops. The
listener uses a conditional write to reserve bytes and object count before
writing new immutable objects.

Abandoned writes can temporarily overcount.
The sweep uses the same lease and reconciles exact provider inventory after
the uncertain-write grace period. Applying the quota to an existing
repository inventories its staged objects first.

The Hub's history cursor signs the repository UUID and pins the starting Git
commit. The shared Git reader traverses all reachable parents in commit-time
priority order. Tags publish using the native receive path and its ref rules.
The stock client describes a native copy by its Xet hash and verified
SHA-256.

Cross-repository duplication stages intent in the destination
hash-prefix Cell keyed by the issuing credential and SHA-256. The commit
rechecks source read access and both ownership epochs, then retains the
source catalog while it submits the selected file closure to native
publication. The publisher verifies the shared objects before exposing
the destination pointer.

Shared shard reuse requires the selected file's
recipe to cover every chunk in that shard's xorb closure. For other
shards, Crab repacks the selected bytes into destination artifacts so
the dedup index cannot offer sibling-file data. Copy grants expire after
one day and share the Cell's index quota.

## Deduplication index placement

The Hub routes authorization and publication through the Repository Cell owner.
The placement projection uses a separate directory Cell and up to sixteen
data Cells per repository.

The first four bits of a chunk or xorb hash select
its data Cell. The writer activates each prefix on demand. The high prefix
bits keep Xet's eligibility rule for the low bits from clustering probes in
a single Cell.

A projection records its capsule root and visible logical catalog members.
If a publication extends that position under the same root, the projection
adds only the xorbs named by the new logical members. A changed root or
incompatible member set starts a new epoch.

The publisher seals the position
in the directory Cell after storing its chunk placements and xorb descriptors.
Each batch remains invisible to older projections through its first-publication
revision. Starting an incompatible epoch fences off rows from any abandoned
build. This ordering keeps both interrupted and concurrent builds safe.

Each Xet index Cell has one 5 GB (5,000,000,000-byte) quota for occupied
SQLite pages, including secondary indexes and command receipts. Repository
data Cells share that quota across chunk locations, xorb descriptors,
verified file identities, and copy and reuse records. There is no fixed
chunk-row ceiling. The native transaction rolls back a write that would
exceed the quota.

During projection, a quota rejection leaves the affected
placements unindexed. Existing rows and other prefixes still serve hits.
The writer acknowledges each xorb descriptor before publishing any chunk
placements that reference it. Node disk capacity also has to cover the
SQLite files, WALs, LTX logs, and restore space for all resident Cells.

The payloads, shard files, and authoritative catalog stay in object storage.
The temporary SHA-256 index for staged shards uses the separate Xet staging
quota. A lookup uses the retained catalog position and routes the chunk and
descriptor lookups to their owning Cells.

A cold Repository Cell owner opens a native catalog capture and checks the
directory. If the position is already published, it loads the relevant Cells
through Cellar without rebuilding the index. The server waits up to two
seconds for a new catalog projection before reporting a miss. The stock
client can upload on a miss.

After publishing a Hub commit, the server records each native file's SHA-256
and size under its native file hash. The SHA-256 came from rebuilding and
verifying the uploaded bytes. Preupload uses the identity only when the
current file's native pointer matches. Files published outside this path
continue to upload when indexed verification is unavailable.

A SQLite sizing probe on the data schema measured 187 bytes per unique
chunk across both tables at 262,144 and 1,048,576 placements. With 64 KiB
chunks and 128 chunks per xorb, one TiB of unique content needs about 3.1 GB
of index space.

Evenly distributed, sixteen Cells have an aggregate 80 GB
quota, equivalent to about 25 TiB of unique content in this sample. Actual
capacity is set by the first prefix to fill. This extrapolation excludes
file identities, Cellar receipts, replication logs, and snapshots.

A full-budget SQLite probe bulk-loaded synthetic chunk keys and realistic
xorb descriptor records into the same schema. SQLite reopened with
26,869,760 placements and 209,920 descriptors in 4,997,496,832 occupied
bytes, or 186 bytes per placement.

Rolling back the next batch restored
that exact size. At 64 KiB per chunk the sample represents 1.60 TiB of
unique content per prefix. The probe used SQLite directly. The native
Cellar quota test verifies transaction behavior using a reduced budget.

The current layout fixes the prefix depth at four bits. A future split of an
individual busy prefix requires a versioned routing map and a replay
watermark. The children must catch up before the new routing map becomes
visible. Size these splits by occupied bytes, probe saturation, and cold
recovery time. Keep disk headroom for both generations during migration.

On a local miss, the endpoint can consult up to 64 shared candidate Cells
partitioned by the first six hash bits. Each has its own 5 GB budget. These
Cells record chunk hashes and candidate repository UUIDs.

The endpoint checks
source read access and the common content store before using a source's
published placement. It saves the offer in the destination Cell under the
uploading credential. At commit, Crab checks both repository ownership epochs
and source read access again.

It verifies the reconstructed file by SHA-256
before publishing the destination artifacts. Candidate indexing runs in the
background after a repository projection publishes. The directory Cell
records a separate candidate checkpoint after all shared prefixes acknowledge
their batches. After an interrupted build, the next source refresh replays
the missing catalog members.

Estimate lookup traffic from the uploader's file starts and eligible chunk
hashes. At 64 KiB per chunk, about 16 chunks per GiB meet the hash eligibility
rule. Client cache hits and query spacing reduce actual probes.

## Known gaps

- The Hub serves open same-repository pull request revisions. It does not
  serve the discussion API, fork pull revisions, personal repository
  deletion, or gated access requests.
- Classic Git LFS objects require conversion before stock cross-repository
  copy. Authenticated paths-info backfills older native file identities
  within its per-request byte and time budgets.
- Cross-repository reuse depends on the source appearing in the shared
  candidate projection. Existing repositories enter that projection when
  their Hub index builds. A repository that stays idle after an interruption
  can wait for its next Hub index refresh before becoming a candidate.
- Literal `.gitattributes` rules accumulate as Crab files are added.
- A reconstruction serves any file in the repository's pointer catalog,
  including files only older commits hold, which a reader can already fetch
  through Git history.

## Phases

1. Hub reads: repository info, revisions, trees, `paths-info`, and `resolve`.
2. Xet downloads: tokens, reconstructions, and verified range fetches.
3. Uploads: repository and branch creation, `preupload`, Xet transfer, and
   the NDJSON commit.
