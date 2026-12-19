# Direct object storage

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Create and ship a repository

Use a bucket you can write to and a new prefix. This example creates
a local directory and publishes a commit to S3. Replace `my-bucket` first.

```sh
mkdir my-project
cd my-project
printf '# My project\n' > README.md
crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
git remote -v
git log -1 --oneline
```

Look for a `crab://` remote and the commit **Initial commit**.
`crab configure` discovers credentials, initializes Git, installs the filter
and detects large files. `crab ship` stages, commits and pushes.

For Google Cloud Storage or Azure, substitute the matching
[provider URL](#supported-storage-backends) in the configure step.

### Choose tracking rules

Pass explicit tracking rules when you do not want automatic detection:

```bash
crab configure s3://my-bucket/my-project --no-auto-track
crab track '*.safetensors'
crab track 'datasets/**'
crab ship . -m "Track model and dataset files"
```

For separate Git steps, use Crab for large-file staging, then push through Crab's concurrent pipeline:

```bash
crab add .
git commit -m "Add project data"
crab push
```

A normal `git push` also works because Git invokes `git-remote-crab` for a `crab://` remote.

Preview a large operation with `crab ship . --dry-run -m "Preview"`.

## Why use the CLI

- **Own your storage:** Keep repository data in a bucket governed by your organization
- **Keep Git:** Clone, branch, commit, merge, push, fetch, and review with familiar commands
- **Upload changed chunks:** Content-defined chunking and content-addressed deduplication reuse content across file versions
- **Download on demand:** Lazy clones keep pointer files until you hydrate the files your workspace needs
- **Recover disk space:** Dehydrate clean files back to pointers without deleting their remote content
- **Automate with stable output:** Long-running commands support JSON, JSON Lines (JSONL), error codes, progress events, and cancellation

## How the CLI works

For a tracked `model.bin`, the Git commit contains a pointer. The local
staging area holds the bytes until the helper can publish them.

```text
model.bin
  └─ Git filter (.gitattributes)
       ├─ pointer → Git commit
       └─ chunks  → local staging
```

```mermaid
sequenceDiagram
    participant Git
    participant Helper as git-remote-crab
    participant Store as Object storage
    Git->>Helper: Push committed branch
    Helper->>Store: Upload required chunks and metadata
    Store-->>Helper: Confirm stored data
    Helper->>Store: Publish ref update
    Store-->>Helper: Confirm publication
    Helper-->>Git: Report push result
```

A push must leave the remote branch unchanged if required content fails to
upload. To follow the reverse path, see [hydration](workflows.md#lazy-clone).

## Supported storage backends

Crab accepts provider-prefixed URLs during setup, then records a canonical `crab://` Git remote:

| Backend | Configure with | Common credential sources |
| --- | --- | --- |
| Amazon S3 | `crab configure s3://bucket/repository` | AWS shared profiles/SSO, web identity, ECS or EC2 role, access-key environment variables |
| S3-compatible storage | `crab configure crab://bucket/repository --provider s3` | Access-key environment variables and `AWS_ENDPOINT_URL` |
| Google Cloud Storage | `crab configure gs://bucket/repository` | Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS` |
| Azure Blob Storage | `crab configure azure://container/repository` | Workload or managed identity, connection string, account key, Shared Access Signature (SAS) credentials |

Never commit cloud credentials or place secret values in `crab.toml`. Read the [authentication guide](https://crab.build/docs/cli/authentication/configuration) for provider-specific setup.
