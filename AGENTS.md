# Working on Crab

These rules apply throughout the repository. Read the nearest scoped
`AGENTS.md` before editing a subtree. Keep `CLAUDE.md` as a sibling symlink
to `AGENTS.md`. Use repository-relative paths in replies.

## Where to start

Lead project overviews with [Crab Server](crates/crab-server/README.md).
It hosts Git repositories in object storage and owns sign-in, permissions,
repository policy, Git publication, HTTP APIs, and the [web UI](packages/ui/README.md).
Check the [client guides](crates/crab-server/docs/README.md) for supported
Git, Git LFS, and GitHub CLI workflows. The Hugging Face CLI requires the
optional Hub listener.

The [Crab CLI](crates/crab-cli/README.md) provides a serverless remote through
`crab` and `git-remote-crab`. It accesses storage directly. Direct access to
Crab Server is planned. The [release workflows](RELEASING.md) are independent.

- [Crate map](crates/AGENTS.md) covers shared Rust libraries and ownership.
- [Desktop](packages/desktop/README.md) contains Electron and its Rust sidecar.
- [Website](packages/web/README.md) covers crab.build and the published docs.
- `crab/` contains the Makefile, scripts, deployments, and engineering docs.

## Making changes

- Trace the entry point, callers, implementation, related paths, and tests.
  Check dependency source or documentation before relying on its behavior.
- Fix the cause in the owning module. Keep product policy in product crates.
  Keep changes focused and avoid speculative options, wrappers, and fallbacks.
- Check all consumers of public APIs, feature flags, errors, and stored formats.
  Preserve tagged release contracts or document an explicit migration.
- Update docs with behavior changes. Edit MDX under `packages/web/content/docs/`.
  Run `npx fumadocs-mdx` from `packages/web/` when collections or paths change.
  Commit generated output without editing `.source/` by hand.
- For reviews, compare with current `main`, check whether the change is the
  best fix across affected paths, and identify any gaps in the evidence.

## Data integrity and security

- Close every SlateDB instance on all exits. Serialize pushes per ref and
  release every acquired lock, including on cancellation.
- Flush staged xorbs before publication. Staging and shard reconstruction
  must cover every chunk of the selected file version. Return exact bytes or an error.
- Protect referenced objects and the GC grace period. Never run `crab gc --scope=bucket`.
- Bound storage work to the operation. For cost-sensitive changes, measure
  request counts, retries, and bytes at typical and large repository sizes.
  Add a request-count test or benchmark to catch regressions.
- Never log or commit secrets, personal data, or live configuration.
  Review lockfile changes. Get approval for dependency patches, overrides,
  or vendoring. Never edit `node_modules`.

## Rust quality and module layout

- Use the owning crate's typed errors and preserve sources. No `unwrap()`,
  `expect()`, or `panic!()` outside tests. Keep unsafe code at FFI boundaries
  and document its safety conditions.
- Use Tokio, keep blocking work off async workers, and release synchronous
  locks before `.await`. Handle cancellation and cleanup explicitly.
- Use `feature.rs` for a leaf and `feature/mod.rs` for a component with
  production children. Put larger leaf tests in a sibling `feature_tests.rs`
  loaded with `#[cfg(test)]` and `#[path]`. Never pair `feature.rs` with
  Rust files under `feature/`. Run `cargo check-layout` after moves.

## Build and test

On the shared Mac, confirm `df -h ~/.cargo/targets/ "$HOME/Workspace"` shows
`/Volumes/Workspace`. Stop if it is unmounted. Keep scratch files and test
checkouts on that volume. Use existing repositories under `$HOME/Workspace/Github`
as read-only inputs. The Cargo fork shares build artifacts across worktrees
and copies binaries into the checkout's `target/`. Run Cargo and Make without
target overrides. Never run bare `cargo clean` or background build watchers.

- **Rust** — Use the default toolchain and `--locked`. Run `cargo check -p <crate> --locked`
  and focused `cargo nextest run -p <crate> --locked` tests. Use `cargo format`
  before committing and `cargo format --check` to verify.
- **Server** — Build the embedded UI first with `npm ci --prefix packages/ui`
  and `npm run build --prefix packages/ui` from the repository root.
- **CLI** — Use `make install` in `crab/` to install the CLI and Git helper.
- **Website** — In `packages/web/`, run `npm ci`, then `npm run typecheck`,
  `npm run lint`, `npm run test`, `npm run build`, and `npm run check:links`.
  Prefer Server Components. Avoid `any` and `@ts-nocheck`.

## Before pushing

- Test changed behavior and failure paths. Never weaken tests or change
  baselines, snapshots, inventories, or exclusions to silence failures.
- Verify user-facing features through a real action and visible result.
  Use CI or a dedicated environment for broad, live, and cross-platform tests.
  Report what passed, what failed, and what remains unverified.
- Review the diff, preserve unrelated work, and commit only intended changes.
  Rebase on the latest `origin/main` before pushing. Keep `main` linear.
