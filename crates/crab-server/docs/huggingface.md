# Hugging Face Hub clients

Crab can serve catalog repositories to Hugging Face Hub clients:
`huggingface_hub`, the `hf` CLI, `hf_xet`, and the libraries that load models
and datasets through them. Clients point their Hub endpoint at Crab and sign
in with a Crab personal access token.

Downloads and uploads of large files
use the Xet protocol, which moves only the chunks a client lacks. Every
commit publishes natively, so repository grants, rulesets, locks, and archive
state apply as they do to a Git push.

[The design record](../../../crab/docs/architecture/crab-server-huggingface.md)
explains each decision.

```text
hf client → HF_ENDPOINT → Hub listener → repository grants
                               ├─ files and snapshots → verified reads
                               └─ commits → native Git publication
```

## Enable the listener

Add a `[huggingface]` listener. It requires browser sign-in with
`auth.state_key_file`: tokens come from sign-in, and every replica verifies
Xet access tokens with a key derived from the state key.

```toml
[huggingface]
listen = "0.0.0.0:8100"
url = "https://hf.crab.example.com"  # optional
```

- **`listen`** must differ from `listen`, `management_listen`, the `[s3]`
  listener, and any hosted gateway listener.
- **`url`** is the root URL clients use as their endpoint. URLs the listener
  returns, such as Xet CAS URLs, start with it. Without it they follow the
  request's `Host`, which suits direct connections only.
