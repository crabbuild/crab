# Crab CLI

The `crab-cli` package builds `crab` and the Git helper `git-remote-crab`.
In an existing checkout, run `git remote -v` and look at the push URL.

![A signed-in HTTPS push goes through Crab Server. A crab:// push uses the local Git helper and provider credentials.](../diagram/crab-cli/remotes.svg)

For a Crab Server URL, start with `crab auth`. For a `crab://` remote,
use `crab storage auth`. If both exist, [choose the destination explicitly](docs/repositories.md#publish-through-the-selected-git-remote).

| Goal | Start here |
| --- | --- |
| Use a managed repository | [Sign in](#sign-in-to-crab-server) and [select a remote](docs/repositories.md#clone-fetch-and-pull-through-the-selected-git-remote) |
| Review or plan work | [Issues, pull requests, projects and releases](docs/collaboration.md) |
| Connect directly to a bucket | [Configure storage](docs/storage.md) and [clone or hydrate](docs/workflows.md) |
| Move a repository between standalone and managed storage | [Switch writers in place](docs/storage.md#hand-off-a-live-repository) or [copy to new storage](docs/storage.md#move-large-files-between-storage-roots) |
| Update existing scripts | [Command changes](#upgrade-serverless-commands) |
| Contribute | [Build from source](#build-from-source) and [run checks](#development) |

## Install the CLI

Install the latest release on macOS or Linux with Homebrew:

```bash
brew install crabbuild/tap/crab
```

You can also use the checksum-verifying installer on macOS or Linux:

```bash
curl -fsSL https://crab.build/install.sh | bash
```

On Windows, run the PowerShell installer:

```powershell
irm https://crab.build/install.ps1 | iex
```

On macOS or Linux, verify the CLI and Git helper. On Windows, use
`Get-Command git-remote-crab` for the helper.

```bash
crab version
command -v git-remote-crab
crab --help
```

The release includes `crab`, `git-remote-crab` and available mount helpers.
The [shell installer](https://crab.build/docs/cli/getting-started/installation)
accepts `CRAB_VERSION` to pin a release and `CRAB_INSTALL_DIR` for a custom path.

For several repositories, register Git drivers once with `crab install --global`.
Both `crab configure` and `crab clone` set up the current repository automatically.

### Run the CLI in Docker

Releases from 2.0.0-alpha.2 publish `ghcr.io/crabbuild/crab` with `crab`,
`git-remote-crab`, Git and FUSE for `linux/amd64` and `linux/arm64`. Open a shell on the current
directory, with your S3 credentials exported:

```bash
docker run --rm -it --volume "$PWD:/work" \
  --env AWS_ACCESS_KEY_ID --env AWS_SECRET_ACCESS_KEY --env AWS_REGION \
  --entrypoint bash ghcr.io/crabbuild/crab:2.0.0-alpha.2
```

Inside, run `crab` and `git` as usual, for example `crab version` or
`crab clone crab://bucket/repository`. Set your commit identity in the
repository with `git config user.name` and `git config user.email`.

| Need | Add to `docker run` |
| --- | --- |
| Keep a Crab Server sign-in | `--volume crab-config:/root/.config/crab` |
| S3-compatible storage | `--env AWS_ENDPOINT_URL` |
| Files owned by you on Linux | `--user "$(id -u):$(id -g)" --env HOME=/tmp` (sign-in is not kept) |

## Sign in to Crab Server

Use the CLI from this checkout for hosted examples. Replace
`git.example.com` with your server host. Sign in to Crab in the
browser, enter the code from your own terminal, review the host and account,
then approve. The code expires after ten minutes.

```sh
crab auth login --hostname git.example.com --web
crab auth status --json
crab api user
```

For automation, account switching and logout, see [login options](docs/repositories.md#sign-in-to-crab-server).

## Work with hosted repositories

List repositories, then replace `team/models` with the one you want to clone.

```sh
crab repo list --limit 30 --json
crab repo clone team/models
```

See [creation and cloning](docs/repositories.md#work-with-hosted-repositories)
and [publishing through a selected remote](docs/repositories.md#publish-through-the-selected-git-remote).
In a mixed checkout, name the destination explicitly.

### Browse hosted files

Use the commit from `crab repo read-dir --json` for every subsequent page
and download. See [read a pinned file](docs/repositories.md#browse-hosted-files).

### Search and check personal work

Use `crab status` for your issues and reviews, or `crab storage status` for
local hydration. See [search and pagination](docs/repositories.md#search-and-check-personal-work).

### Administer hosted repositories

Choose [templates, licenses and settings](docs/repositories.md#administer-hosted-repositories).
Review the [deletion preview](docs/repositories.md#delete-an-organization-repository)
before confirming any removal. [Inspect rulesets](docs/collaboration.md#inspect-rulesets)
to check which policies apply to a branch or tag.

## Collaborate on Crab Server

In a hosted clone, start with [a branch and draft pull request](docs/collaboration.md#collaborate-on-crab-server).

### Manage issue discussions

Use `crab issue develop` to link a branch. See [issue commands](docs/collaboration.md#manage-issue-discussions).

### Update and review pull requests

Keep the reviewed head commit for [reviews and updates](docs/collaboration.md#update-and-review-pull-requests).
Check [scheduled merges](docs/collaboration.md#schedule-a-merge) separately.

### Plan work with projects

Read the current item version before editing a row. See [project commands](docs/collaboration.md#plan-work-with-projects).

### Publish a Git release

Use [`crab release`](docs/collaboration.md#publish-a-git-release) for Git releases.
Use `crab data release` for dataset manifests.

## Create and ship a repository

For direct access, use a writable bucket and your provider credentials.
From the project directory, run

```sh
crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
```

See [tracking and provider setup](docs/storage.md), [daily commands](docs/workflows.md#daily-workflow)
and [migration](docs/workflows.md#migrating-an-existing-repository).

## Upgrade serverless commands

The command paths from `v1.2.4` and `v2.0.0-alpha.1` have changed. Update scripts and shell completions together with the binary. Existing `crab://bucket/prefix` remotes, Git filters and data formats stay in place.

| Previous command | Current command |
| --- | --- |
| `crab status` | `crab storage status` |
| `crab cache …` | `crab storage cache …` |
| `crab login --provider NAME`, `crab logout` | `crab storage auth login --provider NAME`, `crab storage auth logout` |
| `crab auth status`, `crab auth refresh` | `crab storage auth status`, `crab storage auth refresh` |
| `crab run …`, `crab release …` | `crab data run …`, `crab data release …` |
| `crab workflow …` | `crab data workflow …` |
| `crab status --workflow` | `crab data workflow status` |

Use `--recursive` for recursive workflow status. `crab data status` still inspects data sources. Reinstall the supplied Git aliases with `crab install --global --aliases` to update `git crab-status`. Custom aliases are preserved.

The former service login and administration commands have been removed. The CLI rejects `crab.build` and authorities bound to saved service profiles as direct storage destinations. Use `crab repo clone OWNER/NAME` or `crab clone` with the Crab Server HTTPS URL for hosted repositories.

## Build from source

Clone the workspace and use its supported installer:

```bash
git clone https://github.com/crabbuild/crab.git
cd crab
make install
```

This builds the CLI, Git remote helper, and platform mount helpers. Filesystem in Userspace (FUSE) and Network File System (NFS) builds may require operating-system development packages.

## Development

### Prerequisites

- Rust stable with Rust 2024 edition support
- Git
- Python 3 for repository checks and selected integration scripts
- Docker and a local S3-compatible service for the RustFS end-to-end workflow
- Platform mount dependencies only when working on FUSE/NFS support

### Build and verify

Run from the repository root. See [workspace builds](../AGENTS.md#rust-builds-across-worktrees)
for shared caches and [server builds](../server/README.md#from-source)
for the embedded UI prerequisite.

| Task | Command |
| --- | --- |
| Test [host and remote selection](crates/hosted-target/src/lib.rs) | `cargo test --locked -p crab-cli-hosted-target` |
| Compile CLI | `make check` |
| Run CLI tests | `make test` |
| Lint | `make clippy` |
| Format workspace | `make fmt` |

Install and verify the CLI and Git helper locally.

```sh
make install
crab version
command -v git-remote-crab
```

Keep build artifacts, credentials, caches, staging databases and cloud test
output out of Git. See [release checks](../RELEASING.md).

### Local end-to-end testing

The repository includes a RustFS-based local object-storage workflow that
exercises initialization, pointer conversion, push, fetch, hydration, and
conditional manifest/ref updates:

[Local RustFS development guide](../docs/guides/local-dev-rustfs.md)

The test suite also contains in-memory and no-cloud integration coverage for
the shared crates. Provider-specific credentials and live tests should be run
only in an isolated test bucket or environment.

### Documentation

When changing a user-visible command, configuration key, serialized format,
storage layout, or error contract, update the matching guide and architecture
note. The local documentation indexes are:

- [Guides](../docs/guides/README.md)
- [Architecture](../docs/architecture/README.md)
- [Design notes](../docs/design/overview.md)
- [Published CLI docs](https://crab.build/docs/cli)

## Troubleshooting

Start with the environment and health checks:

~~~bash
crab env
crab doctor
crab storage status
~~~

Common problems:

- **No credentials found:** configure the provider's standard credential chain
  and rerun `crab doctor`.
- **Git invokes the wrong helper:** confirm the Crab installation directory is
  on `PATH`, then run `crab install --global` and check
  `git config --global filter.crab.process`.
- **Files remain pointers:** run `crab storage status`, confirm the file pattern is
  in `.gitattributes`, and use `crab hydrate <pattern>`.
- **Push reports a conflict:** fetch or pull the remote branch, inspect
  `crab push --json`, and resolve the Git ref update before retrying.
- **Local cache is too large:** inspect `crab storage cache stats`, then use
  `crab prune` for selective eviction or `crab storage cache clean` to clear the
  complete local cache.
- **Storage corruption is suspected:** stop destructive maintenance, preserve
  logs, run `crab fsck`, and collect `crab env --json` without secrets.

For detailed command-specific troubleshooting, see
[the guide index](../docs/guides/README.md) or the
[online CLI documentation](https://crab.build/docs/cli).
