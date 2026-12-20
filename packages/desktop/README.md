# Crab Desktop v2

Crab Desktop includes Git, Git LFS, the Crab CLI, Git remote helper, NFS helper and
agent. Local repository operations use these tools even if another Git is on
your PATH. Desktop does not install them system-wide.

![The desktop service passes requests to the Rust agent. Local history uses Git, remote reads use SDK snapshots, and writes and workflow runs use the bundled CLI.](../../diagram/crab-desktop/runtime.svg)

For a first change, compare the [shared editor buffer](src/lib/file-buffer-store.ts)
with its [save tests](tests/file-buffer-store.spec.ts). For native operations,
start at the [agent request dispatcher](agent/src/main.rs).

[Browse all desktop guides](docs/README.md) or choose a task below.

| Task | Guide |
| --- | --- |
| Browse, compare or run a notebook | [Workspace](docs/workspace.md) |
| Clone, sync and hydrate | [Crab Server as a Git remote](docs/workspace.md#crab-server-as-a-git-remote) |
| Detach a tab | [Second windows](docs/workspace.md#use-a-second-window) |
| Compare dataset changes | [Dataset metadata](docs/workspace.md#compare-dataset-metadata) |
| Mount a snapshot | [On-demand mounts](docs/workspace.md#open-committed-files-in-another-app) |
| Launch a CLI agent | [Terminal](docs/workspace.md#terminal) |
| Automate agent tasks | [Terminal API v1](docs/guides/terminal-api.md) |
| Find Git sources and licenses | [Bundled Git](docs/native-build.md#bundled-git-and-licenses) |
| Add storage credentials | [Storage connections](docs/storage-connections.md) |
| Edit or run a pipeline | [Data workflows](docs/workspace.md#data-workflows) |
| Package, sign or update the app | [Native build and installers](docs/native-build.md) |
| Check platform coverage | [Validation](VALIDATION.md) and [large files](docs/large-file-support.md) |

## Build

Build on the target OS and architecture in a path without spaces. The desktop
CLI includes NFS, provider and workflow features. It runs without a FUSE driver.

| Requirement | Version or tools |
| --- | --- |
| Build | Node 22.13+ within 22.x, npm, Rust 1.97+, Git and a native C/C++ toolchain |
| Runtime | Native Shell, the system WebView and bundled Node 22. |
| macOS | WKWebView with Safari 16.4 or newer. |
| Windows CI | Visual Studio 2022 with the C++ desktop workload and MSYS2 UCRT64 |

The [native build script](scripts/build-native.mjs) expects an absolute,
external Cargo output directory per checkout. On macOS, mount Workspace
and use a unique directory directly under `Workspace/crabbuild-target`.

**Shared Mac:** the [workspace Cargo fork](../../AGENTS.md#rust-builds-across-worktrees)
ignores `CARGO_TARGET_DIR`. The script expects binaries there, so use a
native runner that honors the setting for this build.

On a compatible macOS runner, replace `crab-desktop-local` with a name
unique to this checkout. Run from the repository root.

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-desktop-local"
mkdir -p "$CARGO_TARGET_DIR"
cd packages/desktop
nvm use
npm ci
npm run package:dir
npm start
```

## Native Shell

The [Native Shell host](native-shell/src/main.rs) opens the existing React UI
in the [system WebView](https://nsh.dev/docs/web-view-and-video/). It starts a
private Node service for repository operations, SQLite, SSH and terminals.
The app includes the verified agent, CLI, Git, Git LFS and their notices.
The terminal uses libghostty-vt via the pinned `@aurigax-ai/ghostty-web`
WebAssembly build. Shells and CLI tools run on real PTYs. The renderer
loads the engine when needed, and the daemon uses it to restore sessions.

Build on the target platform with an official Node 22 distribution including
its license. Install [Native Shell's build dependencies](https://nsh.dev/docs/)
for that platform. macOS uses WKWebView, Linux requires WebKitGTK 6.0 and
Windows requires WebView2. After `npm ci` and `npm run build:agent`, run these
commands in `packages/desktop`.

```bash
npm run build
npm run test:native
npx playwright install webkit
npm run test:e2e-smoke
```

To reuse an existing release runtime, pass its directory with
`npm run build -- /path/to/agent`. The packager checks the manifest,
version, OS, architecture and executable hashes before copying it. Find the
app under `release/native-shell/<os>-<arch>/` as `Crab.app`, `Crab` or
`Crab.exe`. The local macOS app has an ad hoc signature for local testing.

Each launch creates a single-use local page and a WebSocket bound to
loopback. The service checks the launch token and page origin before
accepting a client. Files selected in a repository never become web roots.
Settings and SSH data live in a separate `~/.crab/desktop/native` profile.
On first launch, Crab [imports preferences and SSH profiles](docs/native-build.md#desktop-profile).
Links open in the default browser. PDFs open in the file preview.
Release builds look for
[signed desktop updates](docs/native-build.md#desktop-updates) automatically.
Use **Settings → General → Check for updates** to check manually. Local builds
stay offline for updates.

The smoke test drives the packaged service and renderer in Playwright WebKit.
Also launch the app itself, open a repository, preview a file, stage a change,
start a terminal and reopen the app to check session persistence. Qualify
each platform's dialogs, credentials, signing and installer before distribution.

## Checks

Run `npm run build:agent` first so JavaScript subprocess tests use the matching
staged v2 CLI. Tests run with Node 22 and Playwright WebKit.

```bash
npm run typecheck
npm run test:build
npm test -- --maxWorkers 2
cargo test -p crab-desktop-agent --locked
npm run package:dir
npm run test:e2e-smoke
```

Run broad and packaged checks in CI or a dedicated environment. The
[qualification guide](docs/native-build.md#rustfs-checks) covers isolated
storage fixtures, platform checks and the paired CLI test.
