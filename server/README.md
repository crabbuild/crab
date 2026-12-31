# Crab Server

Crab Server (`crab-server`) hosts Git repositories in S3, GCS, or Azure Blob
Storage. Operators configure storage and sign-in. Teams use Git, Git LFS,
the GitHub CLI, and the web UI without installing the Crab CLI or receiving
bucket credentials.

The same Rust binary serves these clients, the HTTP API, and an optional S3
interface. It enforces repository access and publication rules across clients.

**Status:** the Cellar migration and production qualification are in progress.
Read the [native runtime contract and release gates](CELLAR.md) before you
deploy. Historical runtime receipts do not qualify this implementation.

## Try Crab Playground

In an empty directory, run this command with Docker Compose v5.8.1 or newer.
Keep this trusted local demo on loopback and use test data only.

```sh
docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
```

Open the [dashboard](http://127.0.0.1:8788/), choose **Open survey** and **Run query**.
Look for 20 sightings at Harbour. Follow the [walkthrough](https://crab.build/docs/server/quickstart)
or stop with `docker compose -p crab-demo down` to keep your work.

![Clients reach one crab-server process. It serves the UI, API, Git, LFS and S3, signs users in through OIDC or GitHub OAuth, runs Cells in an embedded Cellar node, and stores everything in your object storage.](../diagram/crab-server/overview.svg)

## What it does

| Area | What you get | Details |
| --- | --- | --- |
| Browse | Files, history, blame, search, previews, and GitHub-style URLs | [Repository browser](docs/browser.md), [browser APIs](docs/repository-apis.md) |
| Iceberg Tables | Git-pinned table previews and a [SQL workbench](docs/browser.md#iceberg-sql-workbench) for admins and members with compute grants | [Native worker preview](../docs/architecture/iceberg-query.md#native-worker-preview) |
| Datasets | Commit-pinned splits, SQL workbench, Hugging Face snapshots, and Python library integration | [Data Studio](docs/browser.md#data-studio) |
| Git | Clone, fetch, and push with scoped tokens; Git LFS | [Git transport](docs/git.md) |
| Collaboration | Issues, pull requests, reviews, labels, milestones, and merges | [Collaboration](docs/collaboration.md) |
| Checks | Commit statuses, check runs, and required checks | [Checks](docs/checks.md) |
| Planning | Repository and organization projects | [Projects](docs/projects.md) |
| Access | OIDC or GitHub OAuth sign-in, members, teams, and SSO groups | [Team sign-in](docs/sign-in.md), [organizations](docs/organizations.md) |
| Clients | The GitHub CLI and GitHub API clients | [GitHub API](docs/github-api.md) |
| S3 | S3 access to catalog repositories, plus a hosted S3 gateway | [S3 access](docs/s3.md) |
| Packages | Organization registries, client setup, tokens and recovery | [Package registries](docs/packages.md) |
| Downloads | Large file downloads, optionally through a CDN | [Downloads](docs/downloads.md) |

With the [Hugging Face Hub listener](docs/huggingface.md) enabled, teams can
upload and download models and datasets with `hf`.

For the CLI in this checkout, see [hosted sign-in](../cli/README.md#sign-in-to-crab-server)
and [server API coverage](docs/github-api.md#crab-cli-extensions). The CLI
uses Git over HTTPS for managed repositories and can also
[access object storage directly](../cli/docs/storage.md).

## How it works

Crab owns HTTP authorization, product policy, the repository catalog, and Git
publication. The embedded [Cellar](https://github.com/crabbuild/cellar)
SDK runs one native Cell per repository, plus Cells for organizations and the
account directory. Cellar owns Cell execution, leases, routing, SQLite/LTX
persistence, and output durability.

Most pushes commit in the repository's Cell and reach object storage shortly
after the reply. Run at least two nodes to benefit from this: a single node
waits for one object-storage write per push. See
[the push log](DESIGN.md#log-branch-and-tag-pushes-in-the-cell).

Git objects stay in their Crab storage paths. Catalog shards persist through Cellar. Issues, pull
requests, reviews, checks and releases live in the repository's Cell. Peer servers talk over private mutual TLS.

After adoption, keep writes on the managed server. Preserve the complete
storage root for recovery, including shared large files and Cellar data.
See [Git storage and recovery](docs/git.md#git-storage-and-recovery).

![Git pushes publish through crab-write to object storage. A background worker reads each verified snapshot, publishes its browse indexes to object storage and copies its refs into the repository Cell. Browser reads use the verified Git reader, and a missing index returns HTTP 202.](../diagram/crab-server/data-paths.svg)

Writes and browse indexing are separate. A Git push does not wait for the
browse index. Until the index is ready, reads that need it return HTTP 202 with
retry guidance. [Browse indexing](docs/browser.md#browse-indexing) has the
full contract.

## Build and run

Pick the start that fits:

| Goal | Path |
| --- | --- |
| Start a published alpha with sample data | [Quickstart stack](deploy/README.md#try-a-published-image) |
| Test permissions with four local accounts | [Local sign-in](deploy/README.md#test-with-local-users) |
| Build and test this checkout | Docker Compose, below |
| Set up your own single-host Git server and first organization | [Guided Docker setup](deploy/README.md#set-up-your-own-server-on-one-host) |
| Run one private container with your S3 bucket | [Single-container quick start](deploy/README.md#run-one-container-with-your-aws-bucket) |
| Deploy for a team on EKS, GKE, AKS, or ECS | [Deployment profiles](deploy/README.md) |
| Build and run from source | From source, below |

### Docker Compose

You need Docker Engine with Compose v2:

```sh
docker compose --file server/deploy/compose.yaml \
  up --detach --build --wait
```

Open <http://127.0.0.1:8788/crab/hello>. The stack creates a persistent local
object store and a demo repository. The
[Compose guide](deploy/README.md#start-locally-with-docker-compose) covers
repository commands, overrides, and teardown.

### Single container

The [single-container quick start](deploy/README.md#run-one-container-with-your-aws-bucket)
needs only `AWS_BUCKET` and standard AWS credentials. The image generates its
configuration and peer identity, discovers the region, prepares the account
directory, and serves the UI through a bundled proxy. Publish it only on host
loopback. Team deployments need browser sign-in.

### From source

You need Node 22.12+, Rust, an existing bucket or container, and storage
credentials. Run the following commands from the repository root. Build the
frontend first because `build.rs` embeds it in the server binary.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build -p crab-server --release --locked
```

For [native Lance tables](docs/repository-apis.md#native-lance-splits),
install the Protobuf compiler and development headers. Build the decoder
separately and keep it beside the server.

```sh
cargo build --locked --release --manifest-path server/lance-reader/Cargo.toml
install -m 755 server/lance-reader/target/release/crab-lance-reader target/release/
```

For [native Actions qualification](CELLAR.md#actions-executor-enrollment),
build from a clean checkout with `GIT_SHA` set to the full server commit.

Write a configuration from the
[development example](docs/development.md#configure-one-storage-root).
Choose one `s3://`, `gs://`, or `az://` storage root and set up ambient
credentials. Create a repository, check storage and capacity, then start the server.

```sh
./target/release/crab-server --config /path/to/server.toml \
  repository create --owner team --name project --prefix team/project
./target/release/crab-server --config /path/to/server.toml \
  storage-probe
./target/release/crab-server --config /path/to/server.toml \
  cells capacity --json
./target/release/crab-server --config /path/to/server.toml serve
```

Existing native repositories need explicit preparation before they take
traffic. Run `cells rebuild-search --owner OWNER --name NAME` and
`cells initialize-directory` against the running private mTLS listener. See
[repository initialization](docs/development.md#understand-repository-initialization)
and the [preparation commands](CELLAR.md#preparation-commands).
An existing format-1 Git root requires an
[offline upgrade](docs/development.md#upgrade-an-existing-git-root-offline).

### Sign-in

Without authentication, the server accepts only loopback listeners and trusts
the local operator. Team deployments need
[OIDC or GitHub OAuth](docs/sign-in.md) and a canonical HTTPS origin. For a
local sign-in setup, use the [Keycloak development fixture](deploy/oidc/README.md).
For containers, see the [container guide](docs/container.md) and the
[example configuration](deploy/server.example.toml).

## Find the relevant contract

The [reference index](docs/README.md) lists every page. Common starting points:

| Task | Read |
| --- | --- |
| Configure catalog, storage root, temporary space, and credentials | [Development setup](docs/development.md) |
| Probe readiness and drain the service | [Container operation](docs/container.md) |
| Scrape metrics and define alerts | [Operations runbook](deploy/operations.md#observe-requests-and-capacity) |
| Understand the runtime, storage, and upgrades | [CELLAR.md](CELLAR.md) |
| Understand Git publication ownership | [DESIGN.md](DESIGN.md) |
| Push, handle uncertain publication, and inspect limits | [Native push](docs/git.md#native-git-push) |
| Inspect or retire an unpublished legacy Git import | [Git import recovery](docs/repository-apis.md#legacy-imports-and-offline-unpublished-retirement) |
| Recover file writes and release asset uploads | [File command recovery](docs/repository-apis.md#browser-file-command-recovery), [release asset recovery](docs/repository-apis.md#recover-uploads-and-prepare-existing-release-asset-ledgers) |
| Prepare existing identity and audit data | [Account security audit](docs/sign-in.md#account-security-audit-preparation), [organization membership](CELLAR.md#membership-source-preparation) |
| Follow one request through the code | [Trace issue creation](docs/architecture.md#trace-issue-creation) |
| Check verification evidence | [Verification and status](docs/status.md) |

## Work on this crate

Start with [AGENTS.md](AGENTS.md) and the [source layout](docs/architecture.md#source-layout).
The binary starts in [main.rs](src/main.rs), parses the command in
[cli](src/cli/mod.rs) and starts [the server](src/server/mod.rs).

### Test one library

From the repository root, run the package you changed. These tests skip the
embedded UI build and the server test harness.

```sh
cargo test --locked -p crab-server-dataset-schema
```

See the [package and reviewer guide](../docs/architecture/rust-workspace-migration.md#private-libraries)
for GraphQL, Iceberg and SQL. For changes across packages, run
`python3 scripts/check_affected.py test`. Build the UI before checking the server.

After building the UI, run `cargo test --locked -p crab-server --test peer`
to check peer configuration with the real binary. This target needs no
storage service or running cluster.

### Trace a successful issue submission

```mermaid
sequenceDiagram
    participant UI as Browser
    participant HTTP as HTTP boundary
    participant App as Crab Server
    participant Cell as Repository Cell
    UI->>HTTP: POST issues with request ID
    HTTP->>App: Check session and mutation headers
    App->>Cell: Submit authorized command
    Cell->>Cell: Store issue and replay receipt
    Cell-->>App: Confirm durable result
    App-->>UI: Return issue number via HTTP
```

Compare the [request body and handler map](docs/architecture.md#trace-issue-creation)
with [browser recovery](../packages/ui/docs/recovery.md#when-the-reply-never-arrives).
Git pushes follow a [separate publication path](docs/git.md#native-git-push).

Build the [frontend](../packages/ui/README.md) before running these
authentication checks from the repository root.

```sh
cargo test -p crab-server --locked --lib auth::http::tests
cargo clippy -p crab-server --locked --all-targets -- -D warnings
```

Root `AGENTS.md` owns build directories and caching. Broader protocol, browser,
live-storage, and container qualification belongs in CI or a dedicated test
environment. See the
[verification commands and evidence](docs/status.md#current-verification);
component tests alone do not establish production readiness.