- **Lifecycle:** the listener starts with the server's other listeners,
  stops the server if it fails, and drains on shutdown before Git
  publication closes. An hourly sweep runs with it (see
  [Upload staging](#upload-staging)).

Configure a load balancer to probe `GET /livez` on each Hub listener so it
can remove stopped replicas from upload routing. The probe checks listener
liveness without accessing repository data.

Without `[huggingface]` the server opens no Hub port.

With an explicit `[huggingface].url`, the repository’s **Code** menu offers
Hugging Face CLI and Python download examples for the revision being browsed.
Private downloads use a Crab personal access token supplied through `HF_TOKEN`.

## Find datasets

Plain `list_datasets` includes readable repositories, including empty upload
destinations. Request `expand=["tags", "sha"]` or filter to list resolved
datasets. For example, use `api.list_datasets(language="fr", filter="license:mit")`.
Repeated filters must all match. Supported groups are `language`, `license`,
`format`, `modality`, `size_categories` and `task_categories`. Unsupported
filter groups, expansions and full listings return HTTP 400. Follow the
pagination link even on an empty page during indexing.

## Use the Hub clients

Create a personal access token with the `repo` scope
([Create a personal access token](github-api.md#create-a-personal-access-token)),
then load it into `HF_TOKEN` through your secret manager. Replace the
example endpoint and repository. The upload publishes local files, so
inspect `./checkpoint` first.

```sh
export HF_ENDPOINT=https://hf.crab.example.com
export HF_TOKEN="${HF_TOKEN:?Set HF_TOKEN before running the Hub client}"
hf download acme/model
hf upload acme/model ./checkpoint
```

```python
from huggingface_hub import snapshot_download, upload_folder

snapshot_download("acme/model")
upload_folder(folder_path="checkpoint", repo_id="acme/model")
```

A Hub repository ID `OWNER/NAME` is the catalog repository at that address.
After an interrupted create, the same account can retry its pending
reservation with the same name and visibility. Organization retries recheck
current creation permissions and use the branch from the original
authorization.

A Hub create request can also complete the first commit on an
existing empty repository if the caller can write it. Hub clients
use `main` implicitly. If there is no branch named `main`, that spelling
selects the repository's configured default branch.

The Hub's model, dataset, and Space kinds all name the same repository, so
`hf download acme/data --repo-type dataset` reads `acme/data` too. A token
without the `repo` scope, or no token, reads public repositories only. A
repository the token cannot read answers `RepoNotFound`, as a missing one
does. Revisions are branch names, tags, and full commit IDs.

## Push and stream a dataset

Set `HF_ENDPOINT` and `HF_TOKEN` as above before importing any Hub libraries.
In a Python environment with `datasets`, replace the repository name with
one you can create.

```python
from datasets import Dataset, DatasetDict, load_dataset

repo = "alice/reviews"
revision = DatasetDict({
    "train": Dataset.from_dict({"id": [1, 2]}),
    "test": Dataset.from_dict({"id": [3, 4]}),
}).push_to_hub(repo, private=True).oid

rows = load_dataset(repo, name="default", split="test",
                    revision=revision, streaming=True)
print(next(iter(rows)))
```

Open **Datasets** in the browser and select **test**. The worker prepares
the default branch from the committed README and Parquet shards.
With a configured Hub URL, **Use with… → Hugging Face Datasets** copies
a streaming example pinned to the displayed commit. See
[Data Studio](browser.md#data-studio) for supported layouts and controls.

### Read a prepared dataset

Use the Hub listener as the Viewer base URL. Send the same Bearer token as
for Hub reads. Start with `/splits?dataset=alice/reviews` and pass the
returned `X-Crab-Commit` as `revision` on subsequent requests to keep reads
and Parquet links pinned across branch updates. In `huggingface_hub==2.6.0`,
`HfApi.list_dataset_parquet_files` rejects third-party endpoints before
sending a request. Use the HTTP route directly for Crab.

```python
import os
from urllib.request import Request, urlopen

url = os.environ["HF_ENDPOINT"].rstrip("/") + "/parquet?dataset=alice/reviews"
request = Request(url, headers={"Authorization": "Bearer " + os.environ["HF_TOKEN"]})
with urlopen(request, timeout=30) as response:
    print(response.headers["X-Crab-Commit"], response.read().decode())
```

| Goal | GET endpoints |
| --- | --- |
| Check readiness and available operations | `/splits`, `/is-valid` |
| Inspect schema, sizes and metadata | `/info`, `/size`, `/croissant` |
| Preview or page through a split | `/first-rows`, `/rows` |
| Query a split | `/search`, `/filter`, `/statistics` |
| List downloadable files | `/parquet` |

For a split, add `config=default&split=test` to the dataset query.
Use `/rows` for pagination. The preview can truncate rows and cells to
fit 1,000,000 bytes. Check `/is-valid` first. Columnar splits with more
than 48 files do not support interactive search or filtering.

Version 2 inventories support preview, row pages and partial statistics
after preparation. Rows follow the declared logical schema. Use a smaller
`length` if a window exceeds the interactive budget. Search and filter
count all matches in splits of up to 250,000 rows. A scan shares one
interactive budget across shards (16 groups, 96 column ranges, 32 MiB of
source data). Ordered filters also need the matches to fit 10,000 rows
and the 4 MiB page buffer. An incomplete count returns HTTP 422
`TooBigContentError`. Use Data Studio SQL for larger queries.

For a single prepared index page, `/parquet` can list Git and LFS shards
when every file has a recorded SHA-256 and exactly matches the declared
field mapping, order, types, nullability and Viewer features. Listing reads
at most the root and one page per split. It omits projected inventories,
multi-page indexes and previously prepared shards without that proof.
Use the
[sharded source API](repository-apis.md#browse-sharded-parquet) for physical files.

For Parquet splits, keep column names, order, types and label mappings
consistent across files. If they differ, the Viewer disables row access.
You can still download the original files through `/parquet`.
Native Parquet keeps its file schema. A configuration-level `features`
override disables preparation for those splits. Cast the source files
before uploading or remove the override. For inferred nested and mixed
JSON columns, use `/rows` to read values. Scalar filtering and ordering
on JSON-annotated fields return HTTP 422, including null tests.

Check `pending` and `failed` in listings before treating them as complete.
Use `config` on `/info`, `/size`, `/splits` or `/is-valid` to limit preparation
state reads to that configuration. `/is-valid` also accepts `split`.

### Check the private dataset flow locally

Build the embedded UI, install Playwright Chromium for `packages/ui`, and
put a Python environment with `datasets==5.2.0`, `huggingface_hub==2.6.0`
and `hf_xet==1.8.2` on `PATH`. Run from the repository root.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked stock_dataset_push -- --ignored --nocapture
```

The loopback test pushes a private dataset, inspects both splits in
Chromium, downloads and revokes a JSONL export, and streams the exact
commit back through Python. A second private repository exercises a
conversation timeline, image gallery, zoom, an inline preview, a branch
edit, a pull request preview and a release tag. The test checks that editing a label
preserves the image path, conversation and 64-bit identifier.
A third repository checks all eleven Viewer routes, anonymous download
denial and named class labels across two compressed CSV files.
In another private repository, Chromium publishes two JSONL splits with
the creation wizard and checks both in Data Studio. The stock Python client
streams both splits from the resulting commit.

Run the larger checks separately with the same prerequisites.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked stock_dataset_streams_private_multimodal_shards -- --ignored --nocapture
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked sharded_lfs_ten_tib_logical_inventory -- --ignored --nocapture
```

The first check streams 100,003 records from four private Parquet shards
after the branch advances. Chromium opens the last record and decodes the
referenced image and audio. The second check measures range reads over a
10 TiB logical inventory. Its 16,384 paths share one 640 MiB LFS object.
It does not measure 10 TiB of physical transfer.
Chromium compares the train and test row counts on the pushed dataset.
It combines language, license and format filters, reloads the list view,
checks the typed dataset’s pinned field links
and filters rows by class name. It compares the original mapping with a branch
whose class IDs are reversed. It also checks a large ID in a filtered row
and in the row inspector. The SQL sum must match the values read from
the pinned Parquet download. The test then updates one shard and checks
that the original URL still returns an HTTP range at the original commit.

## Know how files map

| Stored in Git as | Clients see | Download path |
| --- | --- | --- |
| A Git blob | A regular file; its ETag is the blob ID | HTTP |
| A Git LFS pointer | An LFS file; its ETag is the SHA-256 | HTTP |
| A Crab pointer | A Xet file, with its `xetHash` | Xet CAS, or HTTP ranges |

Clients cache by ETag, so an unchanged file is never downloaded twice.
`HfFileSystem` range reads work on every kind.

## Upload files

A commit stores each file by its upload mode:

- **Regular files** travel inside the commit request and become Git blobs.
- **Large files** include files over 1 MiB, paths already stored as Crab or Git
  LFS, pointer-shaped files, and paths selected by committed
  `.gitattributes` filters. Crab reads the root and nested attribute files
  from the requested revision. Dataset uploads also preupload Parquet files
  when an existing repository has no matching tracking rule.
- Xet uploads are rebuilt and checked against the client's SHA-256 before
  they are prepared as native Crab files. An existing Git LFS path stays in
  Git LFS. Newly stored paths receive a literal rule for their storage format.
- The Git LFS batch protocol selects Xet when the upload client offers it,
  including clients that negotiate Xet through the batch endpoint. Otherwise
  it selects basic HTTP upload. The upload URL expires within five minutes and
  grants access to one object and size while the issuing credential remains
  active. The server verifies the LFS object before committing its pointer.
  Buffered uploads and clients with Xet disabled use this HTTP path.

`create_repo` creates a personal or organization repository through native
creation and publishes the default branch with initial large-file attributes
for `*.bin`, `*.parquet`, and `*.safetensors`. Repositories are private unless
the request asks for public visibility.

`create_branch` starts at the default
branch or a selected revision. A commit with `parent_commit` fails with `412`
when the branch has moved. Without it, a commit that loses a race to another
writer is rebuilt on the new head and retried.

Preupload applies the root `.gitignore` from the selected revision. Rules
supplied with the request, including a root `.gitignore` in the same upload,
take precedence.

The client can delete a branch, change repository visibility, and rename or
move a repository. These operations use Crab's native repository policies.
A move to a different owner requires the caller to be able to accept the
transfer in the destination. Organization repository deletion requires the
`delete_repo` token scope as well as the native deletion permission.

`create_pr=True` publishes to a new review branch and opens a native pull
request against the selected base branch. The returned `pr_revision`
resolves the open pull request's branch for reads and subsequent commits.

### Upload staging

Uploaded xorbs and shards wait under
`.crab/http-server/v1/hugging-face-uploads/<repository UUID>/` in the storage
root until a commit uses them. Shards and their file index stay a day. Xorbs
stay 22 days, because `hf_xet` reuses the xorbs it uploaded in the previous
three weeks without sending them again. One replica at a time streams the
listing under a shared sweep lease.

Once a sweep finishes, its receipt skips
surplus scans by other replicas. The sweep logs objects scanned, objects
removed, and bytes removed. A commit that names an expired upload fails with `400` and asks the client to upload again; clearing the client's
Xet cache (`HF_HOME/xet`) makes it resend every chunk.

Each repository can hold up to 1 TiB of staged Xet data and 262,144
staged objects, including shard index entries. Duplicate uploads of existing
content do not consume additional quota. When new staging would exceed a
limit, the listener returns HTTP 413.

Replicas share the accounting record in
object storage. The sweep reclaims expired capacity and reconciles uploads
whose storage result was uncertain. The quota covers Xet staging. Native Git
LFS objects and published repository content use their existing stores.

The Hub reuses published Xet chunks. A directory Cell seals each verified
catalog position after recording its Xet placements. The directory, each of
the 16 data partitions per repository, and each of the 64 shared candidate
partitions have a 5 GB (5,000,000,000-byte) budget per Cell.

The budget covers occupied SQLite pages across all tables and indexes in the Cell.
Chunk locations, xorb descriptors, verified file identities, and copy and
reuse records draw from the same budget in a data partition.

Preupload uses verified file identities to recognize an unchanged native file
by SHA-256. A full Cell skips new placements while previously indexed chunks
and other prefixes remain available. The uploaded shard files and their
temporary SHA-256 index stay in object storage under the separate staging quota.

A replacement owner can use the durable index as soon as it retains the
matching catalog position. The Hub checks the destination repository first.

On a miss it can offer chunks from an indexed repository in the same content
store if the uploading credential can read that repository. At commit, Crab
rechecks access to any source and verifies the bytes. An unavailable or
unindexed chunk uses the normal Xet upload path.

## Inspect history, tag revisions, and copy files

Use `list_repo_refs` and `list_repo_commits` for branches, tags and
commit history. Commit listing follows every parent in commit-time priority
order and paginates from the starting commit. `create_tag` and `delete_tag`
publish native Git ref edits, so repository write rules still apply. Supplying
`tag_message` creates an annotated tag.

`CommitOperationCopy` sends regular file bytes in the commit. It can also
copy a native Xet file with a verified Hub identity using only its SHA-256
and Xet hash. Both repositories must share a content store. The caller
needs source read access and destination
write access.

The server records the copy for the issuing credential and
checks source access again at commit. Native publication verifies the
existing objects and publishes the destination pointer. Crab rebuilds the
selected file when the source shard includes data from another file.

A same-repository Git LFS copy reuses its verified local LFS object.
Classic Git LFS objects lack the Xet identity required by the pinned
client for cross-repository copies.

Convert the selected files with
`crab lfs convert --from lfs --to xet <pattern>`, review the staged changes,
and publish the conversion as a new revision before copying from it. The
converter checks the source LFS SHA-256 before it stages native content.

For native files published outside the Hub, an authenticated `paths-info`
request can fill missing identities from the authorized, pinned revision.
Crab streams and verifies the content, computes its SHA-256, and saves
the identity to Cellar. A single request can backfill up to 8 GiB in 60 seconds.
Files outside the budget still use the inline copy path and its body limit.

## Know what is not served

Crab answers these with `404` or `400`:

- Discussion API operations such as `create_discussion`, and Hub revisions
  for fork pull requests and closed pull requests.
- Personal repository deletion and gated repository settings.
- Discussions, likes, Spaces runtime, inference, and collections.

## Capacity and diagnoses

Hub writes reserve memory before reading their request bodies. The budget
is a third of effective process memory, capped at 4 GiB. A request that
exceeds the node's available per-request limit receives HTTP 413.

A busy node returns HTTP 503 and `Retry-After`. So does a repository with a
[full Actions queue](checks.md#trusted-branch-pushes). Commits hold their reservation and
staging through publication, including after the client disconnects.
Package registry uploads reserve from the same budget and are refused the
same way.

Xet reads stream verified frame ranges. The v2 reconstruction response groups
disjoint ranges from one xorb and supports single-range and multipart fetches.
The v1 response serves older clients. Batch reconstruction accepts the v1
JSON POST and the released clients' GET with repeated file IDs. Files in one
batch share a single catalog capture and signed fetch table.

Upload reconstruction limits each decode batch. An Xet grant and its signed chunk URLs recheck the PAT and repository
access on each new request. Anonymous grants require the repository to
remain public. Revocation rejects new requests using existing grants.
Requests already admitted can finish with data they already read.

The Hub returns `X-Request-Id` and carries it through peer forwarding.
Debug logs record the operation, response status, elapsed time, and commit
rebuild and preparation times. They omit the request path and signed query.
The Xet reconstruction event also records logical bytes, object-store
requests, listings, and bytes read from staged objects and reconstructed
xorbs.

Compare requests and bytes per logical GiB across workloads. The
event excludes catalog operations and native publication.
When the embedded Cellar stops unexpectedly, the process error includes
its recorded outcome, such as the fence reason or a component failure.
The management metrics `crab_server_hub_write_memory_capacity_bytes`
and `crab_server_hub_write_memory_reserved_bytes` show the node budget and
the portion currently reserved.

## Run the client qualification

The ignored process test runs two `crab-server` binaries behind Caddy with
one public TLS origin and a shared, isolated RustFS bucket. Use the existing Cellar process
fixture variables `CRAB_HTTP_CELL_TEST_BINARY`, `CRAB_HTTP_CELL_TEST_BUCKET`,
`CRAB_HTTP_CELL_TEST_PREFIX`, and `AWS_ENDPOINT_URL_S3`, and put Caddy on
`PATH`.

Set `CRAB_HF_LEGACY_PYTHON` to Python with
`huggingface_hub==1.19.0` and `hf_xet==1.8.2`. Set `CRAB_HF_PYTHON` to
Python with `huggingface_hub==2.6.0`, `hf_xet==1.8.2`, `datasets==5.2.0`,
`transformers==5.27.0`, and `torch==2.15.0`. Use Linux for these clients so
`hf_xet` picks up the isolated fixture CA from `SSL_CERT_FILE`.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  server::peer_e2e_tests::huggingface::rustfs_hub_clients_operate_through_https_and_repository_handoff \
  -- --ignored --exact --nocapture
```

Use `CRAB_HF_TEST_LARGE=warm` for the steady-state baseline and
`CRAB_HF_TEST_LARGE=1` for a separate run with owner failure. Both modes
transfer a 2 GiB+ safetensors checkpoint and a 2 GiB+ Parquet dataset
concurrently. In the failure run, the test stops the replica that
initialized both repositories once both uploads have stored Xet data and
the owner is processing Hub writes.

The fixture retries interrupted
uploads with their original Xet cache and verifies both files through the
surviving replica. The test checks the
downloaded SHA-256 and file format of each artifact and reports elapsed time,
peak RSS, peak reserved Hub write memory, and the surviving node's ownership
confirmation.

Four concurrent authenticated dedup clients report probes per
second, hit latency percentiles, and return statuses for each upload, commit,
and download interval. The failure run also reports the first successful
probe after the stop and counts unavailable metrics samples.

A local two-replica RustFS run of the Cellar index qualified same-repository
reuse over HTTPS with a 16 MiB seed and a revised file. The run preceded the
cross-repository candidate index and used no concurrent multi-GiB transfers.

| Probe target | First successful probe | p50 | p95 | Warm samples |
| --- | ---: | ---: | ---: | ---: |
| Original owner | 1.05 s | 15.24 ms | 16.42 ms | 32 |
| Replacement after graceful handoff | 212 ms | 13.61 ms | 15.21 ms | 32 |

A fresh uploader staged 1,073,486 bytes for the revised file after handoff.
The seed staged 16,788,514 bytes, giving a 93.6% reduction. This run measured
handoff latency and upload savings. Sustained throughput and p99 under
concurrent transfers require the separate large-transfer runs below.

A separate stock-client run with `huggingface_hub==2.6.0` and
`hf_xet==1.8.2` transferred a revised file between two private repositories
the uploading credential could access. The destination started with a fresh
client cache. It staged 1,073,675 bytes against a source upload of 16,788,829
bytes, a 93.6% reduction, and the downloaded bytes matched the revised file.

The same test verified that a destination writer could not discover chunks
from a private source they could not read. A second stock-client test
verified native copy, including repacking a file from a shard shared with
another file. Its downloads used 11 v2 reconstruction requests and 11
chunk fetches. These were single-listener client tests.

The Cellar warm load run transferred and verified both 2 GiB+ artifacts
through the local two-replica HTTPS fixture. Four workers measured these
intervals while both artifacts were in the same phase.

| Concurrent phase | Interval | Probes/s | Hit p99 | Probes | Misses | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Upload | 321.0 s | 126.3 | 128.33 ms | 40,556 | 0 | 0 |
| Rebuild | 751.0 s | 128.1 | 96.34 ms | 96,234 | 0 | 0 |
| Download | 66.0 s | 123.0 | 123.24 ms | 8,121 | 6 | 0 |

Both downloads passed SHA-256 and file-format verification. The workload
took 25 min 21 s. The owner's sampled peak RSS was 1.35 GiB. These results
describe the local RustFS fixture with an active owner throughout the workload.

In the Cellar abrupt-stop rerun, the fixture killed the first replica
after both uploads reached durable staging. The first successful probe
after SIGKILL arrived in 13.1 seconds. The four probe workers recorded
the following intervals through the same public HTTPS ingress. The upload
interval includes owner recovery.

| Concurrent phase on replacement | Interval | Probes/s | Hit p99 | Probes | Misses | Errors |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Upload | 317.3 s | 12.4 | 1.58 s | 3,947 | 0 | 87 |
| Rebuild | 811.8 s | 13.5 | 1.39 s | 10,969 | 0 | 0 |
| Download | 48.7 s | 13.9 | 1.02 s | 677 | 0 | 0 |

Both downloads passed SHA-256 and file-format verification. The workload
took 26 min 27 s. The replacement's sampled peak RSS was 2.21 GiB, and
all 8,144 post-stop ownership samples were confirmed. The measurements
include TLS, owner routing, and ingress retries. The fixture kept the
stopped replica in the ingress upstream list during the workload.

In the first Cellar abrupt-stop attempt, both uploads resumed on the
replacement. During commit reconstruction the replacement lost its node
lease and fenced itself. RustFS logged metadata writes taking about 11
seconds during the same interval. The clients exhausted their retries,
ending that run before download verification and sustained replacement
measurements.

Run the Architecture Gates workflow with `hub_large` enabled for both the
warm and abrupt-stop runs under a 4 GiB Linux cgroup limit per server.
The workflow saves the stock-client and HTTPS results as separate logs
alongside its native process evidence.

The large modes also exercise parallel `hf upload` folders with 256 small
files and an Xet payload. Both runs resume from durable Xet staging before
the first payload commit. One retains its preupload cache and the other
starts with an empty cache. The client verifies the payload digest and
checks that repeating the upload leaves the head unchanged.

Use the deployed storage configuration to establish release evidence. To
test against an S3-compatible service, set `AWS_ENDPOINT_URL_S3` to its
HTTPS endpoint and supply the existing bucket and prefix settings for an
isolated writable namespace. The fixture creates a new child prefix for
each run and uses the configured provider credential chain.

The initial fixture targets are at least 100 warm probes/s and at most 250 ms
warm p99, a first successful probe within 30 seconds of owner loss, and
recovered probe throughput of at least 70% of the warm run with p99 below
500 ms.

The resumption target is zero additional Xet payload bytes for an
unchanged, fully committed folder. Report retransmitted bytes separately
for uploads interrupted before commit. These are targets to verify, not
throughput claims for a production backend.
