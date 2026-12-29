# Releasing Crab

The CLI and repository HTTP server have separate release workflows.

- `.github/workflows/release.yml` publishes CLI archives from `v*` tags.
  The `crab-cli` package builds `crab`, which also runs as `git-remote-crab`.
  The archives include mount helpers. They do not include the HTTP server.
- `.github/workflows/container-images.yml` runs after a `v*` release is
  published. It pushes `ghcr.io/crabbuild/crab` from the release archives and,
  for prereleases only, an unqualified `ghcr.io/crabbuild/crab-server`
  evaluation image built from the tag. Run it manually with `tag` to retry.
  Starting with alpha.3, the prerelease workflow also publishes Crab Playground
  under `ghcr.io/crabbuild/crab-server:playground-<version>` after the server
  manifest is available. It pins the multi-platform digests and runs the
  [quickstart](server/deploy/README.md#try-a-published-image)
  anonymously from an empty directory. Only the newest numbered alpha can
  advance `:playground` after this check passes. The rolling tag points to
  the same Compose manifest as `:playground-<version>`. Beta, RC and older
  alpha rebuilds leave it unchanged. The same gates apply to
  \`:playground-team-<version>\` and \`:playground-team\`. The team package embeds
  only the reviewed local realm and theme files. Both rolling tags wait for
  anonymous startup, the Git, Data and AI browser walkthroughs on a fresh
  project and the team browser and Git checks across a restart. A failure
  leaves the previous rolling packages in place. After promotion, the workflow checks
  each rolling manifest against the versioned digest and resolves its images
  from an empty directory.
- `.github/workflows/http-server-release.yml` handles `crab-server-v*` tags.
  Qualified server releases are disabled pending [native Cellar qualification](server/CELLAR.md).
  For isolated runner trials, [package and authenticate offline Actions media](docs/architecture/crab-actions-runner.md#standalone-offline-installation).
  A CLI release does not require a server tag or a server version bump.

## Crab Actions staging media

Use a trusted Linux server build with its full commit in `GIT_SHA`. Keep public
release publication disabled during qualification. Choose the matching platform.

| Platform | Candidate | Build inputs |
| --- | --- | --- |
| `linux/amd64` | [Ubuntu 24.04 CI runner](server/examples/actions/ci.Dockerfile) | [Pinned tools](scripts/release/ci-amd64.sha256), Cargo and npm lockfiles, action archives |
| `linux/arm64` | [Debian smoke runner](server/examples/actions/Dockerfile) | Action archives |

1. Run **Crab Actions staging media** on the reviewed server revision.
   The manual workflow checks the runner, network fence and pinned inputs,
   rehearses signing with disposable keys and retains only the unsigned
   candidates for seven days. For a local CI build use native Linux AMD64,
   Docker Buildx with OCI export and a manifest-ID image store, Python 3.11+,
   Git, jq, curl, Cargo and npm. From the clean checkout root run

   ```sh
   platform=linux/amd64
   scripts/release/build-actions-media.sh "$(git rev-parse HEAD)" \
     "$(date -d '+14 days' +%s)" candidate --linux-ci
   ```

   The [offline check](scripts/release/check-actions-ci.sh) loads the exported
   runner and tests the toolchain, dependency installs and browser loopback as
   UID 65534. Expect a Chromium version and `candidate/media/catalog.json`.
   Rebuild on a lockfile or tool change. For the ARM64 smoke image, set
   `platform=linux/arm64` and omit `--linux-ci` on an ARM64 host.
2. Check the run's source, platform, image inputs, expiry and provenance.
   Record the approved catalog SHA-256 separately from the download.
   A digest alone cannot establish who built an image. Transfer the reviewed
   data files to an offline signer with OpenSSL 3 and Python 3.11+.
3. From a trusted checkout of the same commit on the signer, set `media`
   to the directory containing `catalog.json`, `digest` to the approved
   SHA-256 and the key paths to distinct offline Ed25519 private keys.
   Use a new output directory.

   ```sh
   python3 -B scripts/release/sign_actions.py "$media" \
     --source "$(git rev-parse HEAD)" --platform "$platform" --sha256 "$digest" \
     --release-key "$release_key" --installer-key "$installer_key" \
     --output dist-actions > receipt.json
   ```

4. Retain the receipt. Deliver only `crab-actions.pyz`, `installer.sig` and
   `media.tar` from `dist-actions`. Distribute the two public keys separately.
   Follow [offline installation](docs/architecture/crab-actions-runner.md#standalone-offline-installation)
   and compare the installed catalog and image IDs with the receipt.
   The signed catalog expires 14 days after the CI build. Drain, replace
   the media and reapprove plans before expiry.

## Crab Agent staging media

The [manual workflow](.github/workflows/agent-media.yml) stages the Linux
ARM64 Pi worker separately from the server and sandbox images. It does
not publish a release. Keep production signing keys off builders and
serving hosts.

1. Run **Crab Agent staging media** on the reviewed server commit.
   The workflow verifies the pinned Node archive, tests Pi, compares two
   offline builds and rehearses signing and installation with a disposable
   key. Download the unsigned `worker.json` and `worker.tar` within seven days.
2. Review the source, tool schemas, Node and locked dependencies. Independently
   [prepare the worker](crates/crab-server/CELLAR.md#install-the-agent-worker-offline)
   from the same commit and toolchain. Compare both files byte for byte.
   Record the approved `worker.json` SHA-256 separately. A hash supplied by
   the candidate alone cannot establish approval.
3. On the offline signer use a trusted checkout of that commit, Git,
   Python 3.9+ and OpenSSL 3. Set `CANDIDATE` to the unsigned directory,
   `DIGEST` to the approved manifest SHA-256, `RELEASE_KEY` to the offline
   Ed25519 private key path and `PUBLIC_KEY` to the independently trusted
   PEM public key path. Use a fresh distribution directory and receipt.

   ```sh
   python3 -IB crab/scripts/release/agent_worker.py sign \
     --media "$CANDIDATE" --source "$(git rev-parse HEAD)" --sha256 "$DIGEST" \
     --release-key "$RELEASE_KEY" --key "$PUBLIC_KEY" \
     --output dist-agent > agent-receipt.json
   ```

4. Retain the receipt with the source, platform, protocol and SHA-256
   digests of the manifest, archive and DER public key. The signer
   checks the staged archive and reconstructs the
   manifest from Git before using the signing key. It verifies the new
   signature before exposing the directory. Deliver only `worker.json`,
   `worker.tar` and `worker.sig` from `dist-agent`. Supply the public key
   separately and [verify the installation](crates/crab-server/CELLAR.md#install-the-agent-worker-offline)
   as the serving account before enabling execution.

The steps below apply to the CLI. Local release tooling only builds artifacts.

## CLI release contract

- Use an annotated tag reachable from `main`. Stable tags use `vMAJOR.MINOR.PATCH`.
  Prereleases add a suffix such as `-alpha.1`, `-beta.1`, or `-rc.1`.
- The `crab-cli`, auth-server, cache-server, and desktop agent manifests,
  their `Cargo.lock` entries, the desktop npm package and lockfile,
  the tag, and the dated `CHANGELOG.md` section carry the same version.
- The release workflow builds six native archives: ARM64 and x86_64 for macOS,
  Linux, and Windows. It executes the packaged CLI, validates archive layouts,
  generates `SHA256SUMS.txt`, and records build-provenance attestations.
- Desktop installers are signed. A stable release fails without the signing
  secrets. A prerelease publishes without installers until they are configured.
- Self-contained RustFS, native workflow, NFS feature, partial-clone, rollback,
  and Git compatibility gates must pass before publication.
- Retained enterprise, native NFS, and live AWS/cross-platform evidence are
  opt-in gates. Enable them with the corresponding workflow-dispatch input or
  repository variable when a release claims those environments.
- GitHub releases and their assets are immutable after publication. A failed
  run may replace its incomplete draft, but it cannot replace a published
  release.

## Prepare a release

Create a release branch from current `main`, then run:

```bash
make bump-set VERSION=1.2.3
```

Move the `CHANGELOG.md` entries from `Unreleased` into a dated `1.2.3` section.
Validate the metadata and release contracts:

```bash
make release-metadata-check
make release-archive-contents-check
```

Run the normal Rust, architecture, and web checks for the touched surfaces.
Merge the release change through the usual pull-request process.

## Publish

From an up-to-date, clean `main`, create and push the annotated tag:

```bash
git pull --rebase origin main
git tag -a v1.2.3 -m "Release Crab v1.2.3"
git push origin v1.2.3
```

Do not create the GitHub release manually. The tag starts the release workflow,
which publishes to `crabbuild/crab` and updates Homebrew when
`TAP_GITHUB_TOKEN` is configured.

For a failed run, fix the cause without moving or recreating the tag, merge the
fix to `main`, and publish a new version. If the failure was transient and the
tagged source needs no change, rerun the failed workflow from GitHub Actions or
dispatch it with `make release` while checked out at the tagged version.

## Verify

Download the release into a new directory, verify every checksum, and execute
the platform binary. GitHub provenance can be checked with:

```bash
gh release verify v1.2.3 --repo crabbuild/crab
gh attestation verify crab-linux-x86_64.tar.gz --repo crabbuild/crab
```

Confirm that the release is marked latest and immutable, the public installers
resolve the new tag, and `crab upgrade` installs the new version from an older
installation.
