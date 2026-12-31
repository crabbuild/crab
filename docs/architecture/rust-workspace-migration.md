# Rust workspace migration plan

Crab Server and Crab CLI share one root Cargo workspace and lockfile.
They retain independent releases and their existing executables. The directory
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

Use these commands from the root at `3319ad4aefb` for the server baseline. Measure full test
compilation separately from executing the selected tests.

```sh
cargo check --locked -p crab-server --lib --timings
cargo test --locked -p crab-server --lib --no-run --timings
cargo nextest run --locked -p crab-server --lib api::datasets::index::convert
cargo build --locked -p crab-server --bin crab-server --timings
```

### Repeat a warm edit on the current workspace

From a disposable checkout on macOS or Linux, build the UI once for server
targets. The [runner](../../scripts/measure_rust_edit.py) warms Cargo, then
times five runs with the same arguments. Put runner options before the Cargo
action. Omit `--edit` for a no-op control.

```sh
python3 scripts/measure_rust_edit.py check -p crab-server --lib -j1
python3 scripts/measure_rust_edit.py --edit server/crates/sql-protocol/src/lib.rs 250_000 250_000_usize test -p crab-server-sql-protocol --lib -j1
python3 scripts/measure_rust_edit.py --edit server/src/api/datasets/mod.rs 'usize = 16;' 'usize = 16_usize;' check -p crab-server --lib -j1
python3 scripts/measure_rust_edit.py test -p crab-server --lib --no-run -j1
python3 scripts/measure_rust_edit.py build -p crab-server --bin crab-server -j1
```

Choose a unique replacement with the same meaning in a clean, tracked Rust
file. The runner alternates the replacement and original bytes and restores
the file on exit. Keep the checkout idle. Capture stdout as JSON Lines.
Each sample includes elapsed seconds, peak process RSS in MiB, rebuilt
targets and any Cargo blocking messages. Check that the expected target
rebuilt. Compare uncontended samples separately. Wall time includes waits.
Use the Cargo timing reports for individual build units and retain the CI
job timestamps for time to first feedback and total duration.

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

From the repository root, run `python3 scripts/check_product_sources.py` for
the source check alone, or `make architecture-check` for all architecture gates.
The [source check](../../scripts/check_product_sources.py) traces Cargo targets
in both products and the standalone Lance workspace. It checks module files,
literal includes and manifest-relative embeds, including test and platform
branches. Register external Lance inputs in
[`LANCE_SOURCES`](../../scripts/check_affected.py) when adding or removing imports.

The check skips generated `OUT_DIR` inputs and the entry point and host staged
by the [Cellar adapter driver](../../server/tests/actions/qualify_cellar.py).
It does not expand macros or prove that a particular feature runs a test.
Keep the focused Cargo checks for the affected targets.

### Cell extraction checks

Keep native startup in [the runtime owner](../../server/src/cells/runtime.rs).
The [architecture gates](../../scripts/check-architecture-gates.py) scan both
`server/src` and `server/crates` for retired components and misplaced startup.
They inspect source text and Cargo metadata. Review indirect calls and
macro expansion separately.

Keep [record codecs](../../server/crates/cell-records/src/lib.rs) free of HTTP and UI
inputs. The `crab-server-cell-records` package may directly use
`bytes`, `serde`, `serde_json` and `thiserror`. Review additions across all
dependency kinds. Register each internal edge in the workspace policy.
Run `make architecture-check` from the repository root.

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

A server-only edit can select zero private tests. The runner reports the skip
and prints the affected application command. Compare Cargo durations in the
focused and application job summaries with the full workflow duration. Each
step measures its own Cargo invocation, excluding runner startup and UI setup.

## Private libraries

Run `cargo test --locked -p PACKAGE` from the repository root. Substitute a
package below. For example, a change to field validation starts in
[GraphQL](../../server/crates/graphql/src/lib.rs) and its [tests](../../server/crates/graphql/src/tests.rs).
Review the [GitHub endpoint](../../server/src/github/mod.rs) if resolver behavior changes.

