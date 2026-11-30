# AGENTS.md

Telegraph style. Root rules apply throughout the repository. Read the nearest scoped `AGENTS.md` before subtree work.

## Start

- Repo: [Crab](https://crab.build) monorepo — serverless Git remote helper. Repositories live in cloud object storage (S3/GCS/Azure), with no Crab data server.
- Replies: repo-root-relative refs only: `crab/src/cmd/push.rs:42`. No absolute paths, no `~/`.
- Fix/triage answers need source, tests, current behavior, and dependency contract proof.
- Reviews/answers: high confidence required. Default to exhaustive relevant codebase search/read, including callers, callees, siblings, tests, docs, and upstream/dependency contracts before verdict. Diff-only review is insufficient.
- Review default: read the whole changed function/module plus callers, callees, sibling implementations, adjacent tests, scoped docs before saying `good`, `bad`, `best fix`, or `proof sufficient`. If challenged, keep reading first; do not defend the earlier verdict until the missing path is checked.
- Before a PR verdict, build a small evidence map: changed surface, entry point, owner boundary, at least one caller and callee, sibling surfaces that share the invariant, existing tests, and current `main` behavior. If any cell is missing, say the gap instead of concluding.
- One-sided fixes need sibling-surface proof, an explanation for why siblings are unaffected, or explicit follow-up work.
- Every PR review must explicitly ask whether the PR is the best fix, not merely a plausible fix.
- Dependency-backed behavior: read upstream docs/source/types first. No API/default/error/timing guesses.
- Missing deps: `make install` (Rust), `npm install` (TS/JS), retry once, then report first actionable error.
- Live-verify when feasible. Never print secrets or AWS creds.
- New `AGENTS.md`: add sibling `CLAUDE.md` symlink; edit `AGENTS.md` only.

## Map

```
CrabBuild/
├── crab/              Rust CLI, remote helper, and product/server composition
├── crates/            Shared Rust contracts, data plane, storage, and orchestration
├── packages/web/      Next.js marketing site and Fumadocs documentation
├── packages/desktop/ Electron desktop application and Rust sidecar
├── packages/ui/      React repository application served by crab-server
├── diagram/           Architecture diagrams and rendered assets
├── .github/workflows/ CI, release, service, and evidence workflows
├── .agent/            Repository-local agent workflows
├── .claude/           Repository-local Claude commands and skills
└── .codex/            Repository-local Codex skills
```

Cargo workspace: 26 members — 24 crates under `crates/`, `crab`, and
`packages/desktop/agent`.
`crates/crab-sdk` is an unpublished SDK under construction; its delivery gates
live in `crab/docs/architecture/crab-sdk.md`. The desktop application lives under `packages/desktop/`; its Rust sidecar
composes native v2 SDK reads and the bundled CLI. There is no Python package.

## Architecture

### crates (Shared Rust Libraries)

- Scoped guide and subsystem map: `crates/AGENTS.md`.
- Layers: shared contracts → Git/Xet/storage mechanics → metadata/staging/coordination → read/cache/auth/VFS/workflow → server and product composition.
- Low-level crates own reusable contracts and mechanics. Product wiring stays in binaries and product crates; server crates are top-level composition boundaries.
- Public types, feature flags, serialized formats, storage layouts, and errors are cross-crate contracts. Search all consumers before changing them.

### crab (Rust CLI)

- Entry: `crab/src/main.rs` — dual-mode: `git-remote-crab` remote helper + `crab` CLI.
- Subcommands: `crab/src/cmd/` (add, clone, push, hydrate, dehydrate, gc, fsck, mount, status, doctor, and other CLI commands).
- Product modules under `crab/src/` cover command policy, chunking/deduplication, storage, metadata, coordination, Git integration, cache, LFS, auth/read/hydration, tiering/replication, import, and xorb optimization. Reusable contracts and mechanics belong in `crates/`.
- Stack: Rust 2024, tokio, `object_store`, `thiserror`, `tracing`, Blake3.

### packages/web (Next.js)

- Marketing site + Fumadocs documentation. Hosted at crab.build.
- Stack: Next.js 16 (Turbopack), React 19, Tailwind v4, Fumadocs, and shadcn/ui.
- Docs: source content lives under `packages/web/content/docs/`; generated Fumadocs output under `packages/web/.source/` is not hand-edited.
- Follow `AGENTS.md` and adjacent docs/components for web guidance.

### Design Principles

- Fix shape: default to clean bounded refactor, not smallest patch. Move ownership to the right boundary; delete stale abstractions, duplicate policy, dead branches, wrappers, fallback stacks.
- Fix observed local failures with generic product rules; do not hardcode names, ids, log phrases, or user examples in prod code unless they are an explicit contract.
- Compatibility is opt-in. "Shipped" means reachable from a release Git tag; main/GitHub/PR/unreleased code is not shipped.
- Refactor default: one canonical path. Delete the old path unless user explicitly wants compat or the shipped public contract is obvious and cited.
- Config/env surface bar is high. Before adding a config option or env var, first prove existing product behavior, defaults, or doctor migration cannot solve it. Prefer removing or consolidating config/env options when touching these surfaces.
- Fallback is a product decision, not an implementation convenience. Before adding one, name the shipped contract, failure mode, removal plan, and why doctor cannot solve it. Otherwise delete it.
- Keep old behavior only for an explicit public API/config/data contract, tagged upgrade path, security/migration boundary, or dependency contract.
- If unsure, ask before preserving compat. Do not keep aliases, shims, fallback stacks, stale names, or obsolete tests just in case.

## Rust builds across worktrees

Many agents build at once, each in its own worktree, on one host: 12 cores,
32 GB RAM, 100 GB main disk. Most worktrees live on the main disk; all build
output lives on the mounted workspace volume, and compiled dependencies are
shared through sccache.

Host setup, once per machine (host-specific, so it lives in user config, not in
this repository):

```toml
# ~/.cargo/config.toml
[build]
# Relative to $HOME: sccache behind the filter below.
rustc-wrapper = ".cargo/sccache-rustc"
# One intermediate directory per checkout, keyed by workspace path.
build-dir = "/Volumes/Workspace/crabbuild-target/build/{workspace-path-hash}"
# sccache cannot cache incremental crates; incremental/ is ~40% of a test build.
incremental = false
# Per Cargo process: about cores / concurrent agents. RAM is the tighter limit.
jobs = 4
```

```bash
#!/bin/bash
# ~/.cargo/sccache-rustc (executable): sccache keys free of checkout paths.
# sccache hashes every CARGO_* variable; these only steer Cargo's directories,
# profiles, and terminal, and Cargo passes their effect to rustc as flags.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR \
  CARGO_INCREMENTAL CARGO_BUILD_INCREMENTAL ${!CARGO_PROFILE_*} ${!CARGO_TERM_*}
name= extra= types= root= prev=
for arg; do
  case $prev in
    --crate-name) name=$arg ;;
    --crate-type) types=$types$arg, ;;
    -C) case $arg in extra-filename=*) extra=${arg#*=} ;; esac ;;
  esac
  case $arg in *.rs) root=${root:-$arg} ;; esac
  prev=$arg
done
# A proc-macro dylib's install name is its absolute path, and sccache hashes the
# dylib into every user's key. Proc macros are never cached and load by path.
if [ "$types" = proc-macro, ]; then
  set -- "$@" -C "link-arg=-Wl,-install_name,@rpath/lib$name$extra.dylib"
fi
# A dependency that compiles an OUT_DIR file (named in its source or passed by
# its build script) records that build-dir path in its metadata. It misses
# anyway, since sccache hashes the path; remapping it makes the output, and so
# every crate built on it, identical across checkouts.
case $root in /*)
  if [ -n "${OUT_DIR:-}" ] && { [[ $(env) == *"=$OUT_DIR/"* ]] ||
    grep -rqs --include='*.rs' --exclude=build.rs -e OUT_DIR "${root%/*}"; }; then
    set -- "$@" --remap-path-prefix "$OUT_DIR=/cargo-out-dir/$name$extra"
  fi ;;
esac
exec /opt/homebrew/bin/sccache "$@"
```

sccache (`~/Library/Application Support/Mozilla.sccache/config`): `[cache.disk]`
with `dir = "/Volumes/Workspace/sccache"` and `size = 32212254720` (30 GiB).
Changes apply after the sccache server restarts.

- Prefix every Cargo command, including Make targets, with the checkout's
  target directory, named once and kept:
  `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main` for the primary
  checkout, `crab-<worktree-name>` for a worktree. It receives final artifacts
  (binaries, uplifted libraries, docs) off the main disk, and tests and scripts
  read it at runtime as volume scratch space. Intermediates stay in the
  checkout's build dir, which every target directory of that checkout reuses:
  `cargo metadata --format-version 1 --no-deps | jq -r .build_directory`.
- The wrapper keeps `CARGO_TARGET_DIR`, `CARGO_BUILD_BUILD_DIR`,
  `CARGO_INCREMENTAL`, `CARGO_PROFILE_*`, and `CARGO_TERM_*` out of sccache
  keys. Every other `CARGO_*` variable and every rustc flag still splits the
  cache: pass one-off settings as flags (`-j`, `--config`); lint with
  `cargo clippy ... -- -D warnings`, never `RUSTFLAGS=-Dwarnings`.
- Keep the build shape shared: rustup's default toolchain (no `+toolchain`,
  `rustup update`, or `rustup default`, except a documented MSRV check),
  `--locked`, and the feature sets the docs name. Each extra toolchain, flag,
  or feature set compiles another copy of every dependency it touches.
