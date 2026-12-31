# Crab Actions implementation plan

**First milestone — run Crab's own Linux CI on Crab Actions.** A maintainer
pushes a reviewed Crab revision, opens a PR and sees the actual jobs, logs
and result in Crab Server. A full run executes all nine Linux jobs in
Cellule sandboxes. A broken browser shard blocks a test merge and leaves a
downloadable trace. GitHub continues to protect the real branch during this pilot.

This plan follows the [parity audit](crab-actions-parity.md)
at `3bd60a935ab`. The [earlier runner work](crab-actions-runner.md)
provides the execution path. The audit found a planning error in
[CI](../../.github/workflows/rust.yml) and no live Linux qualification
on this pin. The portable workflow passes offline planning. Local evidence
tests cover a failed shard and selective retry. Paired live qualification
on the signed Linux image is still open.

| Milestone | Deliverable | Decision owner |
| --- | --- | --- |
| [1. Run Linux CI](#1-run-linux-ci) | One writable qualification repository, production CI workload, paired GitHub evidence | CI maintainers and runtime owners |
| [2. Require the result](#2-require-the-result) | Proven recovery, bounded load and a reversible merge gate for Crab | Repository owners and on-call |
| [3. Scale across teams](#3-scale-across-teams) | Shared admission, quotas, multiple APIs and runners, measured cost | Runtime and infrastructure |
| [4. Expand workflow coverage](#4-expand-workflow-coverage) | Migration report, reusable build data and qualified workflow cohorts | Actions and developer experience |
| [5. Control delivery](#5-control-delivery) | Protected promotions, verified artifacts and rollback from Crab | Release and platform owners |

Advance on evidence. Fleet design and corpus tests can start alongside the pilot.
Keep GitHub or [connected CI](../../server/docs/checks.md#connect-a-ci-pipeline)
for unqualified workloads. Never switch providers automatically on failure.

## 1. Run Linux CI

**Scope.** Start with the entire `CI` workflow targeting `main` on Linux
AMD64, including browser and documentation jobs. Use a private writable
Crab repository with trusted writers, a fresh deployment, one API and one
dedicated runner host. Start with one slot and qualify two. Keep `crab-v2`,
other workflow files, forks, publishing, privileged jobs and secrets outside
this pilot. No change to the separate `crab.yaml` CLI scheduler.

### Preserve the workload

Use the checked-in workflow as the test specification. Six job definitions
expand to nine job instances. Seven can become ready after `changes`.
Count the actual commands run, test counts, ignored tests and explicit
skip reasons. A green aggregate alone cannot prove parity.

| Job | Minutes per instance | Required behavior |
| --- | ---: | --- |
| `changes` | 5 | Full history, diff and classification self-tests, actionlint 1.7.11, conditional documentation whitespace and JSON checks |
| `rust` | 150 | Full history, layout and formatting, embedded UI, runner tests, server and CLI checks, workspace tests and managed OpenAPI |
| `vfs` | 35 | Locked `crab-vfs` tests with `fuse,nfs`, one test thread and live diagnostics |
| `repository-ui` × 4 | 32 | Node 22, clean install, Chromium, shards 1–4 with `fail-fast: false`, retain failed traces |
| `web` | 20 | Node 22, clean install, typecheck, lint, tests, build and links. Content-only changes select build and links after install |
| `status` | 5 | Wait for all five groups with `always()`. Check all selected results, including matrix failures |

Preserve the Rust job's order and resource settings.

1. Build the embedded UI after its format check and tests, before compiling
   `crab-server`. Run the Python catalog and qualification tests and the
   [Node collector suite](../../server/tests/actions/workspace.test.cjs).
2. Run server Clippy, the `qualify_http_load` example tests, the explicitly
   selected [language comparison](../../server/src/actions/plan/language_tests.rs)
   and CLI Clippy with the existing flags.
3. Build the real CLI for `CRAB_BIN`. Keep the lean profiles, one Cargo build job, LLD,
   8 MiB worker stack and timed, locked workspace suite excluding only
   `crab-vfs`, with `--no-fail-fast -- --test-threads=2`.
4. Generate and check the managed OpenAPI contract and compare against
   the recorded baseline. Test a breaking change. Missing required history
   must fail visibly instead of taking the initial-contract success path.

### Implementation order

Each row is a reviewable change with its own proof. Start the image and
resource work in parallel after capturing the reference. Join them before
the full run. Keep all pilot changes off the protected workflow until the
paired rehearsal succeeds.

| Order | Owner and change | Proof before proceeding |
| --- | --- | --- |
| 1A | CI maintainers add a fixture and comparison report under [Actions tests](../../server/tests/actions) | Capture a GitHub full run and filtered runs. Exercise the real planner against `rust.yml` and record the first unsupported action, graph and effective limits |
| 1B | Actions owners make the shared workflow portable and test each trigger in [planning](../../server/src/actions/plan) | No unresolved action, unexpected unset input, changed test selection or lost matrix leg. Keep the long limits as explicit failing acceptance cases until 1D |
| 1C | Release owners build and verify Linux CI media and dependency inputs | Clean non-root sandbox runs each tool offline or through its approved endpoint. Missing or mismatched inputs fail preflight |
| 1D | Runtime owners bind resource and time limits across planning, enrollment and execution | Both long jobs retain their requested limits. A real step crosses minute 60. One-slot and two-slot pressure tests pass |
| 1E | Server owners verify checkout, outputs, browser evidence and final status | Moving refs, mixed diffs, a failed shard and a rerun produce the expected evidence |
| 1F | Operators enroll the exact build, rehearse paired runs and record results | All milestone 1 exit cases below pass on real Linux hosts |

#### 1A. Replay the Linux CI baseline

Run from the repository root after the [server build prerequisites](../../server/README.md).
The [offline tests](../../server/src/actions/plan/linux_ci_tests.rs)
run with the ordinary server library suite. To print the comparison, use

```sh
cargo test -p crab-server --locked --lib linux_ci_tests -- --nocapture
```

At the audited revision, all four triggers stopped at
`dtolnay/rust-toolchain@stable` on line 157. The tests now read the
current file directly. They check planner admission and replay the recorded
job outcomes through the scheduler, web step conditions and final gate.
The signed v8 profile preserves the Rust and VFS limits of 150 and 35 minutes.

The [GitHub fixture](../../server/tests/actions/linux-ci.json)
records first attempts with the same workflow blob as the audited commit.
These are historical comparisons across different code revisions. No
successful full run or native execution is established here.

| GitHub run | Jobs started | Reference result |
| --- | ---: | --- |
| [Full PR](https://github.com/crabbuild/crab/actions/runs/51896002061) | 9 | Rust failed during workspace tests after 6,663 seconds of job time. Browser shards 1 and 4 failed. Status failed |
| [Rust and web content push](https://github.com/crabbuild/crab/actions/runs/51972276370) | 9 | Web skipped typecheck, lint and tests. Rust ran 4,985 seconds and failed. All four browser shards failed |
| [Rust PR](https://github.com/crabbuild/crab/actions/runs/52688998546) | 8 | Web skipped. Server checks and three browser shards failed |
| [Web PR](https://github.com/crabbuild/crab/actions/runs/52665620549) | 3 | Web ran all checks and passed. GitHub reported one skipped matrix before expansion |

Sampled logs showed Rust 1.101.0, Node 22.24.0 and npm 10.9.9.
[VFS with a cache hit](https://github.com/crabbuild/crab/actions/runs/51896002061/job/160465718128)
took 114 seconds and [VFS with a miss](https://github.com/crabbuild/crab/actions/runs/52688998546/job/163123635418)
took 219 seconds. Both passed 695 tests with 21 ignored.
The [Rust PR job](https://github.com/crabbuild/crab/actions/runs/52688998546/job/163123635541)
passed 591 UI tests, Python suites of 21 and 47 tests and 76 collector
tests before failing. The [web PR job](https://github.com/crabbuild/crab/actions/runs/52665620549/job/163065725482)
passed 19 tests. Missing logs and failed jobs leave the complete workspace
inventory and paired cold and warm build timings open.

**Refresh only from a trusted checkout.** The [capture script](../../server/tests/actions/capture_linux_ci.py)
runs the local classifier in Bash. It requires
Python 3.11+, PyYAML and authenticated `gh` read access. Review its JSON
output separately. Keep the original fixture when changing the workflow.

```sh
python3 -B server/tests/actions/capture_linux_ci.py --replay
```

Replay requires the original Git blob in the local object database and
an unchanged classifier. To capture new runs of the current file, replace
`--replay` with their numeric run IDs. Each must match the current blob.
The script checks the workflow blob, classifier log SHAs, PR parents and
comparison base. When GitHub returns 300 paths, the list may be truncated.
The script then uses the full local Git diff between the two logged commits.
If either is missing, fetch the exact commits and repeat the capture.
Never substitute current branch tips. `replayed_filter` contains locally derived
outputs. Elapsed seconds include queue time. Job seconds exclude time
waiting to start. Never infer cache state from duration alone.

#### 1B. One workflow on both systems

[Linux CI](../../.github/workflows/rust.yml) uses the built-in action
catalog on dispatch, push, PR and merge group. The planner checks nine
instances with no imported actions or unset inputs. The
[language comparison](../../server/src/actions/plan/language_tests.rs)
also compares the matrix and each expanded dependency with GitHub's parser.

| Input | GitHub-hosted runner | Crab image requirement |
| --- | --- | --- |
| Rust | [Bootstrap](../../scripts/ci-rust.sh) installs Rust 1.101.0, rustfmt and Clippy | Preinstall the same toolchain. Both paths check Rust and Cargo versions and invoke both components |
| Workflow lint | Go runs actionlint 1.7.11 | Put actionlint 1.7.11 and ShellCheck on the image path. The workflow verifies the actionlint version before linting |
| Browser | Playwright installs Chromium with OS dependencies | Preinstall the lockfile's Chromium headless shell and libraries. Set `PLAYWRIGHT_BROWSERS_PATH` to the image directory so the fresh job home can find it |

Crab [reports](../../server/src/cells/application/action_dispatch.rs)
`self-hosted` in the [runner environment](https://docs.github.com/en/actions/reference/workflows-and-actions/variables).
[Rustup automatic installation](https://rust-lang.github.io/rustup/environment-variables.html)
is disabled. Both providers launch [Chromium](https://playwright.dev/docs/browsers)
before the existing four shards. The rehearsal omits the third-party Rust
cache so builds start without a restored target directory.

**Before promotion**, push the identical reviewed revision to both test
repositories. Repeat the four [previews](../../server/docs/checks.md#preview-a-push-or-pull-request).
Measure cold build duration and GitHub cost against the cached reference.
Require all tests and successful full runs inside budget before changing
the protected branch. Qualify a bounded compiler cache if needed.
Do not credit npm cache hints as measured reuse.

#### 1C. Build the execution environment

Use [Cellule and cellule-container 0.5.0](../../Cargo.lock) together at
`95b8b82e7283dbf3a7becde918b23ac7f24891fb`. Follow the
[fresh fleet rule](../../server/CELLAR.md#dependency-pins).
Crab owns the plan, grant, lease and result. Reuse the
[managed child executor](../../server/src/cells/watchdog.rs),
[child lifecycle](../../server/src/cells/executor.rs)
and [ActionSandbox](../../server/src/cells/sandbox.rs).
Each job gets a fresh `runsc` container and steps share its workspace.
This path needs neither `jobs.container` syntax nor a Docker socket in a job.

The [staging workflow](../../.github/workflows/actions-media.yml) builds
the [Ubuntu AMD64 CI image](../../server/examples/actions/ci.Dockerfile)
alongside the ARM64 smoke image. The [builder](../../scripts/release/build-actions-media.sh)
uses [verified tool archives](../../scripts/release/ci-amd64.sha256) and
[fresh dependency stores](../../scripts/release/prepare-actions-ci.sh).
Only registry data, the Cargo Git database and npm content cache enter the
image. Every job can write to its own copy without persisting changes.

1. Follow [build and signing](../../RELEASING.md#crab-actions-staging-media).
   The [offline check](../../scripts/release/check-actions-ci.sh) uses the
   exported image with UID/GID 65534, a fresh home and no external network.
   It runs the pinned setup-node action under the executor's 400-process
   limit, checks Rust and actionlint against the workflow, fetches the locked
   Cargo graph offline, compiles the layout checker, installs all three npm
   trees and opens a loopback page with Playwright. Rebuild for changed
   lockfiles, action pins, browser revisions or tool requirements.
2. Keep GitHub gates until the same checks, VFS fixtures and full jobs pass
   under Cellule and gVisor. The [web layout](../../packages/web/app/layout.tsx)
   uses Google Fonts. Test `fonts.googleapis.com` and `fonts.gstatic.com`
   through [approved HTTPS](../../server/CELLAR.md#network-access-for-jobs)
   before enabling web builds. No repository credentials or GitHub egress.
3. Verify the [catalog](../../scripts/release/verify_actions_catalog.py).
   Pin the signed image in executor configuration and approvals. Record
   server source, SDK, platform, engine, `runsc`, image and fence IDs,
   catalog digest and tool versions. Reject mismatched builds. Drain and
   requalify on a changed runtime pin.

#### 1D. Make long builds predictable

The [v8 profile](../../server/CELLAR.md#concurrent-jobs)
requires a drained fleet and fresh signatures. Earlier approvals cannot grant
more CPU, memory, disk or time. The following checks precede native rehearsal.

| Boundary | Implemented contract | Qualification |
| --- | --- | --- |
| [Planner](../../server/src/actions/plan/mod.rs) | 30-minute default, 1–150 minutes when specified | Preview all nine limits and reject invalid job or step values at the source line |
| [Collector](../../server/src/cells/shell.cjs) | Steps share remaining job time. Explicit shorter limits fail the step. Sandbox lifetime is 160 minutes | Exercise a long command, step cleanup and job expiry |
| [Renewal](../../server/src/cells/repository/actions/reports.rs) and [watchdog](../../server/src/cells/watchdog.rs) | Renew 60-second tickets at half life. Keep the original job, run and approval deadlines. Cancellation fences reports immediately | Interrupt renewal and verify host stop, deletion and slot recovery |
| [Enrollment](../../server/src/cells/enrollment.rs) and [capacity](../../server/src/server/capacity.rs) | Cellule `memory-4`, 4 CPUs, 20 GiB RAM and at least 64 GiB of overlay per slot | Reject undersized hosts. Measure concurrent Rust and VFS peak bytes, memory, tasks and I/O |

Use the [signed process trial](crab-actions-runner.md#signed-media-through-process-restart)
with `--long-job` for the one-hour boundary. Repeat with `--parallel` on
a fresh two-slot host. Record both trials separately from accelerated
clock tests. Native Linux qualification remains open.

The pinned Cellule 0.5.0 revision reserves 20 GiB per slot. Cargo serializes compiler work and
uses LLD to limit link memory. The server job seals the first four suite
counts before Clippy because a killed sandbox cannot run upload steps.
Measure single-process peaks separately. Serial execution cannot guarantee
that one compiler will fit.

The first local VFS trial took 13.5 minutes. Its 35-minute budget leaves
room to extend the four browser jobs without extending the run deadline.
The nine limits sum to **343 slot-minutes**. With one slot that leaves
17 minutes for waiting and overhead under the six-hour run deadline.
Keep the one-hour first-start deadline and approval expiry. Measure the
two-slot critical path including checkout and retirement before accepting
parallel traffic. Do not infer seven-way execution from the matrix.

#### 1E. Prove inputs and results

Both [full checkouts](../../server/src/cells/checkout.rs)
request the retained comparison commit, public branches and tags. The
collector rejects shallow history and checks Git connectivity. At
`3bd60a935ab` a local Git pack with branch, remote and tag tips held
162,972 objects in 197,747,081 bytes. Measure the server-generated pack
separately against 400,000 objects and 256 MiB.

[Record inputs](../../scripts/ci-inputs.py) after classification. The
`linux-ci-inputs` artifact records the run, attempt, tested commit, tree,
ordered parents, comparison and four flags. Documentation checks consume
the recorded diff base. Rust consumes the baseline job output and fails if
the commit or contract is missing.

| Pilot event | Diff base | Managed OpenAPI baseline |
| --- | --- | --- |
| PR | Captured target | Same target |
| Merge group | Queue prefix | Same prefix |
| Push to main | Previous tip or first parent | Tested main commit |
| Dispatch on main | First parent | Tested main commit |

The PR check catches breaking changes before merge. The main check compares
the contract with itself, preserving the main checkout at the event SHA.
Advance main between jobs and before a rerun. Require the same inputs for
each attempt of a run. Start a new run to test a newer baseline.

[Suite reports](../../scripts/ci-test.py) retain aggregate counts and exits
in `linux-ci-tests-*`. The self-hosted wrapper keeps the first 256 KiB
through the current read and up to 64 KiB of trailing diagnostics. Log
visibility still follows the signed policy. Playwright lists every test and distributes consecutive tests round-robin
across four shards. CI serves the built UI with two workers per shard.
Playwright stops after 26 minutes so it can finish its report and uploads
before the 32-minute job deadline. A failed shard uploads its hidden
Playwright directory. Missing evidence blocks qualification.

1. From the repository root, set `RUN_URL` to the HTTPS API detail URL
   ending in `/api/repos/{owner}/{name}/actions/runs/{uuid}`. Set
   `COOKIE_JAR` to a private writer cookie file. Wait for retirement.
2. Run the [verifier](../../server/tests/actions/qualify_linux_ci.py)
   with a fresh output directory for each attempt.

   ```sh
   python3 server/tests/actions/qualify_linux_ci.py "$RUN_URL" \
     --attempt 1 --cookies "$COOKIE_JAR" --output evidence-1
   ```

3. Inspect `report.json` for the selected jobs, resolved step skips and
   exits, test counts, artifact producers, trace digests and final gate.
   Success exits 0. An expected red trial exits 1 with a report and the
   failed shard ZIP. No report means incomplete evidence. For a hard stop,
   inspect `diagnostics.json` and the surviving sealed ZIPs, including
   `linux-ci-rust-preflight.zip`. These cannot certify a run. Treat downloads
   as private. After a selective retry, check the producing attempts of
   reused jobs. [Regression tests](../../server/tests/actions/test_qualify_linux_ci.py)
   exercise both attempts.

Budget one detail request, up to 64 log pages per job and at most 13
artifact downloads per verification. No idle polling. A full green run
adds nine small evidence archives regardless of repository size. Budget
one PUT per archive, up to one verification GET, one GET per download and
one DELETE after 30 days. No per-file HEAD or LIST. Count retries and
accounting separately. The four possible failed shards each add up to
16 MiB of contents in 1,024 files with 16 KiB of names. Verify
each outer SHA-256 and inner trace ZIP, capped at 128 MiB expanded per
trace. Measure real failures before sign-off. If the limits are exceeded,
require bounded multipart retention and proof of completeness.

#### 1F. Rehearse on Linux

1. Run the [pinned adapter tests](../../server/tests/actions/qualify_cellar.py)
   and [live smoke](../../server/examples/actions/README.md).
   Check the ZIP, logs, worker inventory and empty `executor_jobs` after
   retirement. Save the evidence with the build record.
2. Prepare Actions state on the writable test repository. Use a real Git
   push. Preview the portable file and [sign a manual approval](../../server/CELLAR.md#actions-executor-enrollment)
   for the exact commit and plan. Dispatch and require
   `execution_enabled: true`, real job logs, signed completions and cleanup.
   A preview or HTTP 202 alone is insufficient.
3. Enroll automatic events separately. Sign the PR digest in `plan_digest`,
   set `on_push`, `on_pull_request` and `include_updates`, and bind
   `push_plan_digest` and `merge_group_plan_digest` in `trusted_branch`.
   Use exact digests. Require the workflow by UUID and enable the queue
   **only in the test repository** to exercise real candidates.
4. Compare manual and push runs at the same SHA and diff base. For PRs
   compare base and head SHAs, merged tree and parent order. Keep both
   providers' tested SHAs. Where a queue constructs a different commit,
   replay the exact candidate as a full reference build and test native
   queue identity separately. Exclude unmatched comparisons from parity counts.
5. Publish one comparison record per attempt in the qualification evidence.
   Include source and environment identifiers, both run links, expected
   and observed jobs, stage timings, test deltas, resource peaks, storage
   costs, logs, artifact digests and final retirement. Keep failures and
   reruns separate. Never let a passing rerun erase a first-attempt failure.

### Milestone 1 exit cases

| Exercise | Required observation |
| --- | --- |
| Manual dispatch and real merge group | All nine instances execute, including four distinct shards, full web checks and `status` |
| Rust or `packages/ui` change | Eight instances run. Only `web` skips |
| `packages/web/content` only, then application code | Three instances each. Content skips typecheck, lint and tests. Application code runs them |
| `docs` only, mixed Rust and web, unmatched path alone | Two, nine and eight instances respectively. Documentation checks remain inside `changes` |
| Broken classifier, Rust failure, single browser failure | Each blocks merge. Other shards finish on browser failure. Trace is retrievable and belongs to that shard |
| Two quick updates, base movement, queue reorder | Superseded work cannot satisfy the new comparison. The replacement tests the right commit and old capacity retires |
| Cancel during compilation, then rerun | No residual processes or allocation. New attempt checks out the retained revision and produces fresh evidence |

**Go** after three consecutive paired full dispatches from empty build
directories, including one at two-slot concurrency, one full queue candidate,
and every case above. Require zero unexplained test or outcome differences,
zero orphaned sandboxes and every job inside its own budget. Confirm the
run and failure evidence from the Crab UI and API. Otherwise stop enrollment,
drain the pilot and keep GitHub authoritative. Publish the first differing
step and its owning component. Do not count the smoke workflow as Linux CI.

**Move the rehearsed file to the target repository.** Review the portable
workflow and shared scripts through the existing GitHub process. Repeat
the comparison on the merged commit. Preview and sign the target repository's
own plans, image and ownership epoch. Start with push results only, then
enable PR updates after checking writer trust and open PR volume. Keep
approvals and results from the qualification repository separate.

## 2. Require the result

**Dependency** — milestone 1, reviewed portable workflow on the target
branch, an identified merge authority and a tested alternative check.

1. **Operator rehearsal.** Qualify [process recovery](../../server/tests/actions/qualify_process.py),
   [renewal](../../server/tests/actions/qualify_renewal.py)
   and [pressure](../../server/tests/actions/qualify_pressure.py)
   on the exact release. Interrupt create, submission, reporting, log writes
   and retirement. Restart API and runner independently. Reconcile executor
   inventory before reallocating. Never repeat an uncertain submission.
2. **Shadow traffic.** Exercise real reviewed changes on both systems.
   Measure time to first start, queue age, job and total duration, loss of
   lease, retries, cleanup latency and Git latency. Track every eligible event
   against a run or explicit skip. Count timeouts and missing results as failures.
   Test approval rotation with open PRs and budget the resulting fan-out.
3. **Canary requirement.** On a Crab-hosted repository, save the complete
   versioned branch policy and keep an independently qualified external
   check required. Add the [native workflow UUID](../../server/docs/checks.md#require-a-crab-actions-workflow).
   Confirm the tested merge, both parents, current approval, latest attempt,
   queue candidate and retired executor. Test a missing approval and a stale
   attempt. Both must block. Rehearse the rollback before expanding.
4. **Cutover.** Remove the redundant external requirement only after the
   canary passes and the repository owner accepts the measured service
   level. If GitHub still controls merges, retain its required check until
   a separately verified status integration or hosting transition exists.
   A Crab workflow UUID has authority only in Crab.

**Proposed gate.** Observe at least 100 matched runs over at least 14 days
at the intended arrival rate. Require ≥99% without infrastructure failure,
zero false greens, lost eligible events, duplicate launches or leaked slots,
p95 first start under five minutes and p95 full duration ≤1.25× the paired
GitHub p95. Report full and filtered runs separately. Require at least 20
full comparisons. If capacity misses the target, complete milestone 3
before making native CI required.

**Rollback.** Freeze merges on incorrect results. Verify the external
requirement covers the current head and candidate. Restore the previous
versioned rules with concurrency checks, verify a fresh blocking and
passing result, then withdraw the affected approval and reconcile pending
jobs. Keep merges blocked if the external check cannot be verified.

### Collect live attempts and recovery evidence

Run the [collector](../../server/tests/actions/collect_linux_ci.py)
from the repository root with Python 3.11+, authenticated `gh` and curl.
It reads the GitHub and Crab APIs without dispatching or retrying work.
Keep each snapshot private and give each observation a new filename.

1. Record the eligible GitHub CI run IDs for `crabbuild/crab` independently
   of Crab. Include cancelled, pending and failed runs. Set `GITHUB_RUN` to
   one numeric ID and repeat `--github-run` for the others.
2. Set `CRAB_ACTIONS` to the HTTPS repository endpoint ending in
   `/api/repos/{owner}/{name}/actions`. Use `--cookies "$COOKIE_JAR"`
   only when the Crab repository needs authentication. A local trial can
   use HTTP on `127.0.0.1`.

   ```sh
   python3 -B server/tests/actions/collect_linux_ci.py \
     --github-run "$GITHUB_RUN" --crab-url "$CRAB_ACTIONS" --output live.json
   ```

3. Inspect `attempts`, `metrics` and Crab's `skipped` entries. Keep recovery
   drills in a separate snapshot. To collect from isolated networks, run
   once per provider and supply both snapshots below.

| Observation | Interpretation |
| --- | --- |
| First start | Delay from queue entry to the first executor claim or assigned GitHub runner. A queued job timestamp alone does not count |
| Terminal duration | First attempts from queue entry to finish, including cancellations. Check the sample counts with each p95 |
| Recovery | Milliseconds from the first failed or timed-out attempt’s finish to the first successful retry on that run. Check `reused` and the original failure separately |
| Trace loss | A failed browser shard has no verifiable archive. A job can fail before Chromium starts. Only trace digests enter the snapshot |
| Residual allocation | A finished Crab attempt still reports a claim or reservation. Check Docker separately for leaked resources |

A snapshot cannot distinguish every infrastructure fault from a test
failure. Confirm lease loss against server logs and inspect timeouts,
supersession and skips before computing the 99% reliability target.
[Skipped events](../../server/docs/checks.md#find-out-why-no-run-started)
have bounded retention. Do not infer a complete event history from the API.

**Request budget.** One observation reads two GitHub endpoints per
attempt. Crab reads at most ten index pages, one skip list and one detail
per attempt. It follows empty filtered pages and rejects truncated history.
Each run is limited to 20 attempts. Successful jobs download no artifacts.
Each failed browser shard adds at most one archive read, capped at 16 MiB
plus 128 KiB ZIP overhead. Four failed shards cost up to 64.5 MiB per
attempt. Repeated snapshots repeat these reads. There is no idle polling.

### Compare shadow traffic before a canary

The [shadow comparison](../../server/tests/actions/shadow_linux_ci.py)
reads local JSON only. It measures first attempts for pushes and pull
requests. It has no credentials or branch policy controls.

1. From a trusted checkout, record eligible GitHub run IDs independently
   of Crab. Use the [capture procedure](#1a-replay-the-linux-ci-baseline)
   without `--replay` for a single reviewed workflow version. Save its JSON
   as `github.json`. Track events without a completed GitHub reference
   separately. Capture cannot infer missing GitHub events.
2. Verify each corresponding [Crab attempt](#1e-prove-inputs-and-results)
   into its own private directory. Include failed first attempts. Leave
   missing, cancelled or incomplete evidence out of the report list so
   the corresponding GitHub event counts as missing. Keep retries separate.
3. From the repository root, pass the capture and each first-attempt
   `report.json` to the comparison. Replace the example report paths.

   ```sh
   python3 -B server/tests/actions/shadow_linux_ci.py github.json \
     evidence-a/report.json evidence-b/report.json --inventory live.json > shadow.json
   ```

4. Check `inventory_gaps` for push and PR attempts absent from either the
   observed inventory or verified evidence. Include only one snapshot per
   provider, repeating `--inventory` for separate files. Omitting the option
   performs an offline comparison without checking inventory coverage.
   Check `missing`, `duplicates`, `unmatched`, `false_greens` and the
   per-pair job and classifier differences. Pushes match by tested commit,
   diff base and tree. PRs match by ordered parents and merged tree.
   Both tested commits remain visible. GitHub can skip the matrix before
   expansion, which counts as four skips only when Rust was unselected.

Exit 2 means invalid input. Exit 1 lists blockers for coverage, outcome,
sample size, observation span or latency. Exit 0 covers only those checks.
Nearest-rank p95 uses queue-to-first-start and total elapsed time. Full
comparisons run all jobs with the complete web suite. Report filtered
comparisons separately. Review infrastructure failures, the original event
inventory, test counts, live capacity, cleanup and rollback evidence before
any policy change. Keep GitHub authoritative until all gates pass.

## 3. Scale across teams

**Dependency** — measured milestone 1 job costs and the recovery tests
from milestone 2. Current [turns](../../server/src/cells/turns.rs)
are local to an API. Two APIs can compete for the same remote capacity.

1. **Shared admission.** Assign one durable admission authority per runner
   pool. Match architecture, image, resource profile and trust before
   granting a slot. Keep workflow authorization and the attempt ledger in
   the Repository Cell. Store one reservation per repository, run, attempt
   and expanded job with an owner generation. Reject stale generations.
2. **Dispatch and reconciliation.** Queue demand before starting a short
   execution lease. Integrate [dispatch](../../server/src/cells/application/action_dispatch.rs)
   and [recovery](../../server/src/cells/application/action_recovery.rs)
   with [Cellule allocation semantics](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule-container/allocations.md).
   Retry a definite pre-submit capacity refusal. Inspect ambiguous starts,
   fence stale owners and release only after confirmed retirement.
   A failed running job needs a recorded new attempt to execute again.
3. **Fairness and scaling.** Bound queues per organization and repository,
   rotate among eligible tenants and limit matrix fan-out. Export ready
   demand, oldest wait, reserved and running slots, pressure, drain state
   and pending cleanup. Scale from measured slot-minutes per hour divided
   by 60 and target utilization, rounded up, plus one-host failure reserve.
   Drain before removal. Test slow and unavailable capacity.
4. **Load proof.** Use two APIs and at least three independent runners.
   Replay the measured peak and a 2× burst from competing repositories.
   Lose one runner, restart the admission owner and cancel a matrix in
   flight. Verify no overcommit, duplicate launch or starvation. At normal
   peak with one runner down meet milestone 2 targets. Under overload
   surface bounded backpressure before the first-start deadline.

### Cost and reliability budget

Start metering in milestone 1. For small fixtures, Crab and a large
repository, record idle traffic per hour and totals per push, full run,
filtered run, cancellation and rerun. Separate cold and warm jobs.

At the proposed slot size, the full workflow's timeout budget reserves up
to 22.3 CPU-hours and 67 GiB-hours of memory across its jobs. A repository
documentation change budgets 10 slot-minutes, about 0.67 CPU-hours and
2 GiB-hours. These estimates exclude provisioning, cleanup and idle reserve.
Replace them with measured occupancy and actual host charges before rollout.

| Measure | Proposed decision rule |
| --- | --- |
| Object storage | Count GET including ranges, HEAD, LIST pages, PUT, DELETE, retries, transferred bytes and retained byte-days. Keep the [unchanged-workflow push test](../../server/src/api/actions_tests.rs) at ≤15 extra counted requests |
| Background traffic | Separate three-second alarms, PR refreshes, log viewers and idle peers. No repository-wide idle scans. Measure idle hours with zero and many enrolled repositories |
| Execution | Record slot-minutes, image pulls, peak disk and memory, dependency egress and failed-attempt overhead. Cost per green run includes failed attempts and idle reserve |
| Fleet gate | Price measured operations and storage at deployment rates. Compare equal arrivals and workload mixes. Investigate >10% increase in requests per job or Git p95 against the single-pool baseline before expansion |

**Rollback.** Stop new grants, drain and reconcile every reservation before
returning to one API and a fixed pool. Never run independent allocators for
the same capacity. Keep the last qualified pool available during upgrades.

## 4. Expand workflow coverage

Use the [22-file audit](crab-actions-parity.md#how-much-of-crabs-own-ci-transfers-unchanged)
as a versioned starting corpus. Recount on every workflow change.

| Sequence | Deliverable | Exit test |
| --- | --- | --- |
| 4A | Add event-specific compatibility reports to preview and CI. Show discovery, planning, approval, execution and actual result separately | Every file has an outcome with source location, unsupported feature, effective limits and a concrete remedy. Report unchanged and adapted files separately |
| 4B | Prioritize exact action pins, Rust setup, Python and reusable workflow dependencies. Trial `sdk.yml` and `workflow-native.yml` Linux jobs | Run each on paired revisions with preserved outputs and failures. Requalify ARM64 separately before routing jobs to it |
| 4C | Add resumable, verified artifacts and bounded compiler caches with retention, eviction and trust-scoped keys | Cold success without cache, warm time and cost improvement, interrupted upload recovery, no reuse across unauthorized scopes |
| 4D | Add isolated image builds, then reviewed job images and service lifecycles based on demand | Build and verify a digest without host engine access. Verify service readiness, networking and teardown on cancellation |

Keep large definitions, non-Linux platforms and unsupported events visible
in the report. Raise parser limits only with bounded memory and planning
tests. Require a separate isolation review before accepting untrusted code.
Roll back one cohort at a time by restoring its external requirement.

## 5. Control delivery

1. **Unified evidence.** Show native and connected checks together in
   Crab. Link logs, provider, tested SHA, approving policy, build attempt
   and artifact digest. Start with a connected staging deployment.
2. **Protected environments.** Add independent reviewers, branch rules,
   short-lived job identity, scoped credential issuance, audit records
   and one active promotion per environment. Deny release authority to
   ordinary CI jobs. Test rejection and revocation before issuing access.
3. **Promote once.** Bind an immutable artifact digest to the approved
   candidate. Promote those bytes through staging and production. Persist
   a deployment operation ID before calling a provider. Reconcile a lost
   response before retrying. Check health and retain the last healthy digest.

**Exit drill.** From a merged candidate, inspect the build in Crab, deploy
to staging, deny an unauthorized request, approve production, interrupt
the provider response and verify a single deployment. Force a failed
health check, restore the previous digest and reconstruct every decision
from Crab. Keep provider-controlled rollback available until this drill
passes for each deployment target.
