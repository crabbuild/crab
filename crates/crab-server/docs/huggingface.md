# Hugging Face Hub clients

Crab can serve catalog repositories to Hugging Face Hub clients:
`huggingface_hub`, the `hf` CLI, `hf_xet`, and the libraries that load models
and datasets through them. Clients point their Hub endpoint at Crab and sign
in with a Crab personal access token. Downloads and uploads of large files
use the Xet protocol, which moves only the chunks a client lacks. Every
commit publishes natively, so repository grants, rulesets, locks, and archive
state apply as they do to a Git push.

[The design record](../../../crab/docs/architecture/crab-server-huggingface.md)
explains each decision.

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

Without `[huggingface]` the server opens no Hub port.

## Use the Hub clients

Create a personal access token with the `repo` scope
([Create a personal access token](github-api.md#create-a-personal-access-token)),
then point the client at the listener:

```sh
export HF_ENDPOINT=https://hf.crab.example.com
export HF_TOKEN=<personal access token>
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
authorization. A Hub create request can also complete the first commit on an
existing empty repository if the caller can write it. Hub clients
use `main` implicitly. If there is no branch named `main`, that spelling
selects the repository's configured default branch.

The Hub's model, dataset, and Space kinds all name the same repository, so
`hf download acme/data --repo-type dataset` reads `acme/data` too. A token
without the `repo` scope, or no token, reads public repositories only. A
repository the token cannot read answers `RepoNotFound`, as a missing one
does. Revisions are branch names, tags, and full commit IDs.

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
the request asks for public visibility. `create_branch` starts at the default
branch or a selected revision. A commit with `parent_commit` fails with `412`
when the branch has moved. Without it, a commit that loses a race to another
writer is rebuilt on the new head and retried.

### Upload staging

Uploaded xorbs and shards wait under
`.crab/http-server/v1/hugging-face-uploads/<repository UUID>/` in the storage
root until a commit uses them. Shards and their file index stay a day. Xorbs
stay 22 days, because `hf_xet` reuses the xorbs it uploaded in the previous
three weeks without sending them again. One replica at a time streams the
listing under a shared sweep lease. Once a sweep finishes, its receipt skips
surplus scans by other replicas. The sweep logs objects scanned, objects
removed, and bytes removed. A commit that names an expired upload fails with `400` and asks the client to upload again; clearing the client's
Xet cache (`HF_HOME/xet`) makes it resend every chunk.

Each repository can hold up to 1 TiB of staged Xet data and 262,144
staged objects, including shard index entries. Duplicate uploads of existing
content do not consume additional quota. When new staging would exceed a
limit, the listener returns HTTP 413. Replicas share the accounting record in
object storage. The sweep reclaims expired capacity and reconciles uploads
whose storage result was uncertain. The quota covers Xet staging. Native Git
LFS objects and published repository content use their existing stores.

## Inspect history, tag revisions, and copy files

Use `list_repo_refs` and `list_repo_commits` for branches, tags and
commit history. Commit listing follows every parent in commit-time priority
order and paginates from the starting commit. `create_tag` and `delete_tag`
publish native Git ref edits, so repository write rules still apply. Supplying
`tag_message` creates an annotated tag.

`CommitOperationCopy` can copy regular files and Git LFS objects already
verified in the destination repository. The pinned client sends regular
file bytes in the commit. Native Xet files also use this inline copy path
and its commit-body size limit. A same-repository Git LFS copy sends only
the SHA-256 and reuses the verified object. For cross-repository LFS copies,
the pinned client requires Xet metadata and a separate duplication API.
That path is currently unavailable.

## Know what is not served

Crab answers these with `404` or `400`:

- Pull requests: `create_pr=True` and `create_discussion`.
- Deleting repositories or branches and repository settings.
- Discussions, likes, Spaces runtime, inference, and collections.
- Xet global deduplication and version 2 reconstructions; clients fall back
  to version 1 and upload every new chunk.

`.gitignore` files do not filter uploads.

## Capacity and diagnoses

Hub writes reserve memory before reading their request bodies. The budget
is a third of effective process memory, capped at 4 GiB. A request that
exceeds the node's available per-request limit receives HTTP 413. A busy
node returns HTTP 503 and `Retry-After`. Commits hold their reservation and
staging through publication, including after the client disconnects.

Xet reads stream verified frame ranges, and rebuilding limits each decode
batch. An Xet grant and its signed chunk URLs recheck the PAT and repository
access on each new request. Anonymous grants require the repository to
remain public. Revocation rejects new requests using existing grants.
Requests already admitted can finish with data they already read.

The Hub returns `X-Request-Id` and carries it through peer forwarding.
Debug logs record the operation, response status, elapsed time, and commit
rebuild and preparation times. They omit the request path and signed query.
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
`PATH`. Set `CRAB_HF_LEGACY_PYTHON` to Python with
`huggingface_hub==1.19.0` and `hf_xet==1.8.2`. Set `CRAB_HF_PYTHON` to
Python with `huggingface_hub==2.6.0`, `hf_xet==1.8.2`, `datasets==5.2.0`,
`transformers==5.27.0`, and `torch==2.15.0`. Use Linux for these clients so
`hf_xet` picks up the isolated fixture CA from `SSL_CERT_FILE`.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  server::peer_e2e_tests::huggingface::rustfs_hub_clients_operate_through_https_and_repository_handoff \
  -- --ignored --exact --nocapture
```

Set `CRAB_HF_TEST_LARGE=1` to transfer a 2 GiB+ safetensors checkpoint and a
2 GiB+ Parquet dataset concurrently. The test stops the replica that
initialized both repositories once both uploads have stored Xet data and
the owner is processing Hub writes. The fixture retries interrupted
uploads with their original Xet cache and verifies both files through the
surviving replica. The test checks the
downloaded SHA-256 and file format of each artifact and reports elapsed time,
peak RSS, peak reserved Hub write memory, and the surviving node's ownership
confirmation.

Run the Architecture Gates workflow with `hub_large` enabled to repeat the
test under a 4 GiB Linux cgroup limit for each server process. Keep enough
scratch and object storage for both transfers and native preparation.
