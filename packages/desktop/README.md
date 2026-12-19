# Crab Desktop v2

Crab Desktop includes Git, Git LFS, the Crab CLI, Git remote helper, NFS helper and
agent. Local repository operations use these tools even if another Git is on
your PATH. Desktop does not install them system-wide.

![Electron passes requests to the Rust agent. Local history uses Git, remote reads use SDK snapshots, and writes and workflow runs use the bundled CLI.](../../diagram/crab-desktop/runtime.svg)

For a first change, compare the [shared editor buffer](src/lib/file-buffer-store.ts)
with its [save tests](tests/file-buffer-store.spec.ts). For native operations,
start at the [agent request dispatcher](agent/src/main.rs).

[Browse all desktop guides](docs/README.md) or choose a task below.

| Task | Guide |
| --- | --- |
| Browse, compare or run a notebook | [Workspace](docs/workspace.md) |
| Clone, sync and hydrate | [Crab Server as a Git remote](docs/workspace.md#crab-server-as-a-git-remote) |
| Launch a CLI agent | [Terminal](docs/workspace.md#terminal) |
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
| Build | Node 22.12+ within 22.x, npm, Rust 1.97+, Git and a native C/C++ toolchain |
| Runtime | Electron 45 with Node 24. Electron downloads on first use. |
| macOS | 13 or later. Installation rebuilds node-pty so the spawn helper is executable. |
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
npm run build
npm run start
```

For live renderer development, run `npm run build:agent` once, then `npm run dev`.
This compiles the Electron entry point and starts Vite and Electron together.

## Checks

Run `npm run build:agent` first so JavaScript subprocess tests use the matching
staged v2 CLI. Tests run under Electron to match the installed native-module ABI.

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
