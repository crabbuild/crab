# Direct object storage

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Create and ship a repository

Start with a directory, a cloud bucket, and credentials that can write to it:

```bash
mkdir my-project
cd my-project

crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
```

`crab configure` selects the storage provider, discovers credentials, initializes Git, installs the filter driver, and detects large files. `crab ship` stages, commits, and pushes in one command.

Use the same flow with Google Cloud Storage or Azure Blob Storage:

```bash
crab configure gs://my-bucket/my-project
crab configure azure://my-container/my-project
```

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

Crab integrates with Git at two boundaries:

1. The filter driver converts files selected by `.gitattributes` into small pointer blobs and stages their content locally.
2. The `git-remote-crab` helper transfers Git objects, refs, and Crab-managed content for `crab://` remotes.

```text
working tree ── clean/smudge filter ── pointer blobs ── Git history
                       │
                       └── deduplicated chunks ── object storage
```

When you push, Crab uploads immutable chunks and reconstruction metadata before it publishes mutable ref state. When you hydrate, Crab verifies the chunks and reconstructs the original bytes.

## Supported storage backends

Crab accepts provider-prefixed URLs during setup, then records a canonical `crab://` Git remote:

| Backend | Configure with | Common credential sources |
| --- | --- | --- |
| Amazon S3 | `crab configure s3://bucket/repository` | AWS shared profiles/SSO, web identity, ECS or EC2 role, access-key environment variables |
| S3-compatible storage | `crab configure crab://bucket/repository --provider s3` | Access-key environment variables and `AWS_ENDPOINT_URL` |
| Google Cloud Storage | `crab configure gs://bucket/repository` | Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS` |
| Azure Blob Storage | `crab configure azure://container/repository` | Workload or managed identity, connection string, account key, Shared Access Signature (SAS) credentials |

Never commit cloud credentials or place secret values in `crab.toml`. Read the [authentication guide](https://crab.build/docs/cli/authentication/configuration) for provider-specific setup.
