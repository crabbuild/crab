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

- **Regular files** (1 MiB or less) travel inside the commit request and
  become Git blobs.
- **Large files** upload over Xet first. The commit rebuilds each one from
  the uploaded chunks, checks it against the SHA-256 the client names, and
  stores it as a Crab file. A path that already holds a Git LFS file keeps
  LFS. A path that becomes a Crab file gains a literal rule naming it in its
  folder's `.gitattributes`, so Git clients with Crab installed hydrate it.
- A small file shaped like an LFS or Crab pointer uploads as a large file, so
  its bytes never become a pointer by accident.

`create_repo` creates personal or organization repositories through the same
path as the browser; they are private unless the request asks for public.
`create_branch` creates a branch from the default branch or a revision.
Commits go to existing branches, except the first commit of an empty
repository, which creates its default branch. Until that commit the
repository has no revision to read: repository info answers with a null `sha`,
and file reads answer `RevisionNotFound`. A commit with `parent_commit`
fails with `412` when the branch has moved; without one, a commit that loses
a race to another writer is rebuilt on the new head and retried.

### Upload staging

Uploaded xorbs and shards wait under
`.crab/http-server/v1/hugging-face-uploads/<repository UUID>/` in the storage
root until a commit uses them. Shards and their file index stay a day. Xorbs
stay 22 days, because `hf_xet` reuses the xorbs it uploaded in the previous
three weeks without sending them again. A commit that names an expired upload
fails with `400` and asks the client to upload again; clearing the client's
Xet cache (`HF_HOME/xet`) makes it resend every chunk.

## Know what is not served

Crab answers these with `404` or `400`:

- Pull requests: `create_pr=True` and `create_discussion`.
- `CommitOperationCopy`, and uploads from binary IO buffers, which use the
  Git LFS batch API instead of Xet.
- Listing refs or commits (`list_repo_refs`, `list_repo_commits`), tags,
  deleting repositories or branches, and repository settings.
- Discussions, likes, Spaces runtime, inference, and collections.
- Xet global deduplication and version 2 reconstructions; clients fall back
  to version 1 and upload every new chunk.

`.gitignore` files do not filter uploads.