- Default to `cargo check` or `cargo clippy` (no codegen, no linking). Build or
  test only crates whose behavior needs proof. For test runs,
  `cargo nextest run -p <crate> --locked` is faster; doctests still need
  `cargo test --doc`, and `cargo test` remains the CI and Make contract.
- No rust-analyzer, `cargo watch`, or `bacon` in agent worktrees.
- Make and script targets read final binaries from `CARGO_TARGET_DIR`. Before
  packaging, install, release, benchmark, or smoke-test targets, inspect how
  they locate artifacts; never let one trigger a second build silently.
- Never share a build or target directory between concurrent checkouts or
  repositories: Cargo's lock serializes the builds and feature sets thrash.
- sccache never caches build scripts or proc macros, and dependencies that
  read `OUT_DIR` (`serde_core`, `serde`, `thiserror`, ...) miss in every
  checkout, so a new worktree's first build still compiles those. Before its
  first build, seed its build dir from an idle checkout on the same base; an
  APFS clone takes no space until either side changes. Then clean the
  workspace crates: their build scripts record absolute paths into the source
  checkout, such as its `.git` and `packages/ui/dist`. Only workspace crates
  rebuild:

  ```bash
  src=$(cargo metadata --format-version 1 --no-deps --manifest-path <idle-checkout>/Cargo.toml | jq -r .build_directory)
  dst=$(cargo metadata --format-version 1 --no-deps | jq -r .build_directory)
  [ -e "$dst" ] || { mkdir -p "${dst%/*}" && cp -c -R "$src" "$dst" && cargo clean --workspace; }
  ```

