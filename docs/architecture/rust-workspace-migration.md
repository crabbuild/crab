# Rust workspace migration plan

Proposed for Crab Server and Crab CLI. Keep one root Cargo workspace and
lockfile, independent releases and the existing executables. The directory
moves clarify ownership. Smaller compilation and test targets should shorten
the edit loop. Measure those changes separately.

## Destination

Paths below are relative to the repository root. Move the whole product
directory so its tests, examples, build script and documentation travel together.

| Current path | Destination | Responsibility |
| --- | --- | --- |
| `crates/crab-server/` | `server/` | Server composition, configuration, deployment and product docs |
| `crates/crab-cli/` | `cli/` | CLI, Git helper, packaging inputs and product docs |
| `crab/Makefile` | `Makefile` | Workspace commands run from the repository root |
| `crab/scripts/` | `scripts/` | CI, release, validation and end-to-end tooling |
| `crab/deploy/` | `deploy/` | Existing auth, cache, CDN and CLI deployment bundles |
| `crab/docs/` | `docs/` | Engineering guides, decisions, measurements and evidence |

Keep shared libraries and the other services in `crates/`. Leave `packages/`,
`diagram/` and the isolated Lance reader workspace intact. The reader moves
with the server to `server/lance-reader/`. Leave user data under `.crab/` alone.

## Establish a baseline

