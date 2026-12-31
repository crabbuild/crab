# AGENTS.md

Telegraph style. Root rules apply throughout the repository. Read the nearest scoped `AGENTS.md` before subtree work.

## Start

- [Crab](https://crab.build) hosts Git repositories in object storage. Lead project overviews with Crab Server for managed Git services and enterprise teams. The independent Crab CLI also supports serverless Git remotes that access storage directly.
- Use only repository-relative references in replies, for example `cli/src/cmd/push.rs:42`.
- State important assumptions, clarify competing interpretations, and define how to verify the result. Search the repository before assuming functionality is missing.
- Match neighboring code. Avoid decorative dividers and task IDs in comments. Flag unrelated dead code and leave it in place.
- Read the nearest README, manifest, tests, and scoped guidance. Read [crates/AGENTS.md](crates/AGENTS.md) before working under `crates/`, `cli/` or `server/`.
- When adding an `AGENTS.md`, create a sibling `CLAUDE.md` symlink. Edit only `AGENTS.md`.

## Investigation and review

- For fixes and triage, explain current behavior using source, tests, and dependency contracts. Check upstream docs, source, or types for API behavior, defaults, errors, and timing.
- Read the whole changed function or module, its callers and callees, sibling implementations, tests, and relevant docs. If challenged, investigate the missing path before defending a conclusion.
- Before a PR verdict, map the change to its entry point, owning module, callers, callees, shared invariants, existing tests, and current behavior on `main`. If evidence is missing, report the gap and withhold the verdict.
- For a fix on one path, show why sibling paths are unaffected or name the follow-up work. In every review, explicitly ask whether the PR is the best fix.
- Verify live behavior when feasible. If a dependency is missing, use the relevant setup instructions below, retry once, and report the first actionable error if still blocked.

## Map

```text
.
├── Makefile           Workspace commands
├── scripts/           CI, release and qualification tooling
├── deploy/            Auth, cache, CDN and CLI deployment bundles
├── crab/              Engineering docs
├── server/            Crab Server, embedded UI integration and deployment
├── cli/               Crab CLI and Git remote helper
├── crates/            Shared Rust crates, other services and workspace tools
├── packages/web/      Next.js website and Fumadocs documentation
├── packages/desktop/  Electron desktop application and Rust sidecar
├── packages/ui/       React repository application served by crab-server
├── packages/workflow-results/  Shared Results contracts and models
├── diagram/           Architecture diagrams and rendered assets
└── .github/workflows/ CI, release, service, and evidence workflows
```

The [desktop application](packages/desktop/README.md) uses the Rust sidecar in
`packages/desktop/agent` for SDK reads and operations through the bundled CLI.
The Rust SDK is unpublished. See the [SDK README](crates/crab-sdk/README.md)
for installation and the [SDK design](crab/docs/architecture/crab-sdk.md) for
delivery gates. There is no Python SDK package.

## Architecture

### crab-server

- Start with the [server README](server/README.md) and [scoped instructions](server/AGENTS.md). The server owns sign-in, authorization, repository policy, catalog, Git publication, HTTP APIs, and the [embedded UI](packages/ui/README.md).
- Preserve standard Git and Git LFS access and the documented GitHub CLI (`gh`) workflows. Check client coverage in `server/docs/` before making compatibility claims.
- Hugging Face CLI (`hf`) access requires the optional Hub listener. Direct Crab CLI access to Crab Server is planned.
- CLI and server releases are independent. See [RELEASING.md](RELEASING.md) and [CELLAR.md](server/CELLAR.md) for publication gates.

### crab-cli (Rust CLI)

[`main.rs`](cli/src/main.rs) dispatches both `crab` and the `git-remote-crab` helper. Look in [`src/cmd/`](cli/src/cmd/) for command handlers.

### packages/web (Next.js)

- Edit Fumadocs content in `packages/web/content/docs/`. Never hand-edit generated files in `packages/web/.source/`.
- See the [web README](packages/web/README.md) and adjacent components for conventions. When collections or paths change, run `npx fumadocs-mdx` in `packages/web/` before typechecking and commit the generated files.

## Crates overview

Use the [workspace manifest](Cargo.toml) and individual manifests to check
dependency edges. Shared crates own reusable mechanics. Product crates own
policy and wiring. For example, the CLI and mounts both use `crab-read` for
reconstruction. Check all consumers before changing public types, feature
flags, serialized formats, storage layouts, or errors. Test the minimal and
affected feature sets.

| Area | Start here |
| --- | --- |
| Server | [`crab-server`](server/src/main.rs) for Git hosting and HTTP, [`crab-s3-gateway`](crates/crab-s3-gateway/) for the S3 protocol |
| Clients | [`crab-cli`](cli/src/main.rs) for commands and Git helper dispatch, [`crab-sdk`](crates/crab-sdk/) for the Rust API, [`crab-desktop-agent`](packages/desktop/agent/) for desktop RPC |
| Shared contracts and Git | [`crab-types`](crates/crab-types/) for shared data, [`crab-git`](crates/crab-git/) for Git mechanics and pointers, [`crab-diff`](crates/crab-diff/) for comparisons |
| File content | [`crab-storage`](crates/crab-storage/) for provider I/O and keys, [`crab-xet`](crates/crab-xet/) for chunks, xorbs and shards, [`crab-lfs`](crates/crab-lfs/) for LFS objects |
| Writes | [`crab-staging`](crates/crab-staging/) for unpublished bytes, [`crab-coordination`](crates/crab-coordination/) for locks, [`crab-metadata`](crates/crab-metadata/) for indexes and receipts, [`crab-write`](crates/crab-write/) for publication |
| Remote operations | [`crab-remote`](crates/crab-remote/) for operation lifetimes, [`crab-remote-git`](crates/crab-remote-git/) for packed Git objects, [`crab-read`](crates/crab-read/) for verified hydration |
| Caching | [`crab-cache`](crates/crab-cache/) for local caching and clients, [`crab-cache-store`](crates/crab-cache-store/) for read-through storage, [`crab-cache-server`](crates/crab-cache-server/) for the service |
| Credentials and protected pushes | [`crab-auth`](crates/crab-auth/) for credentials and scopes, [`crab-auth-store`](crates/crab-auth-store/) for storage access, [`crab-auth-server`](crates/crab-auth-server/) for protected receive and views |
| Filesystems and workflows | [`crab-vfs`](crates/crab-vfs/) for FUSE/NFS, [`crab-workflow`](crates/crab-workflow/) for pipelines and experiments |
| Workspace tools | [`crab-xtask`](crates/crab-xtask/) for layout and formatting |

## Design principles

- Fix the cause in the owning module. Keep refactors within scope and leave unrelated code and formatting alone.
- Solve observed failures with general product rules. Only hardcode names, IDs, or log phrases when they are part of an explicit contract.
- Keep old behavior only for an explicit user requirement, public API, configuration or data contract, tagged upgrade path, security or migration boundary, or dependency contract. Ask if the requirement is unclear.
- Only behavior reachable from a release Git tag has shipped. Cite the tag and contract for any legacy path. For fallbacks, describe the failure, removal plan, and why migration cannot solve it.
- Handle retired formats in `crab doctor` or migration code only. Prefer defaults, consolidated settings, or migration over new configuration or environment variables.

### Cloud cost

- Treat cloud cost as a design constraint. For features that change cloud usage, estimate cost per user action or background job at typical and large repository sizes. Factor in how often the work runs, including idle polling.
- Count object-store requests by operation (`GET`, `HEAD`, `LIST`, `PUT`, `DELETE`), including range reads, pagination and retries. Track bytes transferred and retained. Compare against the existing path or set a budget for a new operation.
- If a design exceeds its budget or scales with unrelated data, redesign before merging. For example, avoid a repository-wide scan or one `HEAD` per file to answer a single lookup. Prefer bounded lookups, batching or verified reuse. Parallelism alone does not reduce request counts.
- For cost-sensitive paths, report measured usage against the baseline or budget in the PR. Guard against regressions with a request-count test or benchmark. Preserve authorization, integrity and durability.

## Build and test

### Rust builds across worktrees

On the shared Mac, check the toolchain and volume before building.

```sh
cargo -V
df -h ~/.cargo/targets/ "$HOME/Workspace"
```

Expect [huacnlee/cargo](https://huacnlee.github.io/cargo/) and
`/Volumes/Workspace` for both paths. If the volume is unmounted, stop and
report. Every worktree shares `~/.cargo/targets/Crab-<hash>/`. Registry and
Git dependencies build under `~/.cargo/targets/shared-deps/` across projects.
Cargo manages both caches.

Keep builds and scratch outputs on the volume. Use `$HOME/Workspace` for
temporary checkouts and test data. Avoid the Mac's internal disk, including
`/tmp`, `/var`, their `/private` equivalents, and other paths under `$HOME`.

### One-time host setup

1. On a new shared Mac, install the [Cargo fork](https://huacnlee.github.io/cargo/).
2. With no builds running, link `~/.cargo/targets` to
   `/Volumes/Workspace/CrabBuild/cargo-targets`. Check the mount first.
   If the link already resolves there, skip this step. Preserve any existing
   directory or different link before changing it. For a fresh setup with
   no existing `targets` entry, run the following.

   ```sh
   mkdir -p /Volumes/Workspace/CrabBuild/cargo-targets
   ln -s /Volumes/Workspace/CrabBuild/cargo-targets ~/.cargo/targets
   ```

3. Merge the shared host settings into `~/.cargo/config.toml` and verify the
   volume with `df -h ~/.cargo/targets/`.

   ```toml
   [build]
   jobs = 4  # per Cargo process

   [build.gc]
   shared-max-size = "500 GiB"
   ```

### Per-checkout commands

- Run Cargo and Make without directory overrides. The fork ignores
  `CARGO_TARGET_DIR`, `--target-dir`, `build.target-dir` and `build.build-dir`
  with a warning.
- Binaries are still copied into the checkout's `./target`, the
  `target_directory` that `cargo metadata` reports. Put scratch and
  qualification checkouts under `$HOME/Workspace` so those copies stay on the
  volume. Before packaging, install, release, benchmark or smoke-test runs,
  check that scripts look for binaries there, not under `$CARGO_TARGET_DIR`.
- Keep build inputs compatible across worktrees so they reuse each other's
  builds: rustup's default toolchain (except documented MSRV checks),
  `--locked`, and the documented feature sets.
- Default to `cargo check` or `cargo clippy` (`-- -D warnings` for strict
  linting). Build or test only crates whose behavior needs proof. Use
  `cargo nextest run -p <crate> --locked` for focused tests and
  `cargo test --doc` for doctests. CI and Make use `cargo test`.
- No rust-analyzer, `cargo watch`, or `bacon` in agent worktrees.
- Never run a bare `cargo clean`: it deletes the build directory that every
  worktree shares, without waiting for builds that use it. Use
  `cargo clean -p <crate>` only when a task requires it. Check usage with
  `du -sh ~/.cargo/targets/*/` and `df -h "$HOME/Workspace"`.

For example, run these checks from the repository root for `crab-diff`.
Substitute the affected crate and repeat for direct consumers as needed.

```sh
cargo check -p crab-diff --locked
cargo clippy -p crab-diff --all-targets --locked -- -D warnings
cargo nextest run -p crab-diff --locked
cargo test -p crab-diff --doc --locked
```

## External checkouts

Repositories used for real-repository qualification also belong on the
mounted workspace volume, not in this checkout or on the main disk.

- Find repositories used to qualify Crab against real repositories under
  `$HOME/Workspace/Github` first. When a task genuinely requires a
  missing public repository, clone it under
  `$HOME/Workspace/Github/<owner>/<repository>`; do not clone
  qualification repositories into the Crab tree, `/tmp`, or another GitHub
  folder.
- Treat external qualification repositories as read-only inputs. Do not
  modify, update, reset, or clean an existing checkout unless the task
  explicitly requires it. Keep generated Crab artifacts outside their tracked
  source or remove only artifacts created by the current task.

## Commands

### Rust (crab-server)

Build the embedded UI before checking `crab-server`. The [build script](server/build.rs)
embeds the compiled assets. Rebuild after UI changes. Run from the repository root.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo check -p crab-server --locked
```

See the [server README](server/README.md) for source builds and local Compose setup.

### Rust (crab-cli)

Choose the relevant [Makefile](Makefile) target from the repository root.
Always use the install target to install the CLI and Git helper.

```sh
make check    # fast CLI compile check
make clippy   # strict CLI lint
make fmt      # workspace formatting
make test     # CLI suite and error_codes test
make install  # release binaries and git-remote-crab symlink
```

### packages/web

```sh
cd packages/web
npm ci
npm run dev                # local Next.js server
```

Run the web checks in CI order from `packages/web/`.

```sh
npm run typecheck
npm run lint
npm run test
npm run build
npm run check:links
```

### Cross-compilation

[Cross.toml](Cross.toml) configures `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu`, and `x86_64-pc-windows-gnu`. Linux targets
need `libfuse3-dev`.

## Code — General

- Code size matters. Prefer small clear code; maintainability includes not growing LOC without payoff.
- Prefer early returns over nested condition pyramids. Split code into gather → normalize → decide → act.
- Calls should be boring: complex decisions happen above; call args/object fields are names, literals, or simple property reads.
- Keep APIs narrow: export only current caller needs; keep types/helpers local by default.
- Return the smallest useful shape. Avoid broad result objects, flags, metadata unless callers use them.
- New helpers/files must pay rent immediately: fewer call paths, fewer concepts, or less repeated logic. No helpers for one-off compat, naming translation, or speculative resilience.
- Before adding helpers/files, check whether existing code can absorb the behavior with less new surface.
- Avoid adapter layers that only rename fields. Move real responsibility or leave code local.
- Refactors should delete about as much local complexity as they add. If LOC grows, the new ownership/API needs to clearly pay for it.
- For non-trivial refactors, check `git diff --numstat` before closeout. If non-test LOC grew, trim or explicitly justify.
- Prefer deleting branches, modes, adapters, and tests over preserving them. A refactor that adds a second path has probably failed unless the old path is a cited shipped contract.
- Tests alone do not make internals contracts. If compat stays, name the contract and migration/removal plan in code, test, or PR.
- Lean code is a goal. No internal shims, aliases, legacy names, broad fallbacks, or defensive branches just to reduce diff or handle unrealistic edge cases.
- Inline comments: preserve reviewer context at the code site. Required for non-obvious cross-path invariants, lifecycle ordering, ownership boundaries, cleanup/release coupling, fallback behavior, and intentional caller differences.
- Comment shape: 1-3 short lines; state why the branch/helper exists, what contract it protects, and the bad outcome if removed. No syntax narration, PR/user-specific lore, or obvious mechanics.
- Never add `any` or `@ts-nocheck`. Explain any intentional lint suppression.

## Rust quality and module layout

Split modules by responsibility. Avoid catch-all helpers and line-count targets.

| Module | Layout |
| --- | --- |
| Leaf | `feature.rs` with small unit tests inline |
| Leaf with substantial tests | `feature.rs` and sibling `feature_tests.rs` |
| Component with production submodules | `feature/mod.rs` and named child modules |

Never pair `feature.rs` with a `feature/` directory containing Rust files, even if it contains only tests. Run `cargo check-layout` to catch these conflicts and `src/` components without production children. It includes untracked, non-ignored sources.

Declare a sibling test suite as a private child of its leaf.

```rust
#[cfg(test)]
#[path = "feature_tests.rs"]
mod tests;
```

Components can keep unit tests in `feature/tests.rs` or `feature/tests/mod.rs`. Put public API integration tests in the crate's `tests/` directory. Use `tests/feature/main.rs` for a multi-file integration target.

- Prefer domain types and clear ownership. Validate untrusted input and return recoverable errors with context. Never silently default to success.
- Preserve public APIs, conditional compilation, embedded-file paths and source links when moving code.
- Run `cargo format` before committing for rustfmt and declaration spacing. Use `cargo format --check` to verify without writing.

## Code — Rust

- Rust 2024 edition, strict.
- **No `unwrap()` / `expect()` / `panic!` outside tests** — a panic in filter-process or FUSE corrupts the worktree.
- No `todo!()` / `unimplemented!()` on merged paths.
- Every `TODO` links to an issue: `// TODO(#123): reason`.
- Use the owning crate's typed `Result` and error type. The CLI uses `CrabError`. Extend errors with `thiserror`. No `anyhow`.
- Preserve source errors with `#[source]` / `#[from]`. Never stringify and discard.
- Prefer `?` for propagation; `match` only when handling variants differently.
- `tracing::error!` at the boundary, not every layer. Structured fields: `debug!(xorb_hash = %hash, "uploaded")`.
- Use Tokio only. Keep synchronous locks short and release guards before `.await`. Run blocking I/O in the owning execution domain. Use `spawn_blocking` for CPU-bound work. Preserve cancellation safety.
- Params: `&str` / `&[T]` / `&Path` unless storing. Return owned types from constructors.
- `Arc<T>` for shared state; `Arc<Mutex<T>>` only after proving `RwLock`/atomics won't do.
- Naming: `snake_case` modules, `CamelCase` types, `SCREAMING_SNAKE_CASE` constants. No `get_` prefix on accessors.
- Lints: prefer `#[expect(clippy::lint)]` over `#[allow(...)]`. See [clippy.toml](clippy.toml).
- No `unsafe` except FFI (FUSE, libgit2). Every `unsafe` block needs `// SAFETY:`.
- Use traits for behavior boundaries. Derive `Default` when all fields have sensible defaults.
- Prefer `From`/`Into`/`TryFrom`/`TryInto` over manual conversions. Prefer `Option<T>` over sentinel values.
- Prefer iterators and combinators over manual loops where clearer.
- Doc comments (`///`) for public APIs only: one-sentence summary, then preconditions/postconditions/error conditions. Skip examples for obvious functions.
- Use `#[must_use]` where return values matter.

## Code — TypeScript (Web)

- Default to Server Components. Use `"use client"` only for browser APIs, local state, event handlers, and client-side animations.
- Use `cn()` from `lib/utils.ts` for conditional class merging.
- shadcn/ui components in `components/ui/`. Marketing components in `components/marketing/`.
- SVG diagrams as React components in `app/diagrams/`. Use CSS custom properties for colors.
- Performance: LCP < 2.5s, CLS < 0.1. `loading="lazy"` on below-fold images. Explicit dimensions.
- Every marketing page needs at least one visual diagram.

## Tests

- Use `proptest` for properties, `cargo insta` for snapshots, and `#[tokio::test(flavor = "multi_thread")]` for concurrency. Run focused tests before broader suites.
- For web changes, run Vitest, typechecking, and lint. Include the build and link checks for docs or route changes.
- Name tests for observable behavior, for example `batch_remove_preserves_entries_for_non_deleted_xorbs`.
- One logical assertion per test. Clean timers/env/globals/mocks.
- Protect behavior and migration boundaries. Remove duplicate tests and tests for retired internals.
- Table-drive repetitive tests when it reduces code and keeps failure names clear.
- Do not edit baseline/inventory/ignore/snapshot/expected-failure files to silence checks without explicit approval.
- Fix the source of failures. Never weaken tests to make them pass.

## Invariants (Don't Break These)

1. All SlateDB instances closed on every exit path — leaks corrupt metadata.
2. Lock-then-push serialization per ref; every acquired lock is released.
3. GC never deletes referenced xorbs or anything inside the grace period.
4. Reconstruction is byte-identical to original or returns an error.
5. Staged xorbs must flush before publishing the corresponding Git refs.
6. Shard reconstruction terms must cover ALL chunks for a file.
7. Staging `chunks_for_file(file_hash)` returns all chunks for that file version.

## Validation

Require level 3 or higher before describing a feature as working.

| Level | Meaning |
|-------|---------|
| 0 | Code exists, compiles |
| 1 | Unit tests pass (mocked deps) |
| 2 | Integration wiring (real deps injected) |
| **3** | **E2E smoke: user action → real side effect → visible result** |
| 4 | Error paths work (failures shown in UI) |
| 5 | Production ready (perf, a11y, persistence) |

- Check for test-only wiring, unreachable side effects, optimistic UI updates that hide failures, and untested integration paths.
- Verify the touched behavior before handoff or push. Build before pushing changes that affect build output, packaging, or published surfaces.
- Run focused tests, lints, format checks, and type checks locally. Use CI or dedicated environments for full suites, live E2E, and cross-platform checks.
- Before landing on `main`, verify the original issue and run broader checks unless the scope is clearly narrow. Do not land related failures. Verify any claim of an unrelated failure on current `origin/main`.
- Report what passed, what failed, and what remains unverified. Explain blockers and flag any partial implementation.

## Security

- Never print secrets. Never commit real credentials, phone numbers, or live config.
- AWS creds for E2E in `.env` (gitignored). Source before S3 operations.
- Never `crab gc --scope=bucket` — bucket-wide GC touches other users' data.
- Dependency patches/overrides/vendor changes need explicit approval.
- Lockfiles are security surface: review `Cargo.lock`, `package-lock.json` changes.
- Never edit `node_modules`.

## Docs

Use **Crab** for the product, `crab-cli` and `crab-server` for Cargo packages,
and `crab` for the CLI command.

### Keep READMEs short

- Lead with purpose, prerequisites, the first useful action and how to verify it.
- Never add large blocks of prose. Use descriptive headings and short paragraphs with one idea each. Apply this rule to linked guides too.
- Link to the owning guide for detailed contracts, limits, recovery and edge cases. Update that guide when behavior changes instead of appending feature notes to the README.
- Keep warnings beside the affected step. State the risk before a destructive command.

### Choose the clearest format

| Content | Format |
| --- | --- |
| Procedure | Numbered steps in execution order, ending with the expected result |
| Choices, limits or ownership | Compact table with short cells |
| Commands or configuration | Short, language-tagged code fences. State the working directory and explain placeholders. |
| Directory tree, decision or short flow | ASCII in a narrow `text` fence |
| Calls between participants over time | Mermaid `sequenceDiagram` only. Keep participants and messages short. |
| Architecture with several components | Reuse an SVG when possible. Add meaningful alt text and label the relationships. |

For new contributors, trace one real action from entry point to observable
result. Link the owning source and a focused test. Define unfamiliar terms
where they first appear.

Use SVG or ASCII for architecture and flows. Reserve Mermaid for sequences.
For short flows in MDX, reuse [DocsPathDiagram](packages/web/components/docs/docs-path-diagram.tsx).
Avoid repeating the diagram in prose.
Follow existing conventions in `diagram/` and `packages/web/app/diagrams/`.

### Verify documentation

- Check commands, defaults, paths and configuration keys against source and tests. Update docs and comments with behavior and API changes.
- Preview rendered Markdown, including tables and code fences.
- Render SVGs and Mermaid. Check labels and arrows at reading width.
- After moving content, verify relative links, images and incoming heading links.
- For website changes, follow the [web checks](#packagesweb). Match adjacent blog posts and frontmatter in `packages/web/content/blog/`.
- Include relevant [published documentation](https://crab.build/docs) URLs in docs handoffs.

## Git

- Conventional-ish commits, concise, grouped.
- No merge commits on `main`. Rebase on latest `origin/main` before push.
- User says `commit`: your changes only. `commit all`: all changes in grouped chunks. `push`: may `git pull --rebase` first.
- User says `ship it`: commit intended changes, pull --rebase, push.
- Do not delete/rename unexpected files; ask if blocking, else ignore.
- After landing/ship final: include 2-5 sentence recap of what landed: behavior change, key files/surface, proof run.
