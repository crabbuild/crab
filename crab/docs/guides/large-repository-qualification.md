# Large-repository RustFS qualification

Start with the [prerequisites](#prerequisites). When comparing builds,
retain each [report](#report-contract) and use the
[consecutive-run procedure](#compare-consecutive-runs).

The opt-in large-repository qualification replays real developer activity from
the Kubernetes history against an isolated Crab repository in RustFS. It is a
correctness and performance evidence job, not a normal pull-request test.

The default profile seeds `HEAD~1000`, pushes the final 1,000 first-parent
commits individually, exercises full, filtered, shallow, and incremental
reads, and verifies the resulting Git object database. Run it twice on the
same idle host before using its latency results as a baseline.

Pass `--incremental-fetch-interval N` to add consumer fetch checkpoints every
`N` replay pushes. The standard 1, 10, 100, and final checkpoints remain, so
the interval adds coverage without weakening the normal qualification.

If the object-store process or host interrupts a retained run, restart the same
store volume and pass `--resume` with the original `--run-id` and arguments. The
harness resumes only after the source checkout, snapshotted Crab binary, remote
tip, and latest incremental-consumer tip match the recorded state.

Interrupted commands and rejected resume checks remain in the report; the verifier accepts
only failures named by a recorded resumption with all resume proofs passing.

The [Kubernetes 4,500-commit RustFS benchmark](../benchmarks/kubernetes-4500-rustfs.md)
is a published example of a larger, explicitly scoped run. It reports the
successful prefix through replay ordinal 4,500 and states which terminal
qualification checks were outside that cutoff.

Add `--team-load` for the release-gate workload. It creates 100 shallow client
clones at checkpoint 10 for a 100-replay smoke and checkpoint 100 for longer
runs, then after replay runs 100 concurrent incremental fetches, 20
independent-ref pushes, and 20 same-ref pushes. The report records both
seed/final checkpoints and tips; the verifier rejects a no-op fetch wave.

The same-ref scenario
expects one winner and records only typed retryable lock, CAS, or non-fast-
forward outcomes for the other callers. The team-load run also keeps its
generated clients under the run directory and removes them with the normal
cleanup path.

Each upload-pack session acquires one of 16 repository-scoped object-store
read-admission leases before opening Git metadata. The lease is renewed for
the session and released on normal success, error, or cancellation; a crashed
helper leaves only a bounded TTL lease that can be reclaimed.

Blocked helpers probe one rotated slot with jitter and eventually return the typed throttled
error instead of overwhelming the provider. This cap applies across
independent remote-helper processes, while the existing process-local
object/read bounds remain in force inside each admitted session.

## Prerequisites

- A read-only Kubernetes checkout at
  `/Volumes/Workspace/Github/kubernetes/kubernetes`.
- At least 20 GiB free under `/Volumes/Workspace`.
- A release Crab binary built from the revision under test with the
  `gix-transport` feature.
- Git, Python 3, AWS CLI, Docker, and a reachable RustFS S3 endpoint.
- A dedicated bucket. The default local fixture uses bucket `crab`, endpoint
  `http://127.0.0.1:9000`, and fixture credentials `crab`/`crab`.
- For the cache-service gate, a reachable `crab-cache-server` plus its
  authentication environment: `CRAB_CACHE_SERVICE_URL` and exactly one of
  `CRAB_CACHE_PSK` or `CRAB_CACHE_TOKEN`. The service must use the same RustFS
  origin and an isolated cache root.

Build from the checkout root. The commands below use the binary in
`target/release`. See the [workspace build notes](../../../AGENTS.md#rust-builds-across-worktrees)
for the shared Mac.

```sh
cargo build -p crab-cli --release --locked --features gix-transport
```

## Run the qualification

Start RustFS using the local development guide or point the command at an
existing isolated RustFS deployment. Pin and record the RustFS image version
for comparable evidence.

The dedicated workflow pins RustFS 1.0.0 GA to
`ghcr.io/rustfs/rustfs@sha256:bffcab0c9d647aab0055d1c69d340b202d0909966b385932d4ead1aeb7602858`,
checks the running executable's version, and retains its complete version
output with the report. Supply the actual `rustfs --version` first line, not
just an image tag, for manual runs.

```bash
python3 crab/scripts/e2e/run_large_repo_rustfs.py \
  --crab-bin ./target/release/crab \
  --run-id kubernetes-baseline-a \
  --object-store-version "rustfs 1.0.0"

python3 crab/scripts/verify-large-repo-rustfs-report.py \
  /Volumes/Workspace/CrabBuild/crabbuild-qualification/kubernetes-baseline-a/artifacts/report.json
```

For the full large-team gate, use the dedicated workflow's equivalent:

```bash
python3 crab/scripts/e2e/run_large_repo_rustfs.py \
  --crab-bin ./target/release/crab \
  --run-id kubernetes-team-load-a \
  --object-store-version "rustfs 1.0.0" \
  --cold-clone-fanout 50 \
  --warm-clone-fanout 100 \
  --require-cache-service \
  --team-load

python3 crab/scripts/verify-large-repo-rustfs-report.py \
  /Volumes/Workspace/CrabBuild/crabbuild-qualification/kubernetes-team-load-a/artifacts/report.json \
  --require-team-load \
  --require-cache-service
```

Use a unique run ID. Generated clones, logs, temporary files, and reports stay
under `/Volumes/Workspace/CrabBuild/crabbuild-qualification/<run-id>`. The source
checkout is cloned with `--shared --no-checkout`, is never reset, cleaned, or
updated, and its initial status and revision are verified again at the end.

Cold-clone evidence follows the operation actually performed. Generated
upload-pack responses retain planning, repacking, response-byte and read
telemetry. Direct capsule-pack installation instead reports authenticated pack
bytes, unique objects, complete visibility verification and installation phases.
It does not invent response-pack generation or backend request counts. Use the
request-counting capsule qualification for backend byte throughput and request
costs; facade observations alone do not measure every provider request.

Remote objects and the workflow's run-scoped RustFS data directory are retained,
including on failure. The optional `--cleanup-remote` deletes only keys below
`e2e-large-repository/<run-id>/`, but also runs after a failed qualification.
Use it only when that evidence no longer needs inspection. It never invokes
bucket-wide GC or deletes other repository prefixes.

Keep the local run
directory until evidence has been reviewed. Replay and clone worktrees are
removed after a successful run to bound disk usage; logs, reports, and
correctness samples remain. Pass
`--retain-worktrees` only when a successful checkout must be inspected.

For a fast harness check, supply a small Git repository with at least four
first-parent commits and use `--replay-count 3 --sample-size 3`. Smoke reports
require the verifier's explicit `--allow-smoke` option and cannot satisfy the
full qualification gate.

## Managed-file daily workflow on a real history

The replay workload above does not substitute for staging and reconstructing
managed files. The existing add/commit/push harness has a separate `--source`
profile. It creates two disposable clones at the input's captured HEAD and
tests both `crab add` / `crab push` and `git add` / `git push`. Commit creation
uses `git commit`; there is no `crab commit` subcommand.

```bash
AWS_ACCESS_KEY_ID=crab AWS_SECRET_ACCESS_KEY=crab AWS_SESSION_TOKEN= \
python3 crab/scripts/e2e/run_add_commit_push_rustfs_smoke.py \
  --source "$HOME/Workspace/Github/kubernetes/kubernetes" \
  --root "$HOME/Workspace/Github/crab-qualification" \
  --run-id kubernetes-managed-files-a \
  --bucket crabbuild --endpoint-url http://127.0.0.1:9000 \
  --crab-bin ./target/release/crab \
  --size-mib 65 --timeout 1800 --push-timeout 3600
```

Each case publishes two identical payloads, checks pointer staging and
deduplication, clones through `crab clone` with a separate initially empty
cache, and checks the advertised ref and clone tip. Hydrate must reproduce
both SHA-256 digests. Dehydrate must restore a pointer, and rehydrate must
remain byte-identical.

Git connectivity is also checked. This profile skips
the synthetic Git error matrix; run the default profile separately for that
matrix. It does not produce a comparable performance report or replace the
full replay/version/provider release gates.

The source checkout is never updated or cleaned, and its HEAD/status are
checked again even when the workflow fails. The writer clones borrow source
Git objects through `--shared`, so do not prune or mutate the source during a
run. The remote clone does not borrow those objects.

See the [Git shared-clone contract](https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---shared).
Use a unique run directory beneath the mounted workspace; overlapping source
and output directories, existing runs, and fixture-path collisions are
rejected. Keep the selected executable unchanged for the entire run; its
digest is checked again before success. Logs, reports, worktrees, and remote
test data are retained.

An existing Crab pointer in the input history is a real dependency, not
ordinary fixture text. A new destination must contain verified payloads for
those pointers before refs can be published.

If the bytes are unavailable,
retain the failed report and recover them from an explicitly identified
source. Do not strip pointers, weaken publication checks, or present a run on
a different revision as proof for the original history.

## Compare consecutive runs

```bash
python3 crab/scripts/verify-large-repo-rustfs-report.py compare \
  /Volumes/Workspace/CrabBuild/crabbuild-qualification/kubernetes-baseline-a/artifacts/report.json \
  /Volumes/Workspace/CrabBuild/crabbuild-qualification/kubernetes-baseline-b/artifacts/report.json \
  --output /Volumes/Workspace/CrabBuild/crabbuild-qualification/kubernetes-comparison.json
```

The comparison requires the same source revision, replay count, host,
toolchain identity, and correctness fingerprint. Push, clone, and fetch median
durations must each remain within 20%. Excess drift creates an invalid
comparison report naming likely host contention or instability and exits
non-zero; it is never accepted as performance evidence.

## Report contract

The versioned JSON report uses schema `crab.large-repository-rustfs`, version
`1.4`. Its main sections are:

| Field | Evidence |
|---|---|
| `source` | Source/base revisions, replay count, and source status digest |
| `provenance` | Crab build SHA/timestamp and binary digest, harness/verifier digests, Git, AWS CLI, Python, host, platform, and RustFS versions |
| `commands` | Exit status, duration, process-tree CPU, peak child RSS, aggregate operation telemetry, and redacted logs |
| `pushes` | Per-commit latency, resource use, and storage/cache counters |
| `stages` | Clone/fetch measurements, active pack inventory, generation-bound locator/visibility health, and per-owner-pass locator sweep counters |
| `team_load` | Optional controlled concurrent fetch and push outcomes, including distinct seed/final checkpoints and tips, per-client failures, and cold-fanout pack producer, cache-event, and origin-request proof; `--require-team-load` makes it mandatory for a full gate and requires one or two generated-pack producers |
| `cache_service` | Optional service health/capability proof and aggregate Git-pack cache traffic; `--require-cache-service` makes the service and observed pack traffic mandatory |
| `store_snapshots` | Physical object, byte, and pack growth at seed/checkpoints/final state |
| `correctness` | Advertised refs, clone tips, full/incremental fsck evidence, deterministic object sample, byte-identical lazy blob hydration, and fingerprint |
| `metrics` | Count and min/median/p95/p99/max duration summaries by operation family |

The verifier fails closed on missing stages or checks, failed commands,
negative values, incomplete repository registry, stale Git acceleration
generations, mismatched pack-index identity, inconsistent refs, too-small
samples, non-contiguous pushes,
no-op incremental fanout, inconsistent percentiles, cleanup failures, and
credential-shaped report fields. It records repository-wide generation-
receipt and maintenance health
without treating unrelated file-index repair as a Git acceleration failure.

Remote-operation telemetry is emitted once per bounded operation. It records
only numeric counts and durations, including the source-pack download portion
of response-pack generation, plus bounded counts for locator lookup modes;
per-object debug logging is disabled because its volume would distort both
timing and storage evidence on large histories.

The blobless-clone proof checks
that every sampled source blob is absent before hydration, that the clone has a
promisor pack and `blob:none` configuration, and that lazy hydration returns
byte-identical content. It uses the deterministic correctness sample instead of
walking the clone's entire object database.

Cache hit/miss parsing is case-insensitive because generated-pack cache events
are emitted from a Rust debug enum (`Hit`/`Miss`) while object-cache events use
lowercase strings. This keeps warm-fanout measurements faithful to the logs.
Each `visibility_owner_*` stage also records `locator_sweep` entries for every
owner pass.

`object_rows_scanned` is the number of canonical rows examined by
that sweep, while `pack_rows_scanned` and the deletion counters describe stale
pack cleanup. A pure repack should show bounded stale-pack work without a
repository-sized canonical scan; an interrupted rebuild must show the explicit
recovery pass instead of being silently reported as a ready catalog.

Cold visibility repair downloads each unique committed pack once into the
run-scoped temporary directory using four bounded workers, verifies its
manifest identity, and performs the reachability walk against that local ODB.
The owner telemetry therefore reports pack-count storage requests and
compressed pack bytes; the run volume must have room for the committed pack
set plus transient pack copies while Git builds its local index.

The GitHub workflow runs only the report contract tests on ordinary pull
requests. The Kubernetes full and team-load job is restricted to a dedicated
self-hosted runner on the weekly schedule or by manual dispatch.

The standalone verifier accepts historical single-client reports by default, while the
workflow invokes `--require-team-load` and `--require-cache-service` so a
release-gate report cannot omit the concurrency scenarios or silently bypass
the shared cache service.

The cache-service gate requires valid health and
capability contracts plus non-zero pack traffic in `/v1/admin/stats`; this
proves that the large Git reads exercised the bounded streaming path rather
than merely proving that a service was running.
