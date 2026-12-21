# Build system and packaging

The [native build guide](../native-build.md) covers staging, signing and
qualification. Build each package on its target OS and CPU architecture.

| Command | Output |
| --- | --- |
| `npm run build:agent` | Rust agent, Crab CLI, Git, Git LFS, source and notices under `resources/native/` |
| `npm run build:renderer` | Vite assets and third-party licenses in `dist/` |
| `npm run build:services` | Node services, daemon, workers and browser bridge in `dist-services/` |
| `npm run build:shell` | Rust Native Shell host in `release/` under Cargo's target directory |
| `npm run build` | Renderer, services and shell assembled with the staged runtime |
| `npm run package:dir` | Stage the runtime and build the unpacked application |
| `npm run package` | Build the unpacked app and platform installers |

[The packager](../../native-shell/package.mjs) verifies the target and hashes
before copying the runtime. It copies Node with its license and keeps only
the target's native modules. A startup check loads the packaged SQLite, PTY,
SSH, compression and keyring bindings using the packaged Node executable.

The [host](../../native-shell/src/main.rs) owns the window, profile lock,
dialogs and service lifetime. [The service](../../services/main.ts) starts
the agent, registers operations and serves bundled assets on loopback.
The WebView uses a fresh, one-use address on each reload. WebKit tests run
the packaged service with an isolated profile. Check native window behavior
separately on each target.
