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

**Crab Server** (`crab-server`) hosts Git repositories for enterprise teams
and managed Git services. Teams can review code, merge pull requests, and
explore datasets at a specific commit.

Operators connect the server to Amazon S3, Google Cloud Storage, or Azure Blob
Storage. The server manages sign-in, team permissions, and repository policy.
Developers use familiar clients without needing bucket credentials or the Crab CLI.

## Try Crab Server locally

Docker Compose starts Crab Server, its web UI and a private RustFS store.
Keep this single-operator demo on loopback and use test data only.

Starting with alpha.3, run the latest Crab Playground alpha from an empty
directory with Docker Compose v5.8.1 or newer.

```sh
docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
```

To stay on one release, use `:playground-2.0.0-alpha.3` instead.

From a source checkout, run this instead with Compose 2.30+.

```sh
docker compose up -d --wait
```

Open the [dashboard](http://127.0.0.1:8788/) and choose **Open survey**.
Run the query to see 20 sightings at Harbour. Follow the walkthrough to
merge a change in `crab/hello` and create your own repository.
`docker compose -p crab-demo down` stops the demo and keeps your work.

The [quickstart guide](crates/crab-server/deploy/README.md#try-a-published-image)
covers an empty stack, [local test users](crates/crab-server/deploy/README.md#test-with-local-users)
and verification. For a team, configure [sign-in](crates/crab-server/docs/sign-in.md)
and follow the [deployment guide](crates/crab-server/deploy/README.md).
Qualified releases await [native Cellar qualification](crates/crab-server/CELLAR.md).

## Work with your existing tools

| Client | What you can do today |
| --- | --- |
| [Git and Git LFS](crates/crab-server/docs/git.md) | Clone, fetch, and push over HTTP or HTTPS. Transfer large files with Git LFS. |
| [GitHub CLI (`gh`)](crates/crab-server/docs/github-api.md) | Use a personal access token to manage repositories, issues and pull requests. |
| [Web browser](crates/crab-server/docs/browser.md) | Browse files and history, review changes, and query datasets in Data Studio. |
| [Hugging Face CLI (`hf`)](crates/crab-server/docs/huggingface.md) | Download and upload models and datasets through the optional Hugging Face Hub endpoint. |

For hosted commands in this checkout, see [Crab CLI sign-in](crates/crab-cli/README.md#sign-in-to-crab-server).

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

New to Crab? Follow a file from the demo repository to the code that displays it.

```text
Open crab/hello in the browser
  └─ Select a file
       ├─ React asks for file-preview
       ├─ Crab Server checks access and returns a commit
       └─ The viewer reads that revision for the preview
```

1. [Start the demo](#try-crab-server-locally) and open a file. Look for
   `file-preview` in the browser's Network panel.
2. Find the request in [FileView](packages/ui/src/features/repository/files/index.tsx).
   Compare the response with the [server preview tests](crates/crab-server/src/api/tests/preview.rs).
3. Change a label locally and follow the [UI development guide](packages/ui/README.md#development)
   to see it in Vite.

| If you want to change… | Start with |
| --- | --- |
| Sign-in, APIs or Git hosting | [Server build](crates/crab-server/README.md#from-source) and [request routing](crates/crab-server/docs/architecture.md) |
| Browser behavior | [UI ownership](packages/ui/README.md#ownership) |
| Desktop app | [Electron and the Rust sidecar](packages/desktop/README.md) |
| CLI commands | [Development and local tests](crates/crab-cli/README.md#development) |
| File storage and reads | [Metadata](crates/crab-metadata/README.md), [reconstruction](crates/crab-read/README.md) and [crate map](crab/docs/architecture/README.md) |
| Website or published docs | [Web project](packages/web/README.md) |

## Contributing

Start with the [crate map](crates/AGENTS.md#code-map) to find the code that
owns the behavior. Include a regression test for a bug fix and update the
[server guides](crates/crab-server/docs/README.md) or
[CLI reference](crab/docs/guides/README.md) when a command or API changes.

In the pull request, describe how to reproduce the issue and list the checks
you ran. For storage or Git protocol changes, include the provider, client
versions, and the operation you verified.

## License

Crab is licensed under the [Apache License 2.0](LICENSE).
