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

- [Desktop](packages/desktop/README.md) contains Electron and its Rust sidecar.
- [Website](packages/web/README.md) covers crab.build and the published docs.
- `crab/` contains the Makefile, scripts, deployments, and engineering docs.

## Crates overview

Read [crates/AGENTS.md](crates/AGENTS.md) for ownership rules. Check the
[workspace manifest](Cargo.toml) and each crate's manifest for dependencies.

| Area | Start here |
| --- | --- |
| Server | [`crab-server`](crates/crab-server/src/main.rs) for Git hosting and HTTP, [`crab-s3-gateway`](crates/crab-s3-gateway/) for the S3 protocol |
| Clients | [`crab-cli`](crates/crab-cli/src/main.rs) for commands and Git helper dispatch, [`crab-sdk`](crates/crab-sdk/) for the Rust API, [`crab-desktop-agent`](packages/desktop/agent/) for desktop RPC |
| Shared contracts and Git | [`crab-types`](crates/crab-types/) for shared data, [`crab-git`](crates/crab-git/) for Git mechanics and pointers, [`crab-diff`](crates/crab-diff/) for comparisons |
| File content | [`crab-storage`](crates/crab-storage/) for provider I/O and keys, [`crab-xet`](crates/crab-xet/) for chunks, xorbs and shards, [`crab-lfs`](crates/crab-lfs/) for LFS objects |
| Writes | [`crab-staging`](crates/crab-staging/) for unpublished bytes, [`crab-coordination`](crates/crab-coordination/) for locks, [`crab-metadata`](crates/crab-metadata/) for indexes and receipts, [`crab-write`](crates/crab-write/) for publication |
| Remote operations | [`crab-remote`](crates/crab-remote/) for operation lifetimes, [`crab-remote-git`](crates/crab-remote-git/) for packed Git objects, [`crab-read`](crates/crab-read/) for verified hydration |
| Caching | [`crab-cache`](crates/crab-cache/) for local caching and clients, [`crab-cache-store`](crates/crab-cache-store/) for read-through storage, [`crab-cache-server`](crates/crab-cache-server/) for the service |
| Credentials and protected pushes | [`crab-auth`](crates/crab-auth/) for credentials and scopes, [`crab-auth-store`](crates/crab-auth-store/) for storage access, [`crab-auth-server`](crates/crab-auth-server/) for protected receive and views |
| Filesystems and workflows | [`crab-vfs`](crates/crab-vfs/) for FUSE/NFS, [`crab-workflow`](crates/crab-workflow/) for pipelines and experiments |
| Workspace tools | [`crab-xtask`](crates/crab-xtask/) for layout and formatting |

## Design principles

- Trace the entry point, callers, implementation, sibling paths, and tests.
  Check dependency source or documentation before relying on its behavior.
- Fix the cause in the owning module. Keep product policy at the edges and
  share mechanics. For example, mount and CLI reads should both use
  `crab-read` for reconstruction.
- Prefer one implementation. Check existing behavior before adding a helper,
  setting, or fallback. Keep unrelated refactors out of the change.
- Check consumers of APIs, errors, feature flags, storage keys, and serialized
  formats. Preserve tagged contracts or document an explicit migration.
  Test minimal and affected feature sets when changing feature boundaries.
- Bound storage work to the operation. Measure requests, retries, and bytes
  at typical and large repository sizes. Protect cost-sensitive paths with a
  request-count test or benchmark.

## Code style and patterns

- Match nearby code. Validate inputs early, use guard clauses, and separate
  decisions from I/O. Prefer named domain types over lists of boolean flags.
- Keep helpers private until another caller needs them. Explain non-obvious
  ordering, ownership, and cleanup in short comments. Skip decorative dividers.
- Name tests for observable behavior. Cover failures as well as success.
  Use table-driven cases for repeated inputs and clean up fixtures and mocks.
- In TypeScript, avoid `any` and `@ts-nocheck`. In `packages/web/`, default to
  Server Components and isolate browser interactions in client components.
  Reuse `components/ui/` and `cn()` for conditional classes.

## Rust quality and module layout

- Use Rust 2024, narrow visibility, and borrowed inputs such as `&Path` and
  `&str` unless ownership is needed. Use `?` and the crate's typed errors.
  Preserve sources with `#[source]` or `#[from]`. Log once at the boundary
  with structured `tracing` fields.
- No `unwrap()`, `expect()`, or `panic!()` outside tests. Restrict unsafe code
  to FFI and document each unsafe block with a `SAFETY:` comment.
