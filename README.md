<p align="center">
  <img src="packages/web/public/crab.optimized.svg" alt="Crab logo" width="112">
</p>

<h1 align="center">Crab</h1>

<p align="center">Git hosting for code, models, and datasets in your own object storage.</p>

<p align="center">
  <a href="https://github.com/crabbuild/crab/actions/workflows/rust.yml"><img src="https://github.com/crabbuild/crab/actions/workflows/rust.yml/badge.svg" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/crabbuild/crab" alt="Apache 2.0 license"></a>
</p>

<p align="center">
  <a href="crates/crab-server/README.md">Crab Server</a> ·
  <a href="crates/crab-server/deploy/README.md">Deployment</a> ·
  <a href="crates/crab-server/docs/README.md">Server reference</a> ·
  <a href="crates/crab-cli/README.md">Crab CLI</a> ·
  <a href="https://crab.build">Website</a>
</p>

**Crab Server** (`crab-server`) is Crab’s flagship product for managed Git
services and enterprise teams. Teams can review code, merge pull requests,
and explore datasets at a specific commit in one repository.

Operators connect the server to Amazon S3, Google Cloud Storage, or Azure Blob
Storage. The server manages sign-in, team permissions, and repository policy.
Developers use familiar clients without needing bucket credentials or the Crab CLI.

## Try Crab Server locally

Run this from the repository root with Docker Compose v2. The stack builds the
server, starts a local RustFS object store, and creates a demo repository.

```sh
docker compose --file crates/crab-server/deploy/compose.yaml up --detach --build --wait
git -c protocol.version=2 clone http://127.0.0.1:8788/git/crab/hello.git
```

Open [crab/hello](http://127.0.0.1:8788/crab/hello) in the browser.
The [local Compose guide](crates/crab-server/deploy/README.md#start-locally-with-docker-compose)
covers configuration and shutdown.

This demo trusts the local operator. For a team deployment, start with
[sign-in](crates/crab-server/docs/sign-in.md) and the
[deployment guide](crates/crab-server/deploy/README.md).
**Server image publication remains blocked** pending
[native Cellar qualification](crates/crab-server/CELLAR.md).

## Work with your existing tools

| Client | What you can do today |
| --- | --- |
| [Git and Git LFS](crates/crab-server/docs/git.md) | Clone, fetch, and push over HTTP or HTTPS. Transfer large files with Git LFS. |
| [GitHub CLI (`gh`)](crates/crab-server/docs/github-api.md) | Use a personal access token to create and clone repositories, manage issues, and review and merge pull requests. The guide lists supported commands and gaps. |
| [Web browser](crates/crab-server/docs/browser.md) | Browse files and history, review changes, and query datasets in Data Studio. |
| [Hugging Face CLI (`hf`)](crates/crab-server/docs/huggingface.md) | Download and upload models and datasets through the optional Hugging Face Hub endpoint. |

Direct access to Crab Server from the Crab CLI is planned.

## How Crab Server works

![Git, browser and API clients connect to Crab Server, which enforces access and stores repository data in object storage.](diagram/crab-server/overview.svg)

Crab Server serves the web UI, Git transport, and APIs in one Rust binary.
It owns the repository catalog and decides who can read or publish each change.
[Cellar](crates/crab-server/docs/cellar-architecture.md) persists collaboration
state, including issues and pull requests. Git objects and large files live in
the configured object store.

## Direct object storage with the Crab CLI

<a href="https://github.com/crabbuild/crab/releases/latest"><img src="https://img.shields.io/github/v/release/crabbuild/crab?display_name=tag&amp;label=CLI" alt="Latest CLI release"></a>

For a serverless Git remote, use the [Crab CLI](crates/crab-cli/README.md).
The `crab` executable also runs as `git-remote-crab` for `crab://` remotes.
This workflow uses your storage credentials and runs independently of
Crab Server.

```sh
brew install crabbuild/tap/crab
crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
```

See the [CLI installation guide](https://crab.build/docs/cli/getting-started/installation)
for other platforms. [CLI and server releases](RELEASING.md) use separate tags.

## Development

| Area | Start here |
| --- | --- |
| Crab Server | [Build from source](crates/crab-server/README.md#from-source) and [server architecture](crates/crab-server/docs/architecture.md) |
| Web UI | [React application](packages/ui/README.md) embedded in the server |
| Crab CLI | [CLI development and local testing](crates/crab-cli/README.md#development) |
| Shared Rust crates | [Architecture and ownership](crab/docs/architecture/README.md) |
| Website and published docs | [Web project](packages/web/README.md) |

## Contributing

Contributions are welcome. A useful change generally includes:

1. A focused implementation in the server, UI, CLI, or shared crate that
   owns the behavior.
2. Regression tests for changed behavior and error paths.
3. Updated user documentation when the behavior or configuration surface
   changes.
4. Formatting, compile, lint, and targeted test evidence in the pull request.

Before opening a pull request, run the narrowest relevant checks and include
the exact commands and results. For storage or Git protocol changes, include
the provider assumptions and any live or local-object-store evidence required
to reproduce the behavior.

## License

Crab is licensed under the [Apache License 2.0](LICENSE).