| Package | Review here | Application still owns |
| --- | --- | --- |
| [`crab-server-actions-plan`](../../server/crates/actions-plan/src/lib.rs) | YAML, event patterns, schedules and matrices | Git ref validation, approval, catalog and run binding |
| [`crab-server-dataset-conversion`](../../server/crates/dataset-conversion/src/lib.rs) | Source limits, encodings and streaming text, CSV and JSON readers | Arrow, Parquet, SQLite and job lifecycle |
| [`crab-server-cell-application`](../../server/crates/cell-application/src/lib.rs) | Typed read and mutation contracts, invocation and outcomes | Concrete transactions, collision checks, dispatch and replay |
| [`crab-server-cell-client`](../../server/crates/cell-client/src/lib.rs) | Request bounds, typed receipts and retry eligibility | Admission, deadlines, queues and owner routing |
| [`crab-server-xet-index`](../../server/crates/xet-index/src/lib.rs) | Catalog publication, candidate sharing, placements and schema | Native transaction, node and budget enforcement |
| [`crab-server-cell-protocol`](../../server/crates/cell-protocol/src/lib.rs) | Addresses, operation IDs, request and reply envelopes | Handler registration and dispatch |
| [`crab-server-cell-records`](../../server/crates/cell-records/src/lib.rs) | Byte bounds, big-endian fields and optional tags | Repository-specific records and SQL rows |
| [`crab-server-dataset-filter`](../../server/crates/dataset-filter/src/lib.rs) | Viewer SQL, typed conditions, scalar keys and ordering | Schema lookup, HTTP errors and read budgets |
| [`crab-server-dataset-schema`](../../server/crates/dataset-schema/src/lib.rs) | YAML, JSON, Arrow features and labels | Data Studio indexing, Hub responses |
| [`crab-server-discussion-search`](../../server/crates/discussion-search/src/lib.rs) | Tokens, quoting, count and text predicates, list parameters, cursor validation and issue ordering SQL | Qualifier resolution, visibility, cursor scope and Cell transactions |
| [`crab-server-graphql`](../../server/crates/graphql/src/lib.rs) | Parsing, validation, budgets and execution | Schema, resolvers, authorization |
| [`crab-server-iceberg-metadata`](../../server/crates/iceberg-metadata/src/lib.rs) | Schema evolution, managed locations, requirements | REST errors, storage and Git commits |
| [`crab-server-query-placement`](../../server/crates/query-placement/src/lib.rs) | Scan width, slot assignment and join skew | Verified inputs, peer admission, scan mutation and recovery |
| [`crab-server-sql-protocol`](../../server/crates/sql-protocol/src/lib.rs) | Frames, plan types and limits | Worker launch and resource admission |
| [`crab-server-sql-worker`](../../server/crates/sql-worker/src/lib.rs) | DataFusion planning, execution and spill | Input selection, authorization and the child entry point |
| [`crab-cli-hosted-target`](../../cli/crates/hosted-target/src/lib.rs) | Host, explicit target and remote selection | Git processes, login state, output and error codes |

The [affected check](../../scripts/check_affected.py) selects the server
for all four new libraries. Schema edits also select conversion tests.
Protocol edits select placement and worker tests alongside protocol tests
and the server check. The [Lance reader](../../server/lance-reader/src/main.rs)
is a separate workspace that includes `policy.rs` and `sum.rs` from the worker.
The selector checks its own manifest for changes under `server/lance-reader/`
or to either shared file. Install the [Protobuf prerequisites](../../server/README.md#from-source)
for those checks. Preview the selection with `python3 scripts/check_affected.py list`.

### Phase 3 measurements

See the [Phase 3 results](rust-phase-3.md) for focused test costs, changes
to the server dependency graph and the next measurements to collect.

### Phase 2 measurements

At `3319ad4aefb`, the locked server and CLI dependency graphs contained 767
and 699 packages. At the end of Phase 2 the full graphs contained 772 and
700. Counts include the target and dev dependencies, deduplicated by name
and version using `cargo tree --locked -p PACKAGE --prefix none --format '{p}'`.

| Focused test target | Packages | Median | Range |
| --- | ---: | ---: | ---: |
| Dataset schema | 20 | 0.66 s | 0.60–1.81 s |
| GraphQL | 19 | 0.88 s | 0.76–1.04 s |
| Iceberg metadata | 26 | 2.65 s | 2.00–2.99 s |
| SQL protocol | 11 | 0.54 s | 0.51–0.76 s |
| SQL worker | 228 | 3.69 s | 3.34–5.49 s |
| CLI hosted target | 33 | 0.52 s | 0.43–0.55 s |

On a shared Apple silicon Mac with rustc 1.100.1 and the huacnlee Cargo
fork, each target ran once to warm the cache. Each of five subsequent
`cargo test --locked --lib -p PACKAGE` runs changed one numeric literal
without changing its value and recompiled only that library.
These samples used default features, one compiler job and no scheduler
reservation for individual libraries. One GraphQL run reported a lock wait.
The full application builds encountered extended scheduler waits. A comparable
server baseline is still needed to evaluate the twofold speedup target.

For the CLI, changing the upper bound in `component` from `100` to `100_usize`
and back took a median 22.65 s (21.98–40.48 s) for `cargo check --lib --locked -p crab-cli`
at `3319ad4aefb`. The same edit with `-p crab-cli-hosted-target` after
extraction took 0.30 s (0.296–0.310 s). A separate run measured 0.36 s.
Each comparison used five warm checks with one compiler job and no scheduler
reservation. Host load varied. These times describe feedback on the parser
alone. Checking a change through the full application still recompiles its consumer.

In the first-parent range `64a5ea7fab0..382629d3b07`, 18 of 141 server
changes touched the SQL worker and 15 touched the protocol. Of 48 CLI changes,
16 touched hosted commands. Count each area separately. These counts measure
change frequency across the area, including edits outside the extracted code.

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