- Removing a worktree: from inside it, with its `CARGO_TARGET_DIR` set,
  `cargo metadata --format-version 1 --no-deps | jq -r '.build_directory, .target_directory' | xargs rm -rf`,
  then `git worktree remove`. Never delete another checkout's build or target
  directory; run `cargo clean` only when the task requires it.
- If `/Volumes/Workspace` is not mounted, Cargo cannot create the build dir:
  stop and report; never move builds to the main disk.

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

### Rust (crab)

```bash
cd crab
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make install  # release binaries + install + git-remote-crab symlink
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make test     # full cargo test + error_codes test
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make clippy   # lint
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make fmt      # format
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make check    # fast compile check
```

**Never** `cargo install` or manually copy binaries. Always `make install`.

### packages/web

```bash
cd packages/web
npm install
npm run dev                # next dev --turbopack
npm run build              # next build
npm run typecheck          # tsc --noEmit
npm run lint               # eslint
npm run test               # vitest --run
npm run check:links        # docs/link validation
```

### Cross-compilation

`Cross.toml` at workspace root. Targets: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-gnu`. Linux targets need `libfuse3-dev`.

## Code — Rust

- Rust 2024 edition, strict. `cargo fmt` before every commit.
- **No `unwrap()` / `expect()` / `panic!` outside tests** — a panic in filter-process or FUSE corrupts the worktree.
- No `todo!()` / `unimplemented!()` on merged paths.
- Every `TODO` links to an issue: `// TODO(#123): reason`.
- Errors: `Result<T, CrabError>` via crate alias. Extend with `thiserror`. No `anyhow`.
- Preserve source errors with `#[source]` / `#[from]`. Never stringify and discard.
- Prefer `?` for propagation; `match` only when handling variants differently.
- `tracing::error!` at the boundary, not every layer. Structured fields: `debug!(xorb_hash = %hash, "uploaded")`.
- Async: `tokio` only. No `std::sync::Mutex` across `.await`. `spawn_blocking` for CPU-bound work. Cancel-safety matters.
- Params: `&str` / `&[T]` / `&Path` unless storing. Return owned types from constructors.
- `Arc<T>` for shared state; `Arc<Mutex<T>>` only after proving `RwLock`/atomics won't do.
- Naming: `snake_case` modules, `CamelCase` types, `SCREAMING` constants. No `get_` prefix on accessors.
- Lints: prefer `#[expect(clippy::lint)]` over `#[allow(...)]`. See `clippy.toml`.
- No `unsafe` except FFI (FUSE, libgit2). Every `unsafe` block needs `// SAFETY:`.
- Use traits for behavior boundaries. Derive `Default` when all fields have sensible defaults.
- Prefer `From`/`Into`/`TryFrom`/`TryInto` over manual conversions. Prefer `Option<T>` over sentinel values.
- Prefer guard clauses (early returns) over nested `if` blocks. Prefer iterators/combinators over manual loops.
- **No banner/separator comments.** No decorative dividers like `// ── Section ───`. Normal `//` comments explain *why*, not *what*.
- No spec/task IDs in code comments. No requirement IDs, task numbers, or property numbers.
- Doc comments (`///`) for public APIs only: one-sentence summary, then preconditions/postconditions/error conditions. Skip examples for obvious functions.
- Keep public API surfaces small. Use `#[must_use]` where return values matter.