- Use Tokio. Move blocking work off async workers, release synchronous locks
  before `.await`, and handle cancellation on every cleanup path.
- Use `feature.rs` for a leaf and `feature/mod.rs` for a component with
  production children. Never pair `feature.rs` with Rust files under `feature/`.
  Keep small tests inline and public API integration tests under `tests/`.
  For a larger leaf suite, declare a private test module in `feature.rs`.

```rust
#[cfg(test)]
#[path = "feature_tests.rs"]
mod tests;
```

## Data integrity and security

- Close every SlateDB instance on all exits. Serialize pushes per ref and
  release every acquired lock, including on cancellation.
- Flush staged xorbs before publication. Staging and shard reconstruction
  must cover every chunk of the selected file version. Return exact bytes or an error.
- Protect referenced objects and the GC grace period. Never run `crab gc --scope=bucket`.
- Never log or commit secrets, personal data, or live configuration.
  Review lockfile changes. Get approval for dependency patches, overrides,
  or vendoring. Never edit `node_modules`.

## Build and test

### Rust builds across worktrees

On the shared Mac, check the toolchain and mounted volume before building.

```sh
cargo -V
df -h ~/.cargo/targets/ "$HOME/Workspace"
```

Expect the [huacnlee Cargo fork](https://huacnlee.github.io/cargo/) and
`/Volumes/Workspace` for both paths. Stop if the volume is unmounted.
`~/.cargo/targets` links to `/Volumes/Workspace/CrabBuild/cargo-targets`.
Worktrees share the `Crab-<hash>/` build directory. Projects reuse dependencies
under `shared-deps/`.
Keep scratch files on the volume, including temporary build and test output.

On this host, omit `CARGO_TARGET_DIR`, `--target-dir`, and Cargo target or
build directory overrides when running Cargo and Make. The fork copies binaries into
the checkout's `target/`. Check `target_directory` in
`cargo metadata --locked --no-deps --format-version 1` before packaging.
Never run bare `cargo clean` because it clears shared builds. If cleanup is
necessary, scope it to a package with `cargo clean -p <crate>`. Avoid background
builds from rust-analyzer, `cargo watch`, or `bacon` in agent worktrees.

### Per-checkout commands

Run from the repository root. Use rustup's default toolchain and `--locked`
unless testing the minimum Rust version. The example below checks the comparison crate.
Substitute the affected package and repeat for its direct consumers.

```sh
cargo check -p crab-diff --locked
cargo clippy -p crab-diff --all-targets --locked -- -D warnings
cargo nextest run -p crab-diff --locked
cargo test -p crab-diff --doc --locked
```

- **Server** — [The build script](crates/crab-server/build.rs) embeds the UI.
  Run `npm ci --prefix packages/ui` and `npm run build --prefix packages/ui`
  before `cargo check -p crab-server --locked`. Rebuild after UI changes.
- **CLI** — Use `cargo check -p crab-cli --locked` for a quick check.
  Use `make -C crab install` to install the CLI and Git helper.
  `make -C crab test` runs the CLI suite.
- **Website** — In `packages/web/`, run `npm ci`, then `npm run typecheck`,
  `npm run lint`, `npm run test`, `npm run build`, and `npm run check:links`.
  Edit MDX under `content/docs/`. When collections or paths change, run
  `npx fumadocs-mdx` before typechecking. Commit the generated files without
  editing `.source/` by hand.

### External checkouts

For tests against real repositories, look under `$HOME/Workspace/Github` first.
Clone a missing public repository only when needed, into
`$HOME/Workspace/Github/<owner>/<repository>`. Treat existing checkouts as
read-only inputs. Do not pull, reset, clean, or modify them without an explicit
request. Run write tests in a disposable copy under `$HOME/Workspace` and
keep reports and generated artifacts outside the source checkout.

## Before pushing

- Run `cargo check-layout` after moving Rust modules. Run `cargo format` before
  committing and `cargo format --check` to verify. Review `git diff --check`.
- Update documentation with behavior changes. Never weaken tests or change
  baselines, snapshots, inventories, or exclusions to silence failures.
- Verify user-facing features through a real action and visible result.
  Use CI or a dedicated environment for broad, live, and cross-platform tests.
  Report what passed, what failed, and what remains unverified.
- In reviews, compare with current `main`, assess whether the change is the
  best fix across affected paths, and identify gaps in the evidence.
- Preserve unrelated work and commit only intended changes. Rebase on the
  latest `origin/main` before pushing. Keep `main` linear.