1. Record the revision, toolchain, host, feature set, Cargo profile and cache
   state. Follow the [workspace build instructions](../../AGENTS.md#build-and-test)
   and build the embedded UI once. Use a disposable checkout for edits.
2. Time a no-op, a private one-line change in the dataset feature parser,
   a server handler change and a test-only edit. Repeat each warm case five
   times, alternating the edit and its reversal. Record medians, ranges,
   peak memory and Cargo units rebuilt. Report scheduler waits separately.
3. Record the time to first CI failure or passing focused result, full CI
   duration and which packages a reviewer needs to inspect. Repeat after the
   moves and after each extraction on comparable hardware.

Use these commands from the root for the server baseline. Measure full test
compilation separately from executing the selected tests.

```sh
cargo check --locked -p crab-server --lib --timings
cargo test --locked -p crab-server --lib --no-run --timings
cargo nextest run --locked -p crab-server --lib api::datasets::index::features
cargo build --locked -p crab-server --bin crab-server --timings
```

### Comparison point

At `382629d3b07`, locked Cargo metadata lists 27 workspace packages with
187 dependency declarations between members, counting dev and target-specific
entries. Compare names, versions, target names, features and dependency kinds
by package name, ignoring checkout paths. Keep the CLI, auth server, cache
server and desktop agent at the same release version in their manifests and
lockfile. Check the [release workflow](../../.github/workflows/release.yml)
and [server image build](../../server/deploy/Dockerfile)
separately.

[Historical CI run 51746992097](https://github.com/crabbuild/crab/actions/runs/51746992097)
took 4 h 19 min including queue time. The Rust job ran for 2 h 20 min 31 s.
That workflow predates the runner changes. Collect fresh warm timings when
the shared build queue clears before attributing a speedup to extraction.

## Move one ownership boundary per pull request

Land in order. Keep each rename and its callers in the same PR. Separate
mechanical moves from source changes in the diff. Preserve package names,
versions, features, binary names, stored data and release tags.

At each step, review the rename summary and remaining old paths. Update
workflow triggers, Docker allowlists, architecture checks, instructions and
source links alongside their owners. Check all workspace image builders, even
those building a different package. Each needs the workspace member manifests.
Run `cargo metadata --locked --no-deps --format-version 1`, compare declared
workspace dependencies by package name, and run layout, formatting and relevant CI checks.
Revert the affected PR before starting a dependent move if verification fails.

### 1. Protect CI coverage

Test the [CI classifier](../../.github/workflows/rust.yml) with the old
and proposed paths, including mixed docs and Rust changes. Check workflow
triggers separately. Capture the workspace package list, dependency edges and
release inputs. Verify a missed product change fails the classification test.

### 2. Move Crab Server

Move to `server/`. Update workspace paths, UI and lockfile lookup, shared
build metadata, Lance source imports, Compose, Docker and Cell runtime scans.
Carry over applicable rules from `crates/AGENTS.md`.

Build the UI and server. Check default and CDN builds, build the Lance reader,
then run the [Playground smoke test](../../server/deploy/smoke-quickstart.sh)
against the local image. Verify Git push, clone, Git LFS and persistence.

### 3. Move Crab CLI

Move to `cli/`. Update release manifest readers, Make targets, desktop
packaging, tests, scripts and SDK workflow filters. Fix test helpers that
walk two levels up from the package manifest. Preserve CLI-specific guidance.

Run CLI checks, staged installation and archive checks. Verify the Git helper
with a local remote round trip and confirm Desktop discovers the CLI.

### 4. Move the Makefile and scripts together

Both use paths relative to their working directory. Switch callers from
`make -C crab` to root `make`. Fix Python module names, parent-directory
lookups, shell working directories and artifact paths.

Run `make architecture-check`, script tests and packaging self-tests from
a clean checkout. Confirm outputs land in the intended directories.

### 5. Move deployment bundles

Move the four bundles to `deploy/`. Fix build contexts, Docker copies,
relative includes and release jobs. Keep server deployment under
`server/deploy/`. Build affected images, validate manifests and run local
service smoke checks.

### 6. Move engineering docs and retire the old directory

Move to `docs/`, including this plan. Update generators, JSON checks and CI
filters. Verify Markdown links, generated Git and SDK capability pages and
CLI schema tests. Preserve historical evidence. Confirm no live tooling
depends on the old directory.

#### Preserve the failover report contract

CLI tag `v2.0.0-alpha.4` emits and validates the literal
`crab/docs/design/replica-active-active-failover.md` in
`data.automation_policy.adr`. Keep that value stable in the
[replica command](../../cli/src/cmd/replica.rs) and test a
report from the tagged version. Link readers to the moved decision document
in the current guide. Review any change to the serialized identifier separately.

## Focused development

Run from the repository root to include staged, unstaged and new non-ignored files.
The first command tests private libraries without building either product.
The second checks affected applications. Build the [embedded UI](../../server/README.md#from-source)
first for a server check.

```sh
python3 scripts/check_affected.py test
python3 scripts/check_affected.py check
```

For committed changes only, append `--base "$(git merge-base origin/main HEAD)"` to either command.

The [selector](../../scripts/check_affected.py) follows reverse Cargo dependencies,
including optional and test dependencies. SQL and schemas belong to their
nearest crate. UI inputs select the server. Unknown paths and workspace changes
select all packages. CI keeps the full workspace checks.

## Extract and measure

1. Register each new package in the [root manifest](../../Cargo.toml)
   when it has a caller. Use short directories under `server/crates/` and
   `cli/crates/`, package names like `crab-server-dataset-schema` and
   `publish = false`. Enforce private dependency direction in the
   [architecture checks](../../scripts/check-architecture-gates.py).
   Shared crates cannot depend on product internals. Private crates cannot
   depend on the parent application or the other product.
2. Pilot the [dataset schema parser](../../server/crates/dataset-schema/src/lib.rs)
   with its [existing tests](../../server/crates/dataset-schema/src/tests.rs).
   Keep HTTP, Cell jobs and storage outside it. Verify both Data Studio and
   Hugging Face consumers. Compare the same edit in the leaf and full server.
3. Add a focused CI job for changed crates and affected consumers. Include
   non-Rust inputs such as UI assets, SQL and schemas. Retain full required
   checks. Confirm a failing leaf test reports before full server compilation
   finishes and a shared-crate change still exercises both products.
4. Use a provisional target of halving median warm edit-to-test time for the
   pilot. Require a focused build without Node or the server test harness
   and investigate any repeatable full-build regression. Review the timing
   report before adding more crates.
5. Select the next extraction using measured build costs and change frequency.
   Candidates include GraphQL execution and Iceberg metadata. For larger
   domains, narrow dependencies on `Server` first. Keep authorization,
   transaction boundaries, command IDs, replay order and Git publication
   intact. Preserve request budgets and verify cross-domain behavior.
6. Evaluate CLI-private crates against CLI measurements independently.
   Finish when common changes have a focused check, test command and clear
   reviewer scope. Record results and update the owning guides.