## Code — TypeScript (Web)

- Default to Server Components. `"use client"` only for scroll listeners, hover, animation, forms, browser APIs.
- Use `cn()` from `lib/utils.ts` for conditional class merging.
- shadcn/ui components in `components/ui/`. Marketing components in `components/marketing/`.
- SVG diagrams as React components in `app/diagrams/`. Use CSS custom properties for colors.
- Performance: LCP < 2.5s, CLS < 0.1. `loading="lazy"` on below-fold images. Explicit dimensions.
- Every marketing page needs at least one visual diagram.
- Follow `AGENTS.md` and adjacent components for visual identity, component patterns, and docs conventions.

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
- Split files around ~700 LOC when clarity/testability improves.

## Tests

- **Rust**: `cd crab && CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-main make test`. Property tests with `proptest`. Snapshot tests with `cargo insta`. `#[tokio::test(flavor = "multi_thread")]` for concurrency.
- **Web**: `cd packages/web && npm run test` (Vitest); also run `npm run typecheck` and `npm run lint`, plus `npm run check:links` for docs/link changes.
- Name the property, not the requirement: `batch_remove_preserves_entries_for_non_deleted_xorbs`.
- One logical assertion per test. Clean timers/env/globals/mocks.
- Tests prove behavior/regressions, not every internal branch.
- Tests are welcome, but review them before landing for duplication and value. Delete useless tests, such as assertions for behavior or paths just removed.
- Tests protect canonical behavior and migration boundaries, not obsolete internals. Delete tests for removed fallback paths instead of updating them.
- Table-drive repetitive tests when it reduces code and keeps failure names clear.
- Do not edit baseline/inventory/ignore/snapshot/expected-failure files to silence checks without explicit approval.

## Invariants (Don't Break These)

1. All SlateDB instances closed on every exit path — leaks corrupt metadata.
2. Lock-then-push serialization per ref; every acquired lock is released.
3. GC never deletes referenced xorbs or anything inside the grace period.
4. Reconstruction is byte-identical to original or returns an error.
5. Staged xorbs must flush before any bundle push.
6. Shard reconstruction terms must cover ALL chunks for a file.
7. Staging `chunks_for_file(file_hash)` returns all chunks for that file version.

