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
  [quickstart](crates/crab-server/deploy/README.md#try-a-published-image)
  anonymously from an empty directory. Only the newest numbered alpha can
  advance `:playground` after this check passes. The rolling tag points to
  the same Compose manifest as `:playground-<version>`. Beta, RC and older
  alpha rebuilds leave it unchanged. The same gates apply to
  \`:playground-team-<version>\` and \`:playground-team\`. The team package embeds
  only the reviewed local realm and theme files. Both rolling tags wait for
  anonymous startup and the team browser and Git checks across a restart.
- `.github/workflows/http-server-release.yml` handles `crab-server-v*` tags.
  Qualified server releases are disabled pending [native Cellar qualification](crates/crab-server/CELLAR.md).
  For isolated runner trials, [package and authenticate offline Actions media](crab/docs/architecture/crab-actions-runner.md#standalone-offline-installation).
  A CLI release does not require a server tag or a server version bump.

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
cd crab
make bump-set VERSION=1.2.3
```

Move the `CHANGELOG.md` entries from `Unreleased` into a dated `1.2.3` section.
Validate the metadata and release contracts:

```bash
cd crab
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
