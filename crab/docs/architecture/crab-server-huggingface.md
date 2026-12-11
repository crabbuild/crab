# Hugging Face Hub access to crab-server repositories

The official Hugging Face clients (`huggingface_hub`, the `hf` CLI,
`HfFileSystem`, and the `hf_xet` transfer library) can download from and upload
to the repositories a `crab-server` hosts, with an account's personal access
token. This document records the design and the reasons behind each decision.
The operator and client contract is in
[the server reference](../../../crates/crab-server/docs/huggingface.md).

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
expiry. The listener requires the same `auth.state_key_file` on every
replica. The grant expires within five minutes and within the PAT lifetime.
CAS requests and signed chunk URLs recheck repository access and, for a PAT,
the live credential record. Revocation denies subsequent requests on either
replica. Write tokens only stage data, and publication checks the current
credential again.

## Authorization

Hub metadata, token, and publication requests admit through
`app::membership`, with public reads allowed,
exactly as the S3 listener does. A repository the principal cannot read
answers `RepoNotFound`, so the listener reveals no private repository. Writes
need `can_write`. Requests for a repository run on its owner node through the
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

`GET /v1/reconstructions/{file-id}` looks the file up in the repository's
pointer catalog, reads its shard entry, and answers the Hub's reconstruction
terms: the xorbs and chunk ranges that make up the file, with one fetch URL
per range. `/v2/reconstructions` answers `404`, which the client takes as the
signal to use version 1.

A fetch URL is signed for one repository, xorb, and chunk range until it
expires, because the client sends no credentials with it. The fetch endpoint
reads the range from Crab's xorb, verifies every chunk's hash, and frames the
stored compressed bytes as Xet chunk frames. Before answering the
reconstruction, the server takes a read retention lease over the capsule
that names the file, and holds it until the fetch URLs expire, so garbage
collection cannot remove a xorb that a pending fetch needs.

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
- `GET /v1/chunks/...` answers `404`: the server offers no global
  deduplication, so content never crosses repositories through the server.
- `/v1/xorb-grants` and `/v2/shards` answer `404`, which selects the direct
  upload and version 1 shard upload.

Staging lives under `.crab/http-server/v1/hugging-face-uploads/{repository}`
in the storage root, apart from every repository layout, so garbage
collection and capsules never see unverified client content.

`POST /api/{type}s/{owner}/{name}/commit/{revision}` takes the Hub's NDJSON
commit. Regular files become Git blobs. A large file names its SHA-256: the
server reads the newest staged shard that records it, rebuilds the file from
the staged xorbs its segments name into local staging, and checks its size
and SHA-256. The client's shard is never trusted beyond that: only rebuilt,
verified bytes are kept. Then:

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
writing new immutable objects. Abandoned writes can temporarily overcount.
The sweep uses the same lease and reconciles exact provider inventory after
the uncertain-write grace period. Applying the quota to an existing
repository inventories its staged objects first.

The Hub's history cursor signs the repository UUID and pins the starting Git
commit. The shared Git reader traverses all reachable parents in commit-time
priority order. Tags publish using the native receive path and its ref rules.
For a copy that arrives as a size-less Git LFS operation, the listener resolves
and verifies the SHA-256 only in the destination repository's LFS namespace.

## Known gaps

- Pull requests, repository and branch deletion, and settings are not served.
- The stock cross-repository LFS flow needs source Xet metadata and an
  authorized duplication endpoint. Native Xet copies that exceed the
  inline commit limit also need a separate transfer.
- `.gitignore` never filters uploads, and literal `.gitattributes` rules
  accumulate as Crab files are added.
- A reconstruction serves any file in the repository's pointer catalog,
  including files only older commits hold, which a reader can already fetch
  through Git history.

## Phases

1. Hub reads: repository info, revisions, trees, `paths-info`, and `resolve`.
2. Xet downloads: tokens, reconstructions, and verified range fetches.
3. Uploads: repository and branch creation, `preupload`, Xet transfer, and
   the NDJSON commit.
