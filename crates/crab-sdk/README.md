# Crab SDK for Rust

[![Rust SDK](https://github.com/crabbuild/crab/actions/workflows/sdk.yml/badge.svg)](https://github.com/crabbuild/crab/actions/workflows/sdk.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.97-blue)](https://github.com/crabbuild/crab/blob/main/Cargo.toml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](../../LICENSE)

`crab-sdk` is the asynchronous Rust client for Crab. One `Client` opens
repositories in object storage and local Git worktrees.

```text
Client → open repository → capture main at commit A
                             ├─ read_blob → raw Git bytes
                             └─ open_file → file content (files feature)

If main moves to B, the snapshot still reads A.
Refresh the remote and take a new snapshot to see B.
```

> [!IMPORTANT]
> `crab-sdk` is not published on crates.io yet. Depend on a pinned Git revision
> until the first registry release.
>
> CI continuously qualifies direct and local workflows against isolated
> S3-compatible RustFS storage. GCS, Azure, and managed-service APIs remain
> preview until their mandatory credentialed qualification environments run.

## Installation

Add the SDK and a Tokio runtime to your `Cargo.toml`. Replace `<COMMIT>` with an
audited commit SHA.

```toml
[dependencies]
crab-sdk = { git = "https://github.com/crabbuild/crab", rev = "<COMMIT>", default-features = false, features = ["remote"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Use Rust 1.97 or later. Start with the [remote read](#remote-repositories)
example. Supply your bucket, prefix and AWS credentials. The example
prints the commit ID for `main` and closes the client.

| Goal | Example | Feature |
| --- | --- | --- |
| Inspect a Git blob | [Read a snapshot](examples/remote_read.rs) | `remote` for raw reads |
| Read the contents behind a pointer | [Stream a file](examples/remote_read.rs) | `files` |
| Publish an edit | [Update a ref](examples/remote_edit.rs) | `files` and `publish` |
| Work with a checkout | [Resolve a conflict](examples/resolve_conflict.rs) | `local` |

Task-specific APIs live in `remote`, `results`, `local`, `managed`, `storage`
and `operation`.

## Feature flags

The crate has no default features. Enable the smallest set required by your
application.

| Feature | API | Implies |
| --- | --- | --- |
| `remote` | Client construction, remote repositories, refs, snapshots, and raw Git reads | — |
| `results` | Captured workflow results, comparisons, immutable reports, and verified attachment reads | `remote` |
| `files` | Verified file streams, ranges, and caching for Git, Crab/Xet, and Git LFS | `remote` |
| `publish` | Remote initialization, commit creation, atomic ref updates, and recovery | `remote` |
| `local` | Local clone, fetch, edit, integration, hydration, and push workflows | `publish`, `files` |
| `service` | Managed repository resolution, lifecycle administration, and direct CDN bindings | `remote` |

Existing Cargo dependencies must replace `content` with `files`, `write` with
`publish`, and `managed` with `service`. The old feature names are removed.
Rust API paths such as `remote::write` and `managed` retain their names.

Typical dependency configurations are:

```toml
# Remote metadata and raw Git objects
crab-sdk = { git = "https://github.com/crabbuild/crab", rev = "<COMMIT>", default-features = false, features = ["remote"] }

# Captured workflow results and immutable reports
crab-sdk = { git = "https://github.com/crabbuild/crab", rev = "<COMMIT>", default-features = false, features = ["results"] }

# Remote logical content and writes
crab-sdk = { git = "https://github.com/crabbuild/crab", rev = "<COMMIT>", default-features = false, features = ["files", "publish"] }

# Local and managed workflows
crab-sdk = { git = "https://github.com/crabbuild/crab", rev = "<COMMIT>", default-features = false, features = ["local", "service"] }
```

## Repository protocol

The SDK targets native crab-v2 capsule repositories. A verified `v2/root`
is the sole repository authority. Legacy v1 manifests are never used as an
alternate authority, including when native metadata is corrupt.

V1-only
repositories require an explicit migration outside normal SDK opening; SDK
initialization creates or adopts a native capsule root without converting an
existing prefix. Matching native browse indexes accelerate reads when available;
opening never repairs them or ignores corruption in a current descriptor.

### Identify the recovery token version

New remote recovery tokens use version 7; local push tokens use version 4.
Version 7 binds every prepared native Git blob OID and exact representation
length, separately from its payload hash/size/shard recipe. Alternative pointer
encodings of one payload retain their separate Git identities.

Explicit literal
Git intent is also part of the canonical request binding. Git LFS and Crab
pointer file formats retain their existing markers; those do not select the
repository storage protocol.

Persisted version-6 tokens from `v2.0.0-alpha.1` retain their original version,
nonce, digest, plan ID and hash-only content bindings. They are accepted only
for read-only historical reconciliation.

### Reconcile an interrupted write

Direct `resume` first reconciles the
original receipt; missing proof returns `Indeterminate` with the original token
and creates no leases, scratch content, uploads or new publication identity.
It never infers exact native Git associations from the old payload hash.

Managed version-6 finalization has no read-only status API; this runtime returns
`Indeterminate` with zero HTTP effects rather than replaying finalize POST.
Resolve those managed attempts using the matching original protocol before
upgrading.

Drain or reconcile outstanding version-6 attempts before a repository
format upgrade; a new epoch does not prove an old attempt uncommitted. Unknown
versions and mixed/null version columns are rejected.

Native format-1 repository data remains readable. New ordinary writers require
format 2 after the explicit epoch-fenced operator upgrade; opening does not
upgrade or reset a repository.

## Remote repositories

Direct remote access talks to S3, GCS, or Azure object storage and does not
require local `git` or `crab` executables. This example uses the standard AWS
credential environment variables and reads a branch from the repository prefix
`repositories/example` in `my-bucket`.

```rust,no_run
use crab_sdk::storage::DirectStoreOptions;
use crab_sdk::{Client, OpenOptions, RepositoryLocator, Revision};

#[tokio::main]
async fn main() -> crab_sdk::Result<()> {
    let client = Client::builder()
        .direct_store(DirectStoreOptions::s3_from_env("my-bucket")?)
        .build()?;

    let result = read_main(&client).await;
    let close_result = client.close().await;
    result?;
    close_result
}

async fn read_main(client: &Client) -> crab_sdk::Result<()> {
    let locator = RepositoryLocator::new("repositories/example")?;
    let repository = client.open(OpenOptions::remote(locator)).await?;
    let snapshot = repository
        .remote()?
        .snapshot(Revision::branch("main")?)
        .await?;

    println!("{}", snapshot.commit_id()?);
    Ok(())
}
```

A remote `Repository` captures one immutable generation. Existing snapshots
stay pinned if refs move. Call `repository.remote()?.refresh()` to open the
latest visible generation.

`Snapshot::read_blob` returns exact Git blob bytes. With `files` enabled,
`Snapshot::open_file` streams verified logical content for regular Git blobs,
Crab pointers, and Git LFS pointers.

With `service` enabled, pass `DirectCdnOptions` from `crab_sdk::storage` to
`ClientBuilder::direct_cdn`. Bind the export to the exact native origin
and source repository prefix selected by `direct_store`.

```rust,no_run
use crab_sdk::Client;
use crab_sdk::storage::{CdnIssuerOptions, DirectCdnOptions, DirectStoreOptions};
use std::path::Path;

fn build_client(token_cache: &Path, approval_sha256: &str) -> crab_sdk::Result<Client> {
    let issuer = CdnIssuerOptions::new(
        "https://auth.example.com/v1/credentials",
        "https://identity.example.com",
        "crab-client",
        token_cache,
    )?;
    let binding = DirectCdnOptions::private_export(
        "s3://my-bucket",
        "repositories/example",
        "https://downloads.example.com",
        issuer,
        Some(approval_sha256),
    )?;
    Client::builder()
        .direct_store(DirectStoreOptions::s3_from_env("my-bucket")?)
        .direct_cdn(binding)
        .build()
}
```

### Choose an origin and viewer route

Use `gs://<bucket>` for GCS or
`https://<account>.blob.core.windows.net/<container>` for Azure. A private
binding uses the issuer's native credentials and resolved physical view for
matching reads. Pass the same reviewed approval digest pinned by the issuer
to enable viewer negotiation.

The origin and viewer credentials rotate together. If the
issuer changes the target, view, or viewer permissions, open a new repository
handle. Pass the absolute location of an existing OIDC token cache.
Use `DirectCdnOptions::public_export` with a `CdnPublicationFile` containing
the publisher's absolute receipt path and SHA-256.

The SDK routes only
receipted objects of the expected size to the edge. Unlisted objects and
other repository prefixes follow the client's ordinary direct route.

### Qualify a CDN deployment

Use `provider-cdn-qualification` to exercise the HTTPS data path. Default SDK
builds read from origin and preserve any private issuer's native authorization.
Typed bindings cover native remote reads, SDK fetch, and SDK clone. A direct
CDN clone uses a Crab executable that advertises `direct-cdn-checkout-v1`.

For checkout, pull, hydration, and content prefetch in an existing worktree,
use an executable that advertises `direct-cdn-worktree-read-v1`. The worktree
must declare the matching Crab content URL in `crab.toml` or its shared
`.crab/local.toml`. Git filters and content commands receive a temporary
binding for the captured storage target and view.

### Check the child process identity

Private child processes check the parent's principal fingerprint against the installed login before
obtaining a grant. They run without ambient cloud credential variables or
the SDK's explicit storage credentials. Delegated commands skip dotenv
imports. Local tool invocations clear inherited checkout bindings.

See [CDN release evidence](../../crab/docs/guides/provider-qualification.md#cdn-release-evidence)
for the required provider and platform checks.

### Prepare a remote write

Remote writes use a prepare-then-execute flow. Persist the prepared mutation's
recovery token before calling `execute`. See the
[`remote_edit`](examples/remote_edit.rs) example for streamed Git and hydrated
file edits, commit creation, atomic ref updates, and result handling.

### Stream a file from a snapshot

`Snapshot::file_metadata` returns the Git object identity, Git representation
size, logical size and `remote::ContentKind` without reconstructing Crab/LFS
payloads or decoding large ordinary Git blobs. Read metadata and ranges from the
same snapshot to keep their revision consistent.

`open_file` accepts
`operation::ReadOptions::with_range` for verified logical ranges. LFS may need a
complete verification pass before its first range; range output size does not
promise an equally small network transfer. Snapshot-owned LFS proof retention
can reuse checked canonical objects across streams when fresh metadata and the
strong GET validator match.

Each stream still drains its own verification jobs;
retention never crosses storage-target or key authority. Routed/unbound sources
retain fresh verification. Reads do not write remote receipts.

### Verify cached bytes

An explicit `storage::ContentCache` also retains complete verified LFS reads.
Payloads share its identity namespace, root retention budget and cleanup with
Crab content. Later streams verify the captured cached file's complete SHA-256,
then retain bounded block proofs for later captured descriptors.

Complete cached
delivery verifies blocks in 1 MiB batches and emits at most 64 KiB per stream
item. Proofs keep no file handles between operations. Closing a stream drains
verification before releasing its cache claim.

Corrupt cache may select origin
before delivery; failures after delivery starts remain visible. Partial origin
reads do not publish incomplete LFS bodies. This disposable cache can survive
client/application restart but does not retain repository metadata or promise
offline availability; pressure and explicit cleanup may evict it.

### Inspect individual chunks

With `files`, `Snapshot::file_chunks(path, start, limit)` inspects up to 512
ordered Crab chunk occurrences through that snapshot's captured catalog.
It returns hashes, file offsets/lengths, published xorb placement, total counts
and the next occurrence index. Metadata inspection does not reconstruct file
payloads or verify their complete bytes.

Repeated hashes remain separate
occurrences. Git and LFS files have no Crab chunk recipe; those calls return
`UnsupportedCapability`. Requests honor cancellation, deadlines and fetch/response
budgets. Keep the same snapshot and path when following a continuation.

## Local repositories

Enable `local` and provide absolute paths to compatible Git and Crab
executables. Crab must advertise the `git-forward` capability so nested calls
use the selected Git installation, including its wrapper and support files.
Opening a local repository does not contact its remote. Local tools alone
are enough to configure Git filters and inspect a worktree. Add storage or
managed service options for the corresponding remote operations.

```rust,no_run
use crab_sdk::local::{Options as LocalOptions, Tools};
use crab_sdk::{Client, OpenOptions};

#[tokio::main]
async fn main() -> crab_sdk::Result<()> {
    let tools = Tools::new("/usr/bin/git", "/usr/local/bin/crab")?;
    let client = Client::builder()
        .local(LocalOptions::new(tools))
        .build()?;

    let result = inspect_worktree(&client).await;
    let close_result = client.close().await;
    result?;
    close_result
}

async fn inspect_worktree(client: &Client) -> crab_sdk::Result<()> {
    let repository = client
        .open(OpenOptions::local("/absolute/path/to/worktree"))
        .await?;
    let status = repository.local()?.status().await?;

    println!("clean={}", status.is_clean());
    Ok(())
}
```

Use `Client::clone_local` to create a worktree. The local interface provides
snapshot, fetch, status, stage, commit, checkout, pull, conflict
continue/abort, hydrate, dehydrate, prefetch, and prepared push operations.
Repository hooks and executable Git drivers are disabled by default.

The validated Crab executable handles both Crab and LFS filters. Eager clones
finish hydration in private staging before exposing the destination; missing
content fails the clone. Lazy clones retain both pointer formats. Direct and
managed clones keep their content location in private local settings when no
committed project configuration exists.

### Check clone requirements

HTTP content clones need the committed
direct-storage URL and matching bucket credentials.
Local stage/commit/push also publishes newly staged LFS payloads. Preparation
freezes verified bytes and binds them into the recovery token; resume can use
durable native recovery objects after the local LFS cache is removed.

Dry-run
creates no remote objects. Protected publication keeps payloads staged until
the service verifies and promotes the complete dependency set.

## Managed repositories

Enable `service` to resolve managed repository locators and administer their
lifecycle. The token cache path must be absolute.

```rust,no_run
use crab_sdk::managed::Options as ManagedOptions;
use crab_sdk::Client;

#[tokio::main]
async fn main() -> crab_sdk::Result<()> {
    let client = Client::builder()
        .managed(ManagedOptions::new("/absolute/path/to/token-cache")?)
        .build()?;

    let result = list_repositories(&client).await;
    let close_result = client.close().await;
    result?;
    close_result
}

async fn list_repositories(client: &Client) -> crab_sdk::Result<()> {
    let managed = client.managed().await?;
    let page = managed.list("organization", None, 100).await?;

    for repository in page.repositories() {
        println!("{}", repository.canonical_url());
    }
    Ok(())
}
```

`managed::Managed` also provides `create`, `rename`, `archive`, and `restore`.
Open a managed locator with `Client::open(OpenOptions::remote(locator))`, or
pass it to `Client::clone_local`.

## API overview

| Task | Entry point |
| --- | --- |
| Configure a client | `Client::builder()` |
| Open a remote repository | `client.open(OpenOptions::remote(locator))` |
| Open a local worktree | `client.open(OpenOptions::local(path))` |
| Initialize remote state | `client.initialize_remote(locator, head)` |
| Clone a local worktree | `client.clone_local(locator, destination, options)` |
| Configure an existing worktree | `client.configure_local(path)` |
| Read or write remote state | `repository.remote()?` |
| Read captured workflow results and reports | `repository.remote()?.results()` with the `results` feature |
| Use local workflows | `repository.local()?` |
| Administer managed repositories | `client.managed()` |
| Drain workers and resources | `client.close().await` |

### Read workflow results

Results reads use the opened repository's storage and operation limits, including
cancellation and deadlines. A `RunSelection` pins both an experiment ID and its
result digest; a report ID selects an immutable comparison with retained evidence.

Published Results can be read without workflow YAML or a local worktree.
Workflow execution and publication use the
[Results CLI](https://crab.build/docs/cli/workflow/results).
See the [SDK Results reference](https://crab.build/docs/sdk/api-reference#workflow-results)
for an example and the current provider qualification limits.

### Track asynchronous work

All asynchronous SDK operations return lazy `operation::Request` values. Use
`Request::with_options` before awaiting to apply a timeout, deadline,
cancellation token, progress receiver, or read limits.

Use `operation::Options::with_read_progress` with a caller-owned
`operation::ReadProgress` to observe consumed origin response-body bytes across
related native reads. `received_bytes()` remains available when a receiver
coalesces updates. These bytes include failed attempts, metadata and repeated
range reads; logical `ProgressUpdate::Delivered`, local files and cache copies
do not increase this counter.

Coalesced Git fetches credit their earliest live
participant once, without replaying earlier traffic to late joiners. Authentication,
connection setup and external tool traffic are outside this measurement.

### Finish prepared mutations

Prepared remote mutations and local pushes can finish after a caller loses the
response. Persist their family-specific recovery tokens and recover with:

- `Client::resume_remote` or `Client::reconcile_remote`
- `Client::resume_local_push` or `Client::reconcile_local_push`

Native capsule recovery reads durable plan evidence and never infers historical
success from current refs. Git transport tokens cannot prove whether execution
was attempted: resume and reconciliation remain indeterminate and never replay.
Execute the original prepared Git handle for a fresh attempt.

Unchanged native
pushes revalidate their source, placement and current remote refs without writing.
A saved token cannot enable trusted execution on an untrusted client.

## Errors and shutdown

All public operations return `crab_sdk::Result<T>`. `ErrorKind` provides stable
categories for application decisions. `Error` preserves its source, operation
identity, redacted context, and cleanup failures.

Call `Client::close().await` before destroying the Tokio runtime. A content or
archive stream must reach successful EOF to prove complete integrity. If an
application stops reading early, call the stream's `close` method to drain its
worker and observe finalization errors.

## Examples

For individual files, edits and conflicts, see the [installation examples](#installation).
For a whole tree, [stream a remote archive](examples/remote_archive.rs).

## Documentation

- [SDK guide](https://crab.build/docs/sdk)
- [Public API specification](../../crab/docs/architecture/crab-sdk-api.md)
- [Delivery and qualification plan](../../crab/docs/architecture/crab-sdk.md)

## License

Licensed under the [Apache License 2.0](../../LICENSE).
