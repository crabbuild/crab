# Build and qualify the desktop runtime

Run `npm run build` from `packages/desktop/` after [setting up the native toolchain](../README.md#build).
If packaging fails, check which step produced the missing file.

```text
npm run build
  1. build:agent     → resources/native/<os>-<arch>/
  2. build:renderer  → dist/
  3. build:electron  → dist-electron/
```

The platform directory identifies the target operating system and CPU.
[build-native.mjs](../scripts/build-native.mjs) stages the Rust binaries.
The [build tests](../scripts/native-build.test.mjs) cover staging checks.

The build verifies the pinned source archives before
compiling Git, then checks the HTTPS helper, shell and local cloning in
isolation. Packaging verifies the Git tree including the sources, build
script and notices against the staged manifest. The build also downloads the pinned
[Git LFS release](https://github.com/git-lfs/git-lfs/releases/tag/v3.8.1) and
its license, verifies their SHA-256 hashes, and stages both in the platform directory.

On Linux and macOS, `build:agent` also exports checksummed CLI/agent release
assets under `release/remote-runtime/`. The release assembler requires every
supported SSH target and verifies both binaries against their descriptor.

Keep renderer-only libraries in `devDependencies`. Vite bundles them and
their license notices in `dist/`. Use `dependencies` for modules loaded by
Electron or its child processes at runtime. Packages omit source maps, SQLite
build sources and native prebuilds for other targets.

Git invokes `git-remote-crab` by name. macOS and Linux use a relative link to
`crab`. On Windows, the UCRT64 compiler builds a small launcher that forwards
the original command line and Git protocol streams to the adjacent `crab.exe`.

Run `npm run build:agent -- --test` after building the runtime. It sets
`CRAB_BIN` to the built CLI; worktree tests invoke that real binary.

On Windows, install the MSYS2 UCRT64 packages listed in the
[native workflow](../../../.github/workflows/desktop.yml). Set `MSYS2_LOCATION`
if MSYS2 is installed outside its default location. The Git build compiles
the shell for Git hooks and filters from the pinned BusyBox source archive.

## Bundled Git and licenses

Git 2.56.1 runs as a separate executable under [GPLv2](https://github.com/git/git/blob/v2.56.1/COPYING).
Crab remains Apache-2.0. Each distribution contains Git's license, the complete
upstream source archive, and the script that compiles and installs it. On
Windows the same directory contains the notices and sources for BusyBox,
zlib and libcurl. See the [rebuild instructions](../scripts/git-runtime.md).

- On macOS, choose **Show Package Contents** on Crab.app and open
  `Contents/Resources/agent/git/`.
- On Windows and Linux, open `resources/agent/git/` inside the installation.
  For an AppImage, use `--appimage-extract` and open the extracted directory.

Git LFS has its own `git-lfs-LICENSE.md` beside its executable. SSH remotes
use the host SSH client. The AppImage needs system libcurl, zlib and trusted
CA certificates. SSH workspaces continue to use Git on the remote host.

## Linux runtime

Linux GNU builds run the native compiler and tests in
`scripts/linux-native.Dockerfile` through Docker unless the host already has
glibc 2.28 and GCC 14 or newer. The image uses AlmaLinux 8, GCC Toolset 14, and
the pinned Rust toolchain; its Cargo cache and artifacts stay in the checkout's
external target directory.

Staging rejects binaries requiring newer glibc/GCC runtime symbols or external
OpenSSL. `node scripts/qualify-linux-runtime.mjs` then exercises the real CLI
and sidecar repository writes/reads on AlmaLinux 8, Debian 12, and Amazon Linux
2023. This gate covers the GNU native payload; Alpine/musl and Electron/native
Node modules need separate qualification.

## Sidecar diagnostics

Launch the sidecar with `--log-json` for headless qualification. This makes
stderr emit one structured tracing event per line and keeps stdout available for
the usual NDJSON-RPC frames. `CRAB_DESKTOP_LOG` selects tracing targets and
levels. For CDN reads, include `crab_sdk::cdn::read_target=debug` and
`crab_storage::cdn::transfer=debug` in the filter.

The sidecar's `--cdn-build-info` command reports its compiled source, target,
profile, features, and CDN policy without opening user settings. Set `GIT_SHA`
to the full checkout commit before building a local qualification candidate.

## Application icons

The desktop logo comes from `packages/web/crab.optimized.svg`. Run
`npm run build:icons` after changing it; this requires `rsvg-convert` and uses
macOS `iconutil` to regenerate the checked-in `.icns` file.

## Installers

```bash
npm run package:dir    # unpacked application for runtime smoke testing
npm run package:mac    # DMG and ZIP on macOS
npm run package:linux  # AppImage and DEB on Linux
npm run package:win    # NSIS installer on Windows
```

Artifacts go to `release/`. Packaging checks the native runtime's version,
platform, architecture, and SHA-256 hashes. Missing or mixed artifacts fail the
build. The PTY daemon loads from ASAR; native terminal modules and helpers
remain unpacked for execution.
`build:electron` also copies the agent manifests and verifies the daemon entry.

## SSH runtime deployment

Packaged SSH connections resolve the exact application version and server target
from official Crab release assets. The resolver verifies the paired CLI/sidecar
before atomically publishing its device cache; missing or invalid assets fail
visibly. Development connections use the matching native build directory.

Connecting with agent deployment enabled verifies and atomically installs that
pair under the remote user's `.crab/desktop/runtimes/`, then negotiates the real
native methods before reporting the connection ready. Each native process owns
its private index; disconnect waits for its cleanup acknowledgement.

## Release signing

The [Desktop v2 workflow](../../../.github/workflows/desktop.yml) checks pull
requests and branch pushes on Linux x64. It builds the runtime once and
uses it for the unsigned installers and packaged tests. The Linux build also
runs the theme checks.

Manual runs and tagged releases build macOS arm64 and x64, Linux x64 and
Windows x64 installers. They also qualify the Linux arm64 SSH runtime.
Manual runs produce unsigned builds. The release workflow signs the tagged build.

All release channels, including alpha, require signed and notarized macOS builds
and a signed Windows installer. `scripts/package.mjs` selects the matching
update channel for all packaging commands. Publication runs only through the
release workflow.

Configure these repository Actions secrets before creating a signed Crab release:

- `MAC_CSC_LINK` and `MAC_CSC_KEY_PASSWORD`: Developer ID Application signing
  certificate (base64-encoded PKCS#12 or an electron-builder supported link)
  and its password.
- `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, and `APPLE_TEAM_ID`: credentials
  for notarization with the same Apple developer team.
- `WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD`: Windows code-signing certificate
  (base64-encoded PKCS#12 or an electron-builder supported link) and its password.

Signed releases must use the same macOS signing identity and Windows publisher
identity as installed builds so their platform updaters accept the replacement.
If a signing secret is missing, a signed release fails before publication.
Previously published unsigned alpha builds require one manual installation of a
signed release on macOS before automatic installation can work.

Local unsigned builds can check the release feed but cannot verify macOS update
installation.

## Desktop updates

The app checks [Crab's open-source
releases](https://github.com/crabbuild/crab/releases). Desktop updates require
Electron's platform metadata (`latest-mac.yml`, `latest.yml`, or
`latest-linux*.yml`) and the installers referenced by it. CLI archives are not
desktop updates. A release without desktop metadata displays a short
informational notice and a link to releases; network or malformed metadata
errors display a concise failure.

Detailed diagnostics stay in the updater log.

Every packaged build, including `package:dir`, includes `app-update.yml` and
checks the same GitHub release feed. Installer builds also generate matching
`latest*.yml` files beside the installers. The release workflow verifies their
versions and hashes, combines both macOS architectures into `latest-mac.yml`,
and publishes them with the desktop installers and `SHA256SUMS-desktop.txt` in
the same release as the CLI.

Prereleases use their own `alpha*.yml`, `beta*.yml`, or `rc*.yml` channels;
alpha releases do not replace stable downloads or update Homebrew. The
version-bump script accepts versions such as `2.0.0-alpha.1` and updates the
desktop package, lockfile, and agent along with the other shipped products.
Public update checks do not require a GitHub authentication token.

Existing CLI-only releases remain unchanged; desktop updates become available
from a subsequent Crab release.

The Linux channel includes both AppImage and DEB updates. Installing a DEB
update can require an administrator authorization prompt.

## Packaged checks

Keep `CARGO_TARGET_DIR` set for all Cargo invocations. Run broad tests, packaged
smoke, and cross-platform qualification in CI or a dedicated test environment.
The packaged smoke opens a real Git repository through the real v2 sidecar and
checks renderer-visible repository state.

The Rust browse tests also exercise a native v2 object-store snapshot against an
isolated S3-compatible fixture. Set `CRAB_SDK_TEST_S3_BUCKET` and provider
environment variables to enable the packaged
add/push/reconstruction/clone/hydrate test. The fixture must own its
credentials, bucket, cache, and user-data directory.

## RustFS checks

On Linux, macOS ARM and Windows, `python3 scripts/qualify-v2.py` starts an owned
native RustFS fixture and runs the native tests and packaged smoke against the
same bundled CLI. Set `CRAB_PACKAGED_APP` to qualify a package outside
`release/`. On Linux, run the command under `xvfb-run -a` when no display is
available.

The runner uses the pinned RustFS release and verifies its archive checksum
before extraction; Intel macOS has no native asset in that release.

## Terminal checks

Windows daemon terminals use named pipes and the Windows command processor
when no shell executable is supplied. Live descriptor handoff and POSIX file
mode checks run on macOS and Linux. Windows still runs the common terminal
tests and packaged storage qualification.

Long Unix home paths use a bounded socket address in a private, user-owned
directory under `/tmp`. Daemon authentication and PID files retain their home
location; existing Unix addresses that fit the OS limit remain unchanged.

## Native runtime behavior

- Remote repository authority and verified content come from the current SDK;
  v1 manifests are not consulted as an alternate authority.
- Structured add and push consume the current CLI JSONL `type`/`data` contract.
  A flow completes only after a successful terminal result. Cancellation uses
  the same operation identity in the renderer and agent.
- Push UI reports the real publication operation. The v1 fourteen-step manifest
  pipeline is retired. Transfer totals absent from the v2 terminal contract
  remain unavailable, rather than displaying invented successful counts.

- Renderer RPC waits for the native startup ping and surfaces startup errors.
- Dashboard and dataset metadata refresh after native repository recovery while
  retaining view controls and selection. The Datasets tab under Large Files
  supports read-only inspection before Crab storage setup; tracking and storage
  operations retain their setup requirement.

## SSH sessions

- Native capability discovery returns `protocol: 1`, the runtime version, and
  registered RPC method names from the dispatcher itself. SSH negotiation uses
  the attached channel during deployment; feature gates require the methods
  actually used by each operation, without inferred minimum versions.
- SSH repository browsing uses SFTP for directory navigation and the native
  agent for repository operations, bounded previews and materialization. Opened
  repository identities gate their own queued metadata on reconnect. A blocked
  sibling does not hold healthy reads; replay preserves order within each
  repository and admits at most four calls concurrently. Live content requests
  belong to the interrupted session and fail.
- SSH progress reaches Activity only while its native request owns the job and
  repository. Cancellation waits for the terminal result; unopened SSH identities
  cannot fall through to local file operations. Editing controls are disabled
  when the remote native agent is unavailable.
- Explicit `--user-data-dir` profiles isolate SSH profiles, the SSH database and
  host trust. The default SSH profile/database location remains `.crab/desktop/`
  under the user's home directory, as shipped in `v2.0.0-alpha.1`.
- Closing a remote session drains its SDK client. Agent shutdown cancels and joins outstanding requests
  before closing its SDK clients and SlateDB index.

## Storage and qualification

The Storage view reports local usage and the verified v2 capsule generation,
refs, capsules, and checkpoint state through the current CLI diagnostics. The
retired v1 physical-xorb listing is removed. Desktop reconstruction retains at
most 512 MiB per repository beneath the shared Crab cache root (`CRAB_CACHE_DIR`
or `~/.cache/crab`).

Remote metadata browsing inherits the SDK's bounded raw-blob read limits. SSH,
agent orchestration, previews, and credentialed cloud workflows require their
corresponding qualification evidence.

See [VALIDATION.md](../VALIDATION.md) for local proof and remaining launch gates.

The Root2 native-reader change requires the matching installed CLI and sidecar.
After building/installing the candidate through `crab/Makefile`, qualify the
paired literal-report path explicitly:

```bash
CRAB_BIN="$(command -v crab)" \
  cargo test -p crab-desktop-agent --locked --bin crab-desktop-agent \
  repository::content::tests::paired_cli_preserves_literal_report_metadata_reads_and_materialization_boundary \
  -j2 -- --ignored --exact
```

This checks list/stat and working/committed reads through the real protocol2
child with a captured literal catalog: exact raw Git bytes and size remain
visible, and native materialization cannot replace the report. Its local
filesystem catalog fixture does not qualify S3, the complete Electron app,
kernel mounts, or other operating systems.

Existing ignored native/LFS preview and materialization tests must also use the
matching `CRAB_BIN` when run.

[Back to Crab Desktop](../README.md)