## Methodology

- **Think before coding.** State assumptions. If multiple interpretations exist, present them.
- **Simplicity first.** No features beyond what was asked. No speculative abstractions. If 200 lines could be 50, rewrite.
- **Surgical changes.** Don't "improve" adjacent code. Match existing style. Every changed line traces to the request.
- **Goal-driven execution.** Transform tasks into verifiable goals. Define success criteria. Loop until verified.
- **Search before assuming.** Search the codebase before assuming functionality is missing.
- **Documentation with code.** Documentation and comments must be kept up-to-date with code changes. Docs change with behavior/API.

## Feature Validation

A feature is only "working" if Level 3+ is achieved:

| Level | Meaning |
|-------|---------|
| 0 | Code exists, compiles |
| 1 | Unit tests pass (mocked deps) |
| 2 | Integration wiring (real deps injected) |
| **3** | **E2E smoke: user action → real side effect → visible result** |
| 4 | Error paths work (failures shown in UI) |
| 5 | Production ready (perf, a11y, persistence) |

Watch for: test-only wiring, unreachable side effects, optimistic UI lies, missing failure states, and integration paths that are never exercised.

## Validation

- Before handoff/push: prove touched surface. Before landing to `main`: issue proof plus appropriate full/broad proof unless scope is clearly narrow.
- Small/narrow tests, lints, format checks, and type probes are fine locally.
- Full suites, broad changed gates, E2E/live/cross-OS proof: use CI or dedicated test environment.
- If proof is blocked, say exactly what is missing and why.
- Do not land related failing format/lint/type/build/tests. If unrelated on latest `origin/main`, say so with scoped proof.
- Build before push when build output, packaging, or published surfaces can change.

## Security

- Never commit real credentials, phone numbers, or live config.
- AWS creds for E2E in `.env` (gitignored). Source before S3 operations.
- Never `crab gc --scope=bucket` — bucket-wide GC touches other users' data.
- Dependency patches/overrides/vendor changes need explicit approval.
- Lockfiles are security surface: review `Cargo.lock`, `package-lock.json` changes.
- Never edit `node_modules`.

## Docs

- Product name: **Crab**. CLI/package/path/config: `crab`.
- Blog: `packages/web/content/blog/`; follow adjacent posts and their frontmatter.
- SVG diagrams: `diagram/` and `packages/web/app/diagrams/`; follow nearby diagram components and existing rendering conventions.
- Docs change with behavior/API changes.
- Docs final answers: include relevant `https://crab.build/docs/...` URL(s) when applicable.

## Git

- Conventional-ish commits, concise, grouped.
- No merge commits on `main`. Rebase on latest `origin/main` before push.
- User says `commit`: your changes only. `commit all`: all changes in grouped chunks. `push`: may `git pull --rebase` first.
- User says `ship it`: commit intended changes, pull --rebase, push.
- Do not delete/rename unexpected files; ask if blocking, else ignore.
- After landing/ship final: include 2-5 sentence recap of what landed: behavior change, key files/surface, proof run.

## Do Not

- Modify tests to make them pass — fix the source code instead.
- Create stub/partial implementations without flagging them as such.
- Add features beyond what was asked. No speculative abstractions.
- "Improve" adjacent code, comments, or formatting that isn't part of the request.
- Remove pre-existing dead code unless asked — mention it instead.
- Add `any` or `@ts-nocheck` in TypeScript. Lint suppressions only intentional + explained.
- Hardcode names, ids, or log phrases in prod code unless they are an explicit contract.
- Add runtime shims, aliases, or fallback readers for legacy/retired shapes. Doctor/migration code only.

## Scoped Guidance

- `crates/`: read `crates/AGENTS.md` before changing shared crates.
- `crab/`, `packages/web/`, and `diagram/`: no additional tracked scoped `AGENTS.md`; inspect the nearest README, manifest, docs, tests, and neighboring implementations.
- Repository-local agent workflows and task-specific skills live in `.agent/`, `.claude/`, and `.codex/`.
