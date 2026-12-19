# Crab Desktop v2

Electron desktop application in the Crab monorepo. The React renderer talks to
Electron over context-isolated IPC. Electron supervises `crab-desktop-agent`,
which uses native v2 SDK snapshots for remote reads, Git for local browsing, and
the matching Crab CLI for writes, hydration, and workflow runs.
Desktop includes Git, Git LFS, the Crab CLI, Git remote helper, NFS helper and
agent. Local repository operations use these tools even if another Git is on
your PATH. Desktop does not install them system-wide.

## Terminal shortcuts

Use the arrow beside **Terminal** to launch installed CLIs such as Claude Code
and Codex in the current checkout. The [terminal guide](docs/guides/terminal.md)
covers custom commands and session recovery.

## Crab Server as a Git remote

Desktop works in a local checkout. Open an existing folder or choose **Clone
Repository → Crab Server**, paste the HTTPS Git URL, and choose a local
destination. The clone opens in **Files**. Use **Git → Changes** to commit,
fetch, pull and push. Repository administration, reviews, projects and datasets
stay on the server website.

For private Git access, choose **Sign in for Git** and **Authorize Git**.
Confirm the device code in your browser. Use **Settings → Integrations →
Crab Server** to sign in for an existing checkout or check the active
[Crab CLI account](https://crab.build/docs/cli/reference/crab-auth).
Desktop supplies credentials per Git command for matching HTTPS hosts.
Signing out removes local CLI accounts and the CLI’s Git helper for that host.

No separate Git or Git LFS install is needed. Desktop supplies the clean
and smudge filters to its Git processes without changing your global Git
configuration. Git LFS can install hooks in a checkout. If you also use
that checkout outside Desktop, your external Git client needs Git LFS on its PATH.

With an active account, choose the pointer option at clone time to defer downloads. Use
**Hydrate** on selected files or **Crab: Hydrate All** in the command palette.
Desktop downloads missing LFS objects from the signed-in HTTPS `origin` and
verifies the bytes before replacing pointers. **Dehydrate** restores a
committed pointer after checking the working file and its recoverable copy.
The Git LFS cache stays on disk.

**Crab Storage** connects directly to an object store. Choose it for serverless
remotes such as `crab://bucket/repository`.

## Navigation

New repositories open in **Files → Explorer**. When you return to a repository,
Desktop restores its saved view. To stage files, review diffs and commit, select
**Git → Changes**. The Git tabs also include History, Branches, Worktrees,
Stashes and Pull Requests (when a forge is detected).

Use the **Repositories** sidebar to open, clone or switch repositories and
manage workspaces. **Cmd/Ctrl+Shift+B** hides or shows the sidebar. Click
the repository name in the title bar for Overview. The activity bar opens
Files, Git, Large Files, Data Workflows, SSH Connections (when enabled),
Terminal and Settings. Files contains Explorer and Search. Health & Diagnostics lives in Settings → Diagnostics.

Forge discovery probes Git network remotes; local paths, file URLs, and
object-store remotes open without forge network requests.

Ctrl+backtick switches between Terminal and the previous view. Navigating
away keeps sessions alive. Terminal layouts are scoped to each repository.
Layouts, scrollback and logs stay inside the app profile.

Markdown uses the editor's single Edit/Preview switch; the rendered preview has
no nested Rendered/Source toolbar.

Before opening a terminal, Crab checks the durable daemon's recorded runtime.
If that runtime has been removed, a daemon advertising guarded idle shutdown is
replaced only when it owns no terminals. Running terminals and older v2 daemons
without that capability are preserved. Older daemons need one explicit shutdown
after their terminals finish; subsequent daemons support automatic idle recovery.

The repository toolbar orders Open Repository, Open Workspace, Clone Repository,
then More actions. Filter repositories by name or path; Escape clears the filter.
Each workspace has a single actions menu for dashboard, clone, refresh, settings,
and close. Pin repositories from their row or context menu. Pinned repositories
appear first, followed by five recent repositories and the alphabetical remainder;
worktrees stay nested. Workspace collapse, recent access, pins, and sidebar scroll
survive restarts. Changed-file badges are neutral counts; errors retain error color.

Repository-local desktop state lives under `.crab/desktop/` at Git's worktree
root, including when opening a subdirectory. Its scoped ignore file keeps
generated state out of Git changes; existing tracked files and ignore rules remain.

## File comparisons

Use the file comparison selector for HEAD → Working tree, Index → Working tree,
or HEAD → Index. History compares a commit with its first parent; an initial
commit compares with an empty tree.
Selected comparisons keep their version selector through native recovery and
refresh their content after the repository reopens. Clean local text/Markdown
buffers refresh too; pending edits remain visible until saving finishes. Local
save failures retain the buffer and offer **Retry saving**.
Quit offers **Keep editing** or **Discard edits** while edits are pending.
Discarding drops unsent edits; Crab waits for admitted local saves and their
failure cleanup before exiting.
SSH document reads and saves retain the caller's native session. A replacement
blocks stale saves, preserves pending input, and lets the observed new runtime
retry the editor buffer.

Notebook previews recapture after repository services recover and offer
**Retry notebook** after a read failure. HTML/SVG outputs render in isolated
static documents; scripts and automatic external resource loads are disabled.
Audio/video restore position, volume, mute, playback rate and paused/playing
intent after reader replacement. If automatic playback is denied, the recovered
controls remain available for manual Play.

Notebook execution uses a selected local Python environment with Jupyter Client.
Run All waits for each cell to finish and stops on failure. Live outputs and
kernel variables survive tab changes and native-reader repair; interrupt,
restart and busy disconnect/Quit join the existing kernel owner. Runtime
discovery and optional installation use that Python environment asynchronously.
Background outputs remain attached to the current cell after it becomes idle;
rerunning that cell retires the old route. Cancel stops pending environment
preparation or kernel readiness/restart and joins process cleanup before retry.
Fresh-environment installation has packaged macOS proof. To run a notebook on
Jupyter Server, check the local Python runtime, enter the server base URL with
its token, and select **Connect to server**. Enter a kernel name or use the
server default. Cells run in the server environment, where their input files
must be accessible. Use HTTPS for a network server or HTTP for a loopback server.

Installer failure/retry, abrupt kernel recovery, remote network loss, output
budgets and captured SQL-query recovery remain tracked in the acceptance matrix
below.

Notebook comparisons show source, outputs, cell details and notebook metadata.
Show unchanged cells to inspect them, and use the page controls to reach any
cell or long text/output page. Outputs are displayed as text; comparison does
not execute notebook code. Cancel stops the current read or comparison, and
Retry starts it again. Read and parse failures stay visible.

Structured notebook comparison supports nbformat 4, with a 16 MiB combined
input limit and 100,000 combined cells. A file beyond either limit reports an
error instead of comparing truncated content. Open or materialize the files to
inspect their complete content. Other format and transfer qualification remains
tracked in [the large-file acceptance matrix](docs/large-file-support.md).

## Bundled Git and licenses

Git 2.56.1 runs as a separate executable under [GPLv2](https://github.com/git/git/blob/v2.56.1/COPYING).
Crab remains Apache-2.0. Each distribution contains Git's license, the complete
upstream source archive, and the script that compiles and installs it. On
Windows the same directory contains the notices and sources for BusyBox,
zlib and libcurl. See the [rebuild instructions](scripts/git-runtime.md).

- On macOS, choose **Show Package Contents** on Crab.app and open
  `Contents/Resources/agent/git/`.
- On Windows and Linux, open `resources/agent/git/` inside the installation.
  For an AppImage, use `--appimage-extract` and open the extracted directory.

Git LFS has its own `git-lfs-LICENSE.md` beside its executable. SSH remotes
use the host SSH client. The AppImage needs system libcurl, zlib and trusted
CA certificates. SSH workspaces continue to use Git on the remote host.

## Build

Requirements: Node 22.12+ within 22.x, npm, Rust 1.97+, Git, and the native C/C++ toolchain used
by Cargo and Electron native modules. Build each OS and architecture on its
native runner. The desktop CLI enables NFS and the release provider/workflow
features; it does not require a FUSE driver.
Build in a path without spaces for upstream Git's Makefile. Windows CI uses
Visual Studio 2022 with the C++ desktop workload and MSYS2 UCRT64 for Git.
Install the MSYS2 packages listed in the [native workflow](../../.github/workflows/desktop.yml).
Set `MSYS2_LOCATION` if MSYS2 is installed outside its default location.
Native installation rebuilds node-pty from source on macOS because its prebuilt
spawn helper lacks executable permissions. The matching helper must be executable
in development and in the packaged application.

The desktop uses Electron 45 and its embedded Node 24 runtime. Electron downloads
on first use rather than through its package's install hook. macOS packages
require macOS 13 or later; this requirement comes from Electron's application
metadata. Native CLI/sidecar runtime qualification is separate from GUI support.

On macOS, mount the Workspace volume and give the **Codex process running the
commands** access to it. Each checkout needs its own Cargo target directory.
From the repository root:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-eace"
mkdir -p "$CARGO_TARGET_DIR"
cd packages/desktop
nvm use
npm ci
npm run build
npm run start
```

Use a distinct target directory when building a different checkout. Do not use
an in-checkout Cargo `target/` directory. Hosted CI uses its isolated runner
scratch directory instead of the developer's Workspace volume.

`build:agent` builds and stages the complete Rust runtime in
`resources/native/<os>-<arch>/`. The build verifies the pinned source archives before
compiling Git, then checks the HTTPS helper, shell and local cloning in
isolation. Packaging verifies the Git tree including the sources, build
script and notices against the staged manifest. The build also downloads the pinned
[Git LFS release](https://github.com/git-lfs/git-lfs/releases/tag/v3.8.1) and
its license, verifies their SHA-256 hashes, and stages both in that directory.
`build:renderer` emits `dist/` and
`build:electron` emits `dist-electron/`. `build` runs all three.
On Linux and macOS, `build:agent` also exports checksummed CLI/agent release
assets under `release/remote-runtime/`. The release assembler requires every
supported SSH target and verifies both binaries against their descriptor.

Run `npm run build:agent -- --test` after building the runtime. It sets
`CRAB_BIN` to the built CLI; worktree tests invoke that real binary.

Linux GNU builds run the native compiler and tests in
`scripts/linux-native.Dockerfile` through Docker unless the host already has
glibc 2.28 and GCC 14 or newer. The image uses AlmaLinux 8,
GCC Toolset 14, and the pinned Rust toolchain; its Cargo cache and artifacts stay
in the checkout's external target directory. Staging rejects binaries requiring newer
glibc/GCC runtime symbols or external OpenSSL. `node scripts/qualify-linux-runtime.mjs`
then exercises the real CLI and sidecar repository writes/reads on AlmaLinux 8,
Debian 12, and Amazon Linux 2023. This gate covers the GNU native payload;
Alpine/musl and Electron/native Node modules need separate qualification.

Launch the sidecar with `--log-json` for headless qualification. This makes
stderr emit one structured tracing event per line and keeps stdout available
for the usual NDJSON-RPC frames. `CRAB_DESKTOP_LOG` selects tracing targets
and levels. For CDN reads, include `crab_sdk::cdn::read_target=debug` and
`crab_storage::cdn::transfer=debug` in the filter.
The sidecar's `--cdn-build-info` command reports its compiled source, target,
profile, features, and CDN policy without opening user settings. Set `GIT_SHA`
to the full checkout commit before building a local qualification candidate.

The desktop logo comes from `packages/web/crab.optimized.svg`. Run
`npm run build:icons` after changing it; this requires `rsvg-convert` and uses
macOS `iconutil` to regenerate the checked-in `.icns` file.

For live renderer development, run `npm run build:agent` once, then `npm run dev`.
This compiles the Electron entry point and starts Vite and Electron together.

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
`build:electron` verifies the daemon entry.
Packaged SSH connections resolve the exact application version and server target
from official Crab release assets. The resolver verifies the paired CLI/sidecar
before atomically publishing its device cache; missing or invalid assets fail
visibly. Development connections use the matching native build directory.
Connecting with agent deployment enabled verifies and atomically installs that
pair under the remote user's `.crab/desktop/runtimes/`, then negotiates the real
native methods before reporting the connection ready. Each native process owns
its private index; disconnect waits for its cleanup acknowledgement.

The `Desktop v2` GitHub Actions workflow builds macOS arm64/x64, Linux x64, and
Windows x64 artifacts. Pull requests build unsigned installers and test the
unpacked application from the same build. The Crab release workflow calls it
again for the tagged source. All release channels, including alpha, require
signed and notarized macOS builds and a signed Windows installer. `scripts/package.mjs` selects the matching update channel for all
packaging commands. Publication runs only through the release workflow.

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
signed release on macOS before automatic installation can work. Local unsigned
builds can check the release feed but cannot verify macOS update installation.

## Desktop updates

The app checks [Crab's open-source releases](https://github.com/crabbuild/crab/releases).
Desktop updates require Electron's platform metadata (`latest-mac.yml`,
`latest.yml`, or `latest-linux*.yml`) and the installers referenced by it. CLI
archives are not desktop updates. A release without desktop metadata displays a
short informational notice and a link to releases; network or malformed metadata
errors display a concise failure. Detailed diagnostics stay in the updater log.

Every packaged build, including `package:dir`, includes `app-update.yml` and
checks the same GitHub release feed. Installer builds also generate matching
`latest*.yml` files beside the installers. The release workflow verifies their
versions and hashes, combines both macOS architectures into `latest-mac.yml`,
and publishes them with the desktop installers and `SHA256SUMS-desktop.txt` in
the same release as the CLI. Prereleases use their own `alpha*.yml`, `beta*.yml`,
or `rc*.yml` channels;
alpha releases do not replace stable downloads or update Homebrew. The
version-bump script accepts versions such as `2.0.0-alpha.1` and updates the
desktop package,
lockfile, and agent along with the other shipped products. Public update checks
do not require a GitHub authentication token. Existing CLI-only releases remain
unchanged; desktop updates become available from a subsequent Crab release.

The Linux channel includes both AppImage and DEB updates. Installing a DEB
update can require an administrator authorization prompt.

## Built-in storage authentication

Open **Settings → Storage & Cache → Storage connections**. Add a named connection,
choose its provider, enter credentials, and select **Test connection**. The test
performs one real, read-only bucket/container listing with a 30-second deadline;
it reports provider failures without retrying and verifies read/list access,
not write permission. Ordinary data operations retain retries. Save the
connection, then choose **Use connection** for the open repository. Clone and Crab
setup use the same picker and connection test. Saving, editing and forgetting
connections work before native construction, including while login-shell
discovery is blocked or a startup prerequisite fails. Repairing the prerequisite
allows native operations to retry in the running app. CLI launch preparation
shares the asynchronous shell environment and remains cancellable.

| Provider | Built-in credentials | Repository URL |
| --- | --- | --- |
| AWS / S3-compatible, including R2 and MinIO | Access key, secret key, optional session token; signing region and optional endpoint | `s3://bucket/repository` or `crab://bucket/repository` |
| Google Cloud Storage | Service-account JSON; Signed authentication tokens refresh through the provider | `gs://bucket/repository` or `crab://bucket/repository` |
| Azure Blob | Storage account plus account key **or** SAS query string | `az://account/container/repository` or `crab://container/repository` |

Credentials are encrypted with Electron's OS-backed `safeStorage` in the app's
user-data directory. Only metadata and a connection ID return to the renderer.
The OS keyring must be available; Linux's plaintext `basic_text` backend is
refused. Listing connection metadata initializes the keyring only when an
encrypted vault must be read. Repositories using environment credentials can
retry transfers without initializing an unused keyring.
Unsaved form values clear on save, cancel, or provider change. Credentials
never belong in repository URLs. Connections and local checkout selections
survive restart; cloning records the selection for the destination checkout.
Two endpoints with the same bucket name retain separate identities.

The selected connection supplies explicit SDK credentials and an isolated CLI
subprocess environment. It does not change global shell credentials. Repository
URLs must match its provider and bucket/container. **Forget** closes bound remote
SDK sessions and leaves an actionable missing-connection state; choose another
connection or explicitly select **Use default credentials**. Reconnect failures
never silently revert to the previous identity. To rotate credentials, add a new
connection, select it, then forget the old connection.

Default credentials retain the core environment chain. Use a configured
`crab://` remote with `CRAB_STORAGE_PROVIDER` and the provider's environment
credentials. Explicit core auth policy, including OIDC, remains authoritative;
saved static credentials do not bypass it. Local connections are device-local
and are never forwarded to SSH hosts. Forge tokens remain separate. Re-enter legacy desktop cloud-keychain credentials
in the connection form; v1 `.crab/config.toml` is no longer read. Repository
configuration uses v2 `crab.toml`.

Remote browsing reads `[[cdn]]` bindings from the user Crab configuration
at `~/.config/crab/config.toml` when it opens a repository. A binding must
match the repository prefix and native S3, GCS, or Azure origin. For a
`crab://` URL with default credentials, `[auth].storage_provider` selects the
provider when set. Azure also takes its account from
`[auth.azure].storage_account` or `AZURE_STORAGE_ACCOUNT_NAME`.

For a private export, select **Use default credentials** and sign in through
the configured Crab Auth issuer. Set `approval_sha256` in the private binding
to the reviewed digest pinned in the issuer. A sidecar built with
`provider-cdn-qualification` obtains the viewer grant and keeps it in memory.
Default builds use the authorized origin. An approved public export can use
the selected connection's native credentials. Set the receipt's absolute
`path` and publisher-reported `sha256` in the public binding's
`publication` field.

## Checks

Run `npm run build:agent` first so JavaScript subprocess tests use the matching
staged v2 CLI. Tests run under Electron to match the installed native-module ABI.
For manual checks with an unoptimized Rust sidecar on macOS, launch with
`RUST_MIN_STACK=8388608` to avoid a worker stack overflow during repository open.

```bash
npm run typecheck
npm run test:build
npm test -- --maxWorkers 2
cargo test -p crab-desktop-agent --locked
npm run package:dir
npm run test:e2e-smoke
```

Keep `CARGO_TARGET_DIR` set for all Cargo invocations. Run broad tests, packaged
smoke, and cross-platform qualification in CI or a dedicated test environment.
The packaged smoke opens a real Git repository through the real v2 sidecar and
checks renderer-visible repository state. The Rust browse tests also exercise a
native v2 object-store snapshot against an isolated S3-compatible fixture. Set
`CRAB_SDK_TEST_S3_BUCKET` and provider environment variables to enable the
packaged add/push/reconstruction/clone/hydrate test. The fixture must own its
credentials, bucket, cache, and user-data directory.

On Linux, macOS ARM and Windows, `python3 scripts/qualify-v2.py` starts an owned native
RustFS fixture and runs the native tests and packaged smoke against the same
bundled CLI. Set `CRAB_PACKAGED_APP` to qualify a package outside `release/`.
On Linux, run the command under `xvfb-run -a` when no display is available.
The runner uses the pinned RustFS release and verifies its archive checksum
before extraction; Intel macOS has no native asset in that release.

Windows daemon terminals use named pipes and the Windows command processor
when no shell executable is supplied. Live descriptor handoff and POSIX file
mode checks run on macOS and Linux. Windows still runs the common terminal
tests and packaged storage qualification.

Long Unix home paths use a bounded socket address in a private, user-owned
directory under `/tmp`. Daemon authentication and PID files retain their home
location; existing Unix addresses that fit the OS limit remain unchanged.

## v2 behavior

- Remote repository authority and verified content come from the current SDK;
  v1 manifests are not consulted as an alternate authority.
- Structured add and push consume the current CLI JSONL `type`/`data` contract.
  A flow completes only after a successful terminal result. Cancellation uses
  the same operation identity in the renderer and agent.
- Push UI reports the real publication operation. The v1 fourteen-step manifest
  pipeline is retired. Transfer totals absent from the v2 terminal contract
  remain unavailable, rather than displaying invented successful counts.
- Workflow parsing, graph construction, templates, and DVC conversion use
  `crab-workflow`; status, queue mutation, and execution use the bundled CLI.
  The editor Output panel retains the current run's command logs and stage
  events, and displays execution errors even when the CLI fails before a stage
  starts. Structured CLI stdout and live command logs on stderr stay separate.
  The workflow sidebar manages discoverable `crab.yaml` and `*.workflow.yaml`
  files. File dependencies follow declared artifact paths, including stages
  with explicit working directories. Foreach/matrix templates remain editable
  source nodes; the parser supplies expanded artifact edges and execution counts.
  Run All and Run Stage select actual expanded stage names. Template status
  aggregates every execution; skipped stages appear separately from completed ones.
  Arrange preserves dependency layers, Fit shows the graph, and Find stage zooms
  to readable detail. New nodes avoid existing manual positions.
  Edit YAML opens the working-tree file for iteration/axis changes and advanced
  settings. Visual saves retain defaults, policies, named groups and output
  metadata, validate through the runtime parser, and atomically replace the file.
  Invalid definitions remain accessible through Edit YAML; failed saves preserve
  the original file. Cancellation reserves the run identity before dispatch,
  requests shutdown through the shared process owner, and keeps controls locked
  until the native terminal response confirms cleanup. The UI reports Stopping
  while this work drains; it does not treat signal acknowledgement as completion.
- Renderer RPC waits for the native startup ping and surfaces startup errors.
- Dashboard and dataset metadata refresh after native repository recovery while
  retaining view controls and selection. The Datasets tab under Large Files
  supports read-only inspection before Crab storage setup; tracking and storage
  operations retain their setup requirement.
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

The Storage view reports local usage and the verified v2 capsule generation,
refs, capsules, and checkpoint state through the current CLI diagnostics. The
retired v1 physical-xorb listing is removed. Desktop reconstruction retains at
most 512 MiB per repository beneath the shared Crab cache root (`CRAB_CACHE_DIR`
or `~/.cache/crab`). Remote metadata browsing inherits the SDK's bounded raw-blob
read limits. SSH, previews, and
credentialed cloud workflows require their corresponding qualification evidence.

See [VALIDATION.md](VALIDATION.md) for local proof and remaining launch gates.

The Root2 native-reader change requires the matching installed CLI and sidecar.
After building/installing the candidate through `crab/Makefile`, qualify the
paired literal-report path explicitly:

```bash
CRAB_BIN="$(command -v crab)" CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery \
  cargo test -p crab-desktop-agent --locked --bin crab-desktop-agent \
  repository::content::tests::paired_cli_preserves_literal_report_metadata_reads_and_materialization_boundary \
  -j2 -- --ignored --exact
```

This checks list/stat and working/committed reads through the real protocol2
child with a captured literal catalog: exact raw Git bytes and size remain
visible, and native materialization cannot replace the report. Its local
filesystem catalog fixture does not qualify S3, the complete Electron app,
kernel mounts, or other operating systems. Existing ignored native/LFS preview
and materialization tests must also use the matching `CRAB_BIN` when run.
