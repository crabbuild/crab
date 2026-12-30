# Crab Actions and GitHub Actions parity

Use Crab Server as the team's place to review CI results and decide merges.
Native execution is a [development profile](../../../packages/web/content/docs/server/automation/actions.mdx).
Pilot it with trusted Linux jobs that need no credentials. Keep
release authority, fork builds and specialized runners with connected CI
until the corresponding gates below pass.

This audit covers Crab `3bd60a935ab`, the checked-out `origin/main`, with
[`cellule` and `cellule-container` 0.5.0](../../../Cargo.toml) at
`f104f9385`. It evaluates the implementation and this repository's workflows.
It does not establish which features a particular deployment has enabled.

Follow the [implementation plan](crab-actions-implementation.md) to run
Crab's Linux CI first, then qualify required checks and multi-team delivery.

## What runs where

| Entry point | Who executes the work | What Crab owns |
| --- | --- | --- |
| [Native Actions](../../../crates/crab-server/docs/checks.md#inspect-native-workflow-sources) | An enrolled Linux host runs each job in a Cellule sandbox | Event, plan, job scheduling, checkout, outputs, checks and merge decision |
| [Connected CI](../../../crates/crab-server/docs/checks.md#connect-a-ci-pipeline) | GitHub Actions, GitLab CI/CD, Buildkite, Azure Pipelines or an external connector | Dispatch of a trusted control revision for PRs and candidates, tracking and required results |
| [Deployment checks](../../../crates/crab-server/docs/checks.md#check-deployments-and-previews) | Vercel, Netlify, Cloudflare Pages or Render | Read deployment state for the matching SHA. Promotion and traffic changes stay with the provider |
| [Local workflows](../../../crates/crab-workflow/README.md) | The CLI runs `crab.yaml` stages | Data dependencies, reproducibility, stage caching and experiments. This is a separate scheduler |

The [GitHub adapter](../../../crates/crab-server/src/api/integrations/pipelines/github.rs)
dispatches a workflow in a private control repository. It verifies the App
actor, repository, workflow, branch, control SHA and dispatch title. The
trusted checkout step must fetch the requested **Crab** SHA. A successful
control-repository build alone says nothing about the proposed change.
Keep provider credentials out of the job running project code. There is no
automatic handoff of unsupported native YAML to GitHub.

## Follow one native change

```text
Git receive or PR update
  -> Repository Cell    event, source identity, queue and policy
  -> Rust planner       frozen workflow, calls, matrix and dependencies
  -> ActionRun Cell     one attempt, job grants and recovery alarms
  -> ActionSandbox      one Cellule child per job, shared by its steps
  -> Repository Cell    signed result, retirement and check ownership
  -> PR or merge queue  verify the current comparison before publishing
```

1. **Capture the revision.** [Receive](../../../crates/crab-server/src/git/receive/action_push.rs)
   selects approved refs. [Logged pushes](../../../crates/crab-server/src/cells/repository/git_log/mod.rs)
   commit the event with the ref. Direct publication reserves before the
   write and verifies the receipt before planning. A private ref preserves a
   commit if its branch stops reaching it. For [PRs](../../../crates/crab-server/src/server/management/action_pulls.rs),
   Crab builds a private two-parent merge and checks workflow definitions
   against the base. A queue run tests the published candidate.
2. **Plan and authorize.** [Discovery](../../../crates/crab-server/src/actions/mod.rs)
   reads direct YAML children of `.github/workflows/`. The [planner](../../../crates/crab-server/src/actions/plan/mod.rs)
   resolves the event, calls, actions, matrix and dependencies. A signed
   release binds the build and inventory. [Approvals](../../../crates/crab-server/src/cells/approvals.rs)
   bind repository, ownership epoch, event scope, plan, image and policy.
   A trusted branch can explicitly approve all versions of one file. Reserve
   that option for writers trusted to define arbitrary steps.
3. **Admit and schedule.** The [Repository Cell](../../../crates/crab-server/src/cells/repository/actions/mod.rs)
   rotates grants across waiting runs. [Recovery alarms](../../../crates/crab-server/src/cells/application/action_recovery.rs)
   deliver starts, grants, updates and retirement. [ActionRun](../../../crates/crab-server/src/cells/actions.rs)
   holds the attempt state. [Server-local scheduling](../../../crates/crab-server/src/cells/turns.rs)
   shares slots across repositories in request order.
4. **Start the job.** Without `cells.actions_executor`,
   [startup](../../../crates/crab-server/src/cells/runtime.rs) installs no engine.
   [Enrollment](../../../crates/crab-server/src/cells/enrollment.rs) registers a
   local engine or a remote binding. [ActionSandbox](../../../crates/crab-server/src/cells/sandbox.rs)
   selects the operator's image, Docker socket, fence image and gVisor
   `runsc`. The [watchdog](../../../crates/crab-server/src/cells/watchdog.rs)
   installs `cellule_container::ChildExecutor::native_with_executions`.
   The [executor](../../../crates/crab-server/src/cells/executor.rs) calls
   `SandboxCatalog::start_child` with direct internet disabled.
5. **Execute steps.** The runner can receive a verified Git pack for the
   retained commit. [Dispatch](../../../crates/crab-server/src/cells/application/action_dispatch.rs)
   checks the grant, delivers a signed lease and advances one managed
   [collector](../../../crates/crab-server/src/cells/shell.cjs) per job.
   Steps share the filesystem and user. The host mediates approved HTTPS
   destinations, log pages, artifacts and caches. An explicit pre-submit
   capacity refusal permits retry. An uncertain create requires inspection.
   The [pinned Cellule contract](https://github.com/crabbuild/cellar/blob/f104f93858d2877ca4ff40c5dee4701af2e67c56/crates/cellule-container/allocations.md)
   provides placement and cleanup, with no live migration of running jobs.
6. **Decide the result.** The Repository verifies [signed reports](../../../crates/crab-server/src/cells/repository/actions/reports.rs)
   against the permit, lease, sequence and owner. The [merge gate](../../../crates/crab-server/src/cells/repository/actions/gate.rs)
   checks workflow UUID, current approval, parents, attempt, policy and
   confirmed executor retirement. A matching display name, a push result,
   an all-skipped run or an old candidate cannot authorize the merge.

**Operator check.** Discovery and preview always show
`execution_enabled: false`. A manual HTTP 202 can mean planning only.
Check the [dispatch response](../../../crates/crab-server/src/api/actions.rs),
then require actual logs, the tested SHA, a verified artifact and an empty
`executor_jobs` after completion. A ready API alone proves none of these.

## How much of Crab's own CI transfers unchanged?

At this commit, 22 files define 87 job entries before matrix expansion.
GitHub's [workflow parser pinned by Crab](../../../crates/crab-server/tests/actions/language/package.json)
parsed and converted all 22 without diagnostics. That checks syntax only.
Two files only declare `workflow_call`. Two exceed the 64 KiB discovery
limit. Of the **18 remaining manual entry points, one produced an
executor-compatible plan** with the built-in catalog alone. That workflow
deliberately fails to prevent release. No useful green build was demonstrated.
This is a workload-specific planning result, not a general compatibility rate.

| First result on manual preview | Files | Examples in [the corpus](../../../.github/workflows) |
| --- | ---: | --- |
| Missing Rust toolchain action repository | 10 | `rust.yml`, `architecture.yml`, `desktop.yml`, `sdk.yml`, `workflow-native.yml`, `cache-service.yml`, `gc-qualification.yml`, `git-protocol-v2-partial-clone.yml`, `nfs-mount.yml`, `replica-enterprise.yml` |
| Checkout commit absent from built-in inventory | 2 | `actions-media.yml`, `http-server-container.yml` |
| macOS label refused | 2 | `dataset-scale-rustfs.yml`, `large-repository-rustfs.yml` |
| Elevated package permission | 1 | `container-images.yml` |
| Job environment or environment input | 2 | `pb-provider-qualification.yml`, `replica-live-evidence.yml` |
| Planned, explicitly exits 1 | 1 | [Server release guard](../../../.github/workflows/http-server-release.yml) |
| Over the size limit | 2 | `release.yml` (75,711 bytes), `s3-gateway.yml` (101,605 bytes) |
| Callable only, excluded from manual score | 2 | `provider-cdn-qualification.yml`, `provider-cdn-transport.yml` |

**Method.** An isolated Rust harness exercised the checked-out
`plan::preview` and `Plan::supports_executor` with file-backed discovery,
no mirrored repositories and no server, Git transport or execution.
Use `refs/heads/main`, default inputs and `tag=v1.0.0` for the image workflow.
The [two-job smoke](../../../crates/crab-server/examples/actions/smoke.yml)
and [Node push](../../../crates/crab-server/tests/actions/node.yml) controls
planned. Minimal probes rejected `container`, `services`, `environment`
and `id-token: write`. For an enrolled repository, reproduce via the
[preview endpoint](../../../crates/crab-server/docs/checks.md#preview-a-push-or-pull-request).
Different events, inputs and mirrors can change the result.

For a PR opened against `main`, 13 files reached a planning error and
the fourteenth PR workflow exceeded the size limit. The probe supplied
each workflow's own path, `Cargo.toml`, `packages/desktop/package.json`
and `crates/crab-server/src/main.rs` as changed paths. All four scheduled
workflows and the one merge-group workflow also hit planning errors.
No workflow commands ran in this comparison.

The [offline scanner](../../../crates/crab-server/tests/actions/qualify_corpus.py)
found catalog gaps in 15 of 18 scanned files. Its denominator differs.
It includes callable files and rejects aliases in `architecture.yml` and
`desktop.yml` that the [Rust parser](../../../crates/crab-server/src/actions/plan/source.rs)
expands within bounds. Use it for inventory, then use the planner for admission.

Across **all 22 files**, 13 use `dtolnay/rust-toolchain`, 12 use
`Swatinem/rust-cache`, five use `actions/setup-python`, and 15 request
a literal job timeout above 60 minutes. Twelve contain Docker build,
buildx, run or Compose commands in shell steps. **Zero** declare a job
`container` or `services`. Counts overlap and include conditional steps.
Service containers alone would leave all twelve Docker workloads to address.

For example, [Rust CI](../../../.github/workflows/rust.yml) stops at the
toolchain action on line 157. Supplying it still leaves the cache action,
the Go-based workflow linter, native build dependencies, browser tests,
full-history checkout and 150-minute Rust and 75-minute VFS requests.
Test a representative build cold and warm before making it required.

## GitHub Actions comparison

| Area | Crab today | Consequence for migration |
| --- | --- | --- |
| [Events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows) | Manual, approved branch and tag pushes, same-repository PRs, UTC schedules and merge groups | Explicitly enroll updates and queue checks. Fork PRs, issue automation and workflow chains need another path |
| [Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax) | Typed inputs, expressions, job dependencies, outputs, matrices, fail-fast, concurrency and local reusable workflows | Only values known at planning can select runners or expand matrices. No cross-repository workflow calls. Some contexts such as `github.actor` are absent |
| [Limits](https://docs.github.com/en/actions/reference/limits) | 32 files, 1 MiB total, 32 expanded jobs, 256 dependency edges, 48 executable steps per job | GitHub allows 256 jobs from a matrix. Crab defaults jobs to 30 minutes and caps them at 60. Queue deadline one hour, run deadline six hours, subject to approval expiry |
| [Actions](https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax) | [Selected major tags](../../../crates/crab-server/src/actions/plan/catalog.rs) for checkout, setup-node, cache and artifacts. Local or same-server composite and JavaScript actions with main and post | No transparent Marketplace downloads, Docker actions or JS pre-hook. Mirror compatible actions. Built-ins reserve their names and reject unknown SHA pins. Preserve exact pins when adding support |
| [Runners and containers](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idcontainer) | One approved Linux image. Extra labels map to that image. No job-selected images, services, runner groups, Windows or macOS | Route by real capability. Do not pass the host engine socket into a job. Custom tool images require operator enrollment |
| [Checkout](../../../crates/crab-server/CELLAR.md#step-execution) | First step, contents read, retained commit, optional history, no Git credentials. 256 MiB pack, 64 MiB per file | Submodules omitted and LFS/Xet pointers stay pointers. Offer bounded, verified data selection for large repositories |
| [Artifacts and cache](../../../crates/crab-server/docs/checks.md#workflow-artifacts) | Attempt-scoped ZIPs, digest verification, retention, base-cache reads for PRs. Up to 1,024 regular files and 16 MiB per upload or cache selection | Large build caches can skip saving with a warning. No general cross-run artifact download. Measure actual reuse and retained bytes |
| [Operations](../../../crates/crab-server/docs/checks.md#browse-native-runs) | Graph, live log pages, annotations, skipped events, cancellation, full, failed-only or individual job reruns | Log text redacted by default. Summaries discarded. Native API differs from [GitHub workflow REST](https://docs.github.com/en/rest/actions/workflows) and [gh coverage](../../../crates/crab-server/docs/github-api.md) excludes Actions |
| [Identity](https://docs.github.com/en/actions/concepts/security/openid-connect) and [environments](https://docs.github.com/en/actions/concepts/workflows-and-actions/deployment-environments) | Workflow secrets, variables and token evaluate empty. Preview lists unset names. Write scopes rejected | No native cloud identity exchange, protected deployment job, environment reviewer or credential release. Server sign-in and runner enrollment solve different problems |

## Production gates in priority order

### 1. Prove reliability on the exact release

The [older ARM64 trials](crab-actions-runner.md#arm64-qualification-on-2026-12-24)
record 15 sandbox tests passing on repeat. An earlier run saw lease expiry,
a leftover container and unexpected PR work. The [0.5.0 benchmark](../benchmarks/forgemark-cellule-f104f938-rustfs.md)
qualifies Git behavior. Treat the new executor, AMD64, independent hosts,
upgrade and production signing as open gates. Use a [fresh fleet](../../../crates/crab-server/CELLAR.md#dependency-pins).

* Automate the [smoke test](../../../crates/crab-server/examples/actions/README.md)
  on dedicated Linux ARM64 and AMD64. Verify push, manual run, retained
  rerun, PR and queue replacement against expected SHAs and ZIP digests.
  Bind results to build, runtime, architecture, images and catalog.
* Interrupt start, renewal, log storage and cleanup. Kill a runner, restart
  the API and partition peers. Require zero duplicate launches after
  ambiguous replies, zero stale green checks and zero stranded claims or
  containers after recovery. Record time to recover and all failed trials.
* Test queue saturation **with Git traffic**. [Direct pushes and file edits](../../../crates/crab-server/docs/checks.md#trusted-branch-pushes)
  can fail at 100 queued runs. A merge or [grouped push](../../../crates/crab-server/src/api/actions_tests.rs)
  can complete without its run. Preserve durable evidence of missed work,
  provide bounded catch-up and keep required checks pending until verified.
  Decide explicitly when CI may block a Git write.

The [collector and commands share a user](../../../crates/crab-server/CELLAR.md#step-execution).
A signed host report authenticates its sender. It cannot prove that
adversarial project code left the collector's observations intact. Keep
forks out of this trust domain and verify release artifacts independently.

### 2. Make capacity a fleet decision

One or two [slots](../../../crates/crab-server/CELLAR.md#concurrent-jobs)
per server, each two CPUs and 4 GiB, constrain throughput. Remote API peers
track their own demand. Two APIs sharing a runner can overcommit it.
The [Helm profile](../../../crates/crab-server/deploy/helm/crab-server/actions.md)
routes to private peers. A runner is a trusted peer with data and signing
access. Treat it as privileged infrastructure.

At ten minutes of slot occupancy per job, two slots provide at most 12
jobs/hour. A burst of 20 independent ten-minute jobs takes ten waves.
The last wave starts after 90 minutes, past the deadline for fresh
single-job runs. These are idealized bounds, before checkout and cleanup
overhead. More API replicas alone cannot guarantee more starts.

* Keep repository policy and attempt identity in Crab. Use Cellule's
  placement and fencing underneath a shared admission decision for each
  runner pool. Match architecture, tools, trust and resource limits.
  Queue excess work before issuing short execution leases. Enforce
  per-organization quotas and fair service. Drain before scale-in.
* Measure ready demand, oldest wait, startup, utilization, lease loss,
  cleanup backlog, missed triggers and Git latency by pool. Compare with
  [GitHub's scale sets](https://docs.github.com/en/actions/concepts/runners/actions-runner-controller).
  Test two API hosts and multiple independent runners at saturation,
  then lose one. Require bounded recovery and no duplicate grants.
* Meter idle, cold, warm, rerun and cancellation separately. The
  [historical small run](crab-actions-runner.md#storage-and-timing) counted
  431 GET, 6 HEAD, 44 LIST, 195 PUT and 27 DELETE including background
  and UI traffic. It predates the push log and current SDK. Rebaseline
  requests, ranges, retries, transferred and retained bytes per successful
  job on small and large repositories. Include three-second run alarms,
  log readers and PR refresh fan-out. Preserve the existing
  [unchanged-workflow push budget](../../../crates/crab-server/src/api/actions_tests.rs)
  of at most 15 extra counted requests in its isolated test.

For a first sizing exercise, 40 ten-minute jobs per hour at 70% target
utilization need at least 10 effective slots before failure reserve
(`ceil(40 × 10 / 60 / 0.70)`). This is an example demand model. Verify
actual placement and throughput before sizing a deployment by host count.

### 3. Make migrations predictable

Expose one compatibility report backed by the Rust planner. Separate
discovered, planned, approved, executable and successful. Explain missing
mirrors, effective timeouts, tools, network, cache budgets and unset inputs.
Use the same corpus as a regression test. Start with smoke and Node,
then a pinned Rust toolchain, a measured compiler cache and a Linux build
of this repository. Add an isolated image builder for Docker workflows.
Offer reviewed job images and service containers when customer workloads
justify them. Keep untrusted fork jobs away from trusted caches and release
authority until independently qualified.

### 4. Own delivery from artifact to rollback

Use one run view for native and connected jobs. Show the tested SHA,
executor, approval, logs or provider link and the exact artifact promoted.
Start with a connected deployment. Then add protected environments,
independent review, scoped short-lived job identity, audited secret access,
and per-environment serialization. Promote an immutable digest through
staging and production. Reconcile uncertain provider replies before retry.
Require a health check and a recorded rollback to the last healthy digest.

**Acceptance test.** Merge an approved candidate, deploy its exact digest
to staging, deny an unauthorized promotion, approve production, interrupt
the response, verify one deployment and roll back on a failed health check.
The team should be able to reconstruct every decision in Crab.

## Evidence from this audit

| Check | Result |
| --- | --- |
| Embedded UI build and Actions component logic | Build passed, 23 tests passed |
| [Collector](../../../crates/crab-server/tests/actions/workspace.test.cjs) | 75 passed on macOS, one Linux process-group test skipped |
| [Qualification scripts](../../../crates/crab-server/tests/actions) and [release catalog](../../scripts/tests/test_verify_actions_catalog.py) | 56 and 21 Python tests passed |
| Isolated Rust planner | 54 tests passed, including the [GitHub language comparison](../../../crates/crab-server/src/actions/plan/language_tests.rs). The harness omitted server runtime binding |
| Server Actions and upstream child execution and allocation tests | Stopped while queued for shared compiler memory. No result |
| Linux execution on this pin | Unverified. The available Docker engine lacked `runsc`. No live deployment, failure or multi-host trial was performed |
