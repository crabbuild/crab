# Crab Actions: Cellar sandbox runner design and implementation plan

Phases 0–5 work from end to end on one ARM64 Linux host. Crab Server runs
unchanged workflows in gVisor sandboxes on branch and tag pushes,
same-repository pull requests, merge queue candidates, manual dispatches
and UTC schedules. Required checks gate merges. Public and private
repositories both require an operator to sign an
[approval](../../../crates/crab-server/CELLAR.md#actions-executor-enrollment) of
the workflow. The [workflow guide](../../../crates/crab-server/docs/checks.md#inspect-native-workflow-sources)
lists what a workflow can use.

### Phase 6 progress

| Part | State |
| --- | --- |
| Shared and JavaScript actions, original setup-node, computed matrices, extra runner labels, 48 steps and base-branch caches | Passed on ARM64 Linux with gVisor at `7f6245c754f` |
| Upgrades from `2436c91f158` to `7f6245c754f` and from there to `41ff33f4fe0` | Each passed with two unfinished runs on the same storage |
| UTC schedules and pushed tags | Passed on ARM64 Linux with gVisor at `41ff33f4fe0` |
| Signed public same-repository CI | Push and open PR refresh passed on ARM64 Linux with gVisor at `2c1bc733dc5` |
| Fork pull requests | Disabled |
| AMD64, several hosts, simultaneous server versions and production media or keys | Not qualified |

### ARM64 qualification on 2026-12-24

At `7f6245c754f`, all 15 Linux sandbox tests and 13 recovery trials
passed. Both upgrades retained completed runs, checks, logs and artifacts,
cancelled unfinished runs and refused an old rerun with HTTP 409. After
reapproval, a new pull request restored the base branch's cache, passed
its required check and merged.

At `41ff33f4fe0`, a signed `* * * * *` schedule appeared at the next
UTC minute, 11.9 s after readiness. The job verified the trusted branch tip
and printed the expected checkout marker. A Git push with an annotated
release tag and an unrelated tag started only the approved job. It verified
the tag ref, detached checkout and commit SHA.

In Chromium, both previews showed the plan digest. The event filter
isolated the schedule. The run page showed its UTC line and the cache
page linked separate entries to the schedule and tag. The log showed
output before the step ended. A second tag outside the reviewed plan
appeared under events without a run.

At `2c1bc733dc5`, the HTTP test made the repository public with a PR
open. The next base push ran the approved workflow and refreshed the
PR's test merge. Both reported successful checks. The full combined
test recorded 1,285 GETs (513 range reads), 126 HEADs, 248 PUTs, 135 LISTs
and 20 DELETEs. It read 1,340,913 bytes and wrote 130,748 bytes.

The tag deletion regression covers a push with both lightweight and
annotated tags. The server retains the original tag object for receipt
verification and its peeled commit for checkout and browse indexing.
The retained ref copies both IDs from the pinned Git snapshot.

All 15 Linux sandbox tests passed together on repeat at `2c1bc733dc5`.
Each left zero containers. On the first pass, a node lease expired during
manual dispatch (HTTP 503) and the PR opening test received unexpected
work. Both passed in isolation before the full repeat. The lease failure
left an exited container that the operator removed. The cause of the
unexpected work remains open.

### Storage and timing

At `7f6245c754f`, the small push and run took 8.5 s on repeat and used
431 GET, 195 PUT, 44 LIST, 27 DELETE and 6 HEAD. The proxy counted 753,099 bytes
sent and 461,555 received. With concurrent builds on the shared host,
the first trial took 35.7 s and used 516 GET, 234 PUT, 57 LIST, 32 DELETE
and 6 HEAD requests. Both include background work and run-page reads.

The first run at `41ff33f4fe0` took 29.2 s (514 GET, 233 PUT, 55 LIST,
32 DELETE and 6 HEAD). Two repeats per build under concurrent compilation
showed overlapping times. These samples include idle traffic and polling.

| Push through completion under load | Time | GET | PUT | LIST | DELETE | HEAD | Bytes sent | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `7f6245c754f` | 22.2 s | 475 | 216 | 47 | 30 | 6 | 808,511 | 504,768 |
| `7f6245c754f` | 18.6 s | 465 | 212 | 46 | 30 | 6 | 790,134 | 494,075 |
| `41ff33f4fe0` | 22.2 s | 456 | 210 | 48 | 29 | 6 | 785,844 | 491,948 |
| `41ff33f4fe0` | 20.6 s | 458 | 212 | 47 | 30 | 6 | 780,985 | 490,549 |

| Median of 15 Git pushes on repeat at `7f6245c754f` | Actions off | Actions on |
| --- | ---: | ---: |
| Approved branch | 0.220 s | 0.292 s |
| Other branch | 0.235 s | 0.300 s |
| Approved branch, 30 ms extra per storage request | 1.761 s | 1.883 s |
| Other branch, 30 ms extra per storage request | 1.788 s | 2.198 s |

### Integration with the Repository Cell push log

The measurements above predate [the push log](https://github.com/crabbuild/crab/pull/1027).
They also predate the current Cellar revision. Pushes follow two paths.

| Publication | What commits the event |
| --- | --- |
| Logged branch and tag updates | `git_log::Append` checks each event against its transaction, reserves capacity, advances the known workflow identities and queues the event with the accepted ref. Planning reads the owner's Git view while installation is pending. |
| Direct publication | The Repository Cell reserves the event before publishing. Completion verifies the plan receipt, discovers changed workflows and releases the event to planning. |

An update that needs a private root or a fresh workflow snapshot retries
directly after the log settles. A refused append rolls back its reservations.
A repeated Cell request reads its original receipt. A replay from Git checks
the wire request against the accepted transaction on either path. An annotated
tag keeps both its tag object and the commit the runner checks out.

See [the append and replay tests](../../../crates/crab-server/src/cells/repository/git_log/tests.rs)
and [the Git and HTTP tests](../../../crates/crab-server/src/api/actions_tests.rs).

The sections below keep earlier decisions and measurements with their dates.

The original design used `origin/crab-v2` at `395a4487745`. The 0.2.2
qualification uses `origin/main` at `ec94a4feb8a` plus the local Actions changes.
Previous qualifications used the published `cellar-main` SDK and the `cellar-container`
adapter at [0.3.0](https://crates.io/crates/cellar-main/0.3.0), built from
`3c4decf8d8ca58e49d552130a6edbc8b084bf345`. Results for 0.2.4 use
`ad6ec5a6cdc722787bc792cfb21d255d854ac790`. Earlier results for 0.2.2
refer to `f8ce5f3e59754919ab6d3c44f81686c0f628fcc9`.

See [Phase 0 results and remaining gates](#phase-0-results-and-remaining-gates).

## 1. Outcome and delivery scope

Push an existing repository to Crab Server and run its original `.yml` and
`.yaml` files in `.github/workflows/` without changing a byte or using GitHub.
The contributor sees live logs, can cancel or rerun a workflow, and sees a required
check for the exact tested revision before merging. The existing external
GitHub Actions integration remains optional and has a separate check identity.

On a server with native Actions enabled and a qualified runner pool, discovery
and execution of supported workflows are automatic. Require no file conversion,
Crab-specific lockfile, special runner label, replacement `uses:`, per-workflow
registration, GitHub account, App, token, mirror or hosted runner. Ship the
standard images, tools and action catalog through a distribution channel
independent of GitHub. A fresh install, upgrade, cold run and retained rerun
must work with GitHub services unreachable.

The first release must pass the unchanged Linux CI corpus in section 10.
A shell-only demo is an internal milestone. Publish compatibility by workflow
feature, action revision and inputs, runner image and service API. Show gaps
before execution wherever they can be determined. An arbitrary script that
requires a live GitHub resource cannot run independently until that dependency
is available elsewhere. Never silently skip it, rewrite source or dispatch
to GitHub. Ordinary project dependencies such as npm still need an allowed
registry or local mirror.

| Capability | First release, private same-repository CI | Subsequent qualification |
| --- | --- | --- |
| Runner | Standard Ubuntu labels on isolated Linux images | Additional images, macOS, Windows and operator-defined labels |
| Workflows | Shell, JavaScript and composite steps, expressions, matrices, dependencies, local reusable workflows | Cross-repository reusable workflows, Docker actions and services |
| Events | Branch push, pull request and manual dispatch with filters and inputs | Merge queue next, then schedules, tags, forks and public repositories |
| Source | Native Git checkout at the event revision | Additional repositories, submodules and LFS/Xet hydration |
| Services | Live logs, outputs, artifact transfer, dependency caches and read-only job identity | User secrets, approvals, write permissions, deployments and cloud OIDC |

Cellar allocates, fences and retires sandboxes. Crab owns workflow interpretation,
admission, credentials, check provenance, retention and the browser experience.
Keep one native execution path. No job receives an operator credential, host
mount, Docker socket or privileged access. Section 9 distinguishes implemented
planning and qualification from proposed execution behavior.

## 2. Evidence and existing owner boundaries

The original audit identified the following owners. The CI connection boundary
reflects the provider-neutral pipeline API on the qualification revision.

| Surface | Existing behavior and source | Reuse or change |
| --- | --- | --- |
| Cell composition | `crates/crab-server/src/cells/runtime.rs`: external Cellar node, native class graph, `containers: None`, empty container declarations | Wire the engine and execution class deliberately |
| Cell dispatch | `crates/crab-server/src/cells/address.rs`, `application.rs`: Repository/Directory/Organization addresses; synchronous transactional commands and bounded replies | Add the run authority and asynchronous orchestration outside SQL callbacks |
| Durable recovery | `crates/crab-server/src/cells/application/issue_transfer_recovery.rs`: alarm-driven cross-Cell delivery and acknowledgement | Follow its transactional outbox pattern; coordinate the single alarm deadline |
| Publication events | `crates/crab-server/src/git/receive/publish.rs`, `server/webhooks.rs`: reserve before publication; require exact immutable publication receipt | Native trigger reservation must not depend on a webhook subscription |
| Connected CI | `crates/crab-server/src/api/integrations/pipelines/mod.rs` and `crates/crab-server/src/cells/repository/integrations/pipelines.rs` | Preserve dispatch identity, provider build binding and exact-SHA confirmation. Native workflows require no connection. |
| Required checks | `crates/crab-server/src/cells/repository/checks/required.rs`: one Repository snapshot for head/candidate reports | Add native workflow provenance; preserve the final publication check |
| Queue candidates | `crates/crab-server/src/api/pulls/candidate.rs`, `auto_merge/queue.rs` | Reuse the exact prepared candidate and its live prefix/order proof |
| Machine identity | `crates/crab-server/src/auth/git_tokens.rs`: deploy/automation credentials deliberately Git-only | Add narrow attempt grants; do not widen existing tokens |
| UI | `packages/ui/src/features/settings/integrations.tsx`, `features/pull-requests/checks.tsx`, `lib/repository-route.ts` | Reuse check presentation; add native run navigation and controls |
| Local pipelines | `crates/crab-workflow/src/{yaml,scheduler,executor}.rs`: `crab.yaml`, local DAG and stage execution | Leave its grammar and local scheduler contract with that product |

### Pinned Cellar dependency contracts

Primary sources, pinned to the dependency source revision:

- [Named allocation and cleanup contract](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-container/allocations.md).
- [Bounded child executor](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-container/child_executor.rs).
- [Native container and process API](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/application/containers/mod.rs).
- [Native engine and isolation configuration](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/mod.rs).
- [Provider capability and qualification matrix](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-container/compatibility.md).
- [Sandbox execution authority tests](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/runtime/sandbox_execution_tests.rs).

Those contracts establish the following boundaries:

1. `SandboxCatalog` records durable parent/child identities and generations.
   `Application::sandbox_executor` registers the dedicated child executor.
   Register the executor on both orchestration and execution hosts.
2. `start_child`, `inspect_child`, `execute_child`, and `destroy_child` exist.
   Child calls authenticate their parent incarnation, generation, configuration
   digest, and execution scope. Ordinary calls cannot invoke the dedicated class.
3. Named-child output/bodies are bounded to 64 KiB and encoded messages to
   256 KiB. Process, socket, and stream handles do not cross child calls.
   The bounded child operation set does not expose native `monitor` or an
   arbitrary background-process handle.
4. An uncertain create or command is not automatically replayed. A proven
   pre-submission capacity refusal permits a later retry of that reservation.
5. Parent retirement and failed explicit destruction retain framework cleanup
   work independently of application alarms. Confirmed retirement requires
   evidence for the exact resource, rather than a successful DELETE response.
6. Dropping native `Exec` releases streams without killing the process. Dropping
   `monitor` stops waiting. Neither is CI cancellation.
7. Cell durability does not imply native process or filesystem restoration.
   Capacity placement does not migrate a running process.
8. Native class configuration can require an OCI runtime such as `runsc`; startup
   fails when the daemon lacks it. Linux resource and network guarantees must be
   qualified on the actual deployment. Development on macOS is insufficient.

### Managed execution contract

[Cellar PR #389](https://github.com/crabbuild/cellar/pull/389) shipped in
[0.2.1](https://github.com/crabbuild/cellar/releases/tag/v0.2.1).
`ChildExecutor::native_with_executions` opts a dedicated native class into
the following operations through `SandboxCatalog::execute_child`. The ordinary
constructor keeps its original permissions. Crab's serving deployment still
has no Engine or execution class. Do not enable one before the Linux profile,
routing and retirement gates pass.

| Operation | Required contract |
| --- | --- |
| Submit execution | Bind one durable execution ID to the child generation and command-manifest digest; record intent before process creation; duplicate submission observes the original and cannot execute again |
| Observe execution | Bounded observation returns pending/running/terminated/unknown, assigned engine/container identity, exit code or signal when proven, output position and execution revision; absence is never exit zero |
| Read output | Read up to 64 KiB with a validated monotonic cursor, channel and sequence; retain bounded host-owned output until acknowledgement; reads do not create/resume compute |
| Acknowledge output | Advance a durable cursor only after the application proves the immutable output chunk/manifest entry committed; replay returns the same acknowledgement |
| Cancel execution | Bind cancellation to the original execution; persist intent before effect; prevent delayed submission after cancellation and report process termination separately from confirmed sandbox retirement |

An entrypoint/step executor runs entirely inside the sandbox. Host-owned process
observation and output collection outlive individual control invocations; they
use Cellar execution domains and joined shutdown, not detached application tasks.
If node loss prevents recovery of process identity, exit evidence or unread
output, observe `unknown`, retire the sandbox and report infrastructure failure.
The API must never recreate the process while recovering that execution ID.

Use bounded encrypted local spooling for output that cannot yet reach object
storage; keys stay on trusted infrastructure. Spool exhaustion or an unavailable
output sink stops the workload and produces an unsuccessful result. The first
release collects output on the trusted host and redacts before immutable upload.
Job code has no log-upload credential, host spool path or object-store key.

Require a configuration digest that names the execution permission and
isolation profile. Cellar refuses every action on a sandbox once this digest
changes, including its removal. Keep it the same across approvals, and let
each start name its approval, which the host compares with its own. Keep the
terminal record until confirmed child retirement.
The Linux probe must test output, exit and cancellation races within ordinary
handler budgets. A sandbox self-report cannot prove success.

## 3. Architecture and ownership

The proposed product adds two native Cell classes: `ActionRun` and a dedicated
`ActionSandbox` execution class. Each workflow-run attempt has one ActionRun;
each runnable job attempt has its own sandbox child. Logical run/job identifiers
remain independent of Cellar's allocation generation and container run number.

Name an ActionRun from the repository UUID, logical run UUID and run attempt;
bind all three in its initializer and route checks. A user rerun gets a new
ActionRun identity, while the Repository index presents one logical run history.

```text
Committed Git or PR event → Repository Cell
  ↓ durable start outbox
ActionRun Cell → SandboxCatalog → authenticated allocation
  ↑                                      ↓
  └─ execution and retirement proof ← ActionSandbox
                                         ↓
                       Isolated step → bounded logs → storage

ActionRun Cell → durable result outbox → Repository Cell → check
```

| Owner | Canonical responsibility |
| --- | --- |
| Repository Cell | Workflow identity/path registry, trigger admission, Actions policy, run index, repository-wide job permits, durable start outbox, current required-result selection and check publication |
| ActionRun Cell | Immutable captured execution plan, job states, attempts, acquired permit receipts, sandbox catalog, deadlines, cancellation and durable result-publication outbox |
| Cellar | Sandbox allocation, authenticated child dispatch, activation authority, capacity placement, resource lifecycle and cleanup |
| Trusted runner host | Engine-backed job observation, bounded log transport, checkout admission and correlation to the assigned attempt |
| In-sandbox step executor | One assigned job, action lifecycle, shell steps, environment files, outputs and progress |
| Object storage | Verified catalog content, plans, log chunks, artifact manifests and scoped cache entries |

Repository and run Cells exchange idempotent messages. There is no transaction
spanning those Cells. Every source-side decision and pending delivery commit
together; the destination retains a permanent domain receipt before source ack.
Ordinary transport receipt expiry cannot permit a duplicate run or check result.

The Repository Cell never waits for a build, sandbox startup, or log stream.
The ActionRun never holds a SQLite transaction across a provider/network effect.
Persist the next recovery deadline before an external action, then revalidate
authority and the original attempt before recording its response.

Keep current catalog/account/team authorization in the existing `app`/auth
boundary. Short host-authorized admission/renewal operations check those owners
under the existing policy leases, then bind a limited grant to the saved run.
Repository Actions policy cannot independently invent human membership or keep
an old catalog grant alive. The run and sandbox classes accept only
host-authenticated, target-bound control; a caller-supplied run UUID is no grant.

### Process topology

Use the [private runner](../../../crates/crab-server/CELLAR.md#private-actions-runners)
through the `crab-server runner` subcommand.
It starts a Cellar execution node and private health/peer transport, without
public repository routes. Share native application registration and product
contracts with the serving process. Avoid a second package or a public runner
registration API until another consumer requires one.

Serving nodes admit orchestration and repository operations without an engine
socket. Runner nodes declare the execution class, approved image/runtime and
hard engine capacity. Phase 0 must prove Cellar class/capacity routing prevents
execution landing on a serving node and still routes cleanup to full nodes.
The combined server and executor remain available for single-host trials.

A runner is an operator-enrolled Cellar fleet member, using the existing mTLS
peer boundary. This design initially serves one operator trust domain. A fleet
peer is privileged infrastructure; this is not enrollment for arbitrary
third-party machines with access to only one repository.

### Small implementation ownership map

- `crates/crab-server/src/actions/`: parsing, validated plan, execution policy,
  native driver and output transport; split only around actual responsibilities.
- `crates/crab-server/src/cells/repository/actions/`: registry, admission, run
  index, outboxes and provider-bound check receipts.
- `crates/crab-server/src/cells/actions/`: ActionRun state, scheduling and recovery.
- `crates/crab-server/src/api/actions/`: repository-authorized HTTP presentation
  and commands, checkout and output capability admission.
- Existing `auth/`, `git/`, `server/`, `cli/`, and deployment owners retain their
  respective boundaries. Package the sandbox step executable from this product
  in its approved immutable image; it carries no fleet or check authority.
- `packages/ui/src/features/actions/`: workflow/run/job pages; use the existing
  repository routes, request state, submissions and check components.

These are implementation destinations, not a requirement to create every file
before the first vertical slice. Export cross-crate types only for real consumers.

## 4. Workflow definition and trust

Discover both YAML extensions directly under `.github/workflows/` in the
captured Git tree. Index paths on import or enablement without replaying
history. Reconcile additions and removals on each event. Preserve original
bytes and source locations alongside the normalized plan digest. Leave local
`crab.yaml` workflows with their existing owner.

Assign each discovered path a repository-scoped workflow UUID automatically.
Protect required identities separately. Deleting, disabling or renaming a
required workflow blocks its gate until an administrator updates the rule.
Reusing the path or display name cannot inherit a retired gate.

### First-release compatibility contract

This file must run unchanged with an ordinary Node project and lockfile.

```yaml
name: CI
on: [push, pull_request]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with:
          node-version: 22
      - run: npm ci
      - run: npm test
```

Implement the [workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)
and [context evaluation rules](https://docs.github.com/en/actions/reference/workflows-and-actions/contexts)
for the following cases. Freeze reference versions and expected behavior in
the release corpus. Reject duplicate keys, cycles, invalid paths and unbounded
expansion. Preserve `on` as a key and accept scalar inputs such as the numeric
Node version above.

- Parse scalar, list and map triggers, branch/path filters and exclusions,
  PR activity types and typed `workflow_dispatch` inputs. Evaluate filters
  against the captured event and changed paths. Incomplete comparisons must
  never be interpreted as an empty change set.
- Honor `name`, `run-name`, `defaults.run`, `env`, `permissions`, `concurrency`,
  `runs-on`, `needs`, `if`, timeouts, `continue-on-error`, IDs, inputs and outputs.
  Evaluate expressions at the correct workflow, job or step boundary. Cover
  `github`, `runner`, `env`, `inputs`, `matrix`, `strategy`, `job`, `steps` and
  `needs`, status functions and workspace-dependent functions such as `hashFiles`.
- Expand static matrices including `include` and `exclude`. Apply `max-parallel`,
  `fail-fast` and concurrency group cancellation through the existing scheduling
  owners. Resolve local `workflow_call` files at the caller revision with typed
  inputs, outputs and non-escalating permissions. Bound nesting and fan-out.
- Resolve `ubuntu-latest` and `ubuntu-24.04` to published, tested image digests.
  List each image's tools and runtime versions. Missing labels, unsupported
  inputs, permissions or syntax produce a file, line, reason and remediation.
  Reject the affected workflow as a whole, including unsupported matrix legs.
  An unrelated valid workflow can still run.

### Resolve actions without GitHub

Ship a signed, versioned catalog with the server release. It maps
`owner/repo[/path]@ref` (including tags and full commit SHAs) to immutable
content, metadata, runtime, dependencies, license and provenance. The operator
can install the complete bundle from Crab distribution or offline media.
Include images, JavaScript runtimes, tool distributions and nested actions.
Verify signatures and every digest before activation. Record redistribution
rights or provide a separately tested compatible implementation with explicit
provenance. Full SHA pins require the original verified action tree. If it
cannot be distributed or run independently, reject that pin. Never substitute
another implementation under a commit identity.

1. Resolve every external reference against one local catalog snapshot. Bind
   the selected revision, bytes, transitive dependencies, tool versions and
   image digest into the plan before allocation. Resolve local actions at
   `./path` from the captured repository and verify their metadata at use in
   the checked-out workspace. Reject recursive references and path escapes.
2. Qualify `actions/checkout@v4`, `actions/setup-node@v4` with Node 22 and npm
   caching, `actions/cache@v4` and `actions/upload-artifact@v4` /
   `actions/download-artifact@v4` first. Exercise both tags and full SHAs.
   Later major tags share this implementation while their releases differ
   only in the JavaScript runtime and in inputs that planning refuses or that
   Crab does not need. Check the release notes before accepting another one.
   A copy of the action source alone is insufficient. For example,
   [setup-node v4](https://github.com/actions/setup-node/blob/v4/README.md)
   can fetch Node from GitHub on a tool-cache miss. Supply the tool locally
   and test from empty mutable caches.
3. Preserve tag resolutions across a retained rerun. New runs use the active
   signed snapshot. Retain referenced content through cleanup and rerun expiry.
   A revoked revision blocks execution with a reason. Never silently repin it.
4. Allow administrators to import reviewed additional action bundles through
   the same verification path. A missing revision fails locally with its exact
   reference. No runtime Marketplace lookup, GitHub download, registry proxy
   to GitHub or external-provider retry is allowed.
5. Take other actions from the repository with their name on this
   server, which administrators can import or mirror. Git verifies its content,
   and the plan pins the commit. A catalog name never resolves there, so no
   repository can replace a native action.

### Event and definition selection

| Event | Definition bytes | Tested source | Admission |
| --- | --- | --- | --- |
| Push | Captured pushed commit for ordinary runs | Exact committed new ref tip | Verified publication receipt; initial scope is branches |
| Pull request | Workflow in the captured PR merge tree | Synthetic merge of captured base and head | Current base/head/comparison revision, same repository |
| Manual dispatch | Selected authorized ref, with workflow present on default branch | Selected ref resolved once to a SHA | Current Write grant and validated inputs |
| Merge queue, later slice | Captured target-branch tip | Existing verified queue candidate | Live queue prefix, order/settings revision and candidate identity |

Follow [pull request event semantics](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request).
Use the existing Git merge owner to prepare and retain a two-parent test commit
for the comparison. Expose `refs/pull/<number>/merge` in the event and scoped
checkout, with the merge SHA in `github.sha` and the original head SHA in
`github.event.pull_request.head.sha`. A conflict blocks that run. Never replace
a failed merge with a head checkout. Keep this event distinct from a prepared
squash, rebase or queue candidate. Record explicit checkout overrides separately
and never credit a head-only checkout as testing the merge.

Show PR edits to workflows as untrusted runs. A required result must match the
authorized target-branch definition including referenced local workflows and
actions. If those bytes differ, run the authorized definition separately against
the same captured test commit for the gate, or block if it cannot be resolved
safely. Never promote the edited run. Include definition, resolved dependency
digests, event, tested SHA and policy revision in the result identity. Push and
manual results cannot satisfy a PR requirement by sharing a commit.

Target-branch/default-definition changes and required-policy edits reserve a
bounded re-evaluation sweep over affected open PRs. Advance the sweep cursor
with its admitted events in one transaction. Head pushes and PR retargeting
invalidate the prior comparison through the same owner. This recovery must not
depend on a browser visit or an enabled external webhook receiver.

Unknown or invalid required definitions block merge with a visible parse or
configuration error. No matched workflow, zero runnable jobs, skipped execution,
disabled Actions, or absent runner capacity can silently count as success.

### Trigger transport boundary

Automatic push events cover publications mediated by `crab-server`: HTTP Git,
browser edits, catalog S3 writes, pull request merges and SDK Git pushes using
that HTTP endpoint.
Direct object-store SDK mutations and `crab://` publication bypass the server
admission boundary. They do not have a guaranteed native push event in this
release. Imports/mirror backfills do not launch historical CI runs.

Branch/ref drift observed on reads or bounded reconciliation invalidates stale
requirements, but does not manufacture every missed direct-storage push event.
Use explicit dispatch for that source. Source storage owners remain privileged
outside the hostile job model. Extending automatic triggers to direct writers
requires a separately specified durable publication-event contract in the shared
writer/metadata owners, with their own consumers and GC proof.

### Step semantics

Run one admitted job per sandbox. Start with an empty workspace. Materialize
source only at the declared checkout step. Respect step order, `with` inputs,
action pre/main/post hooks, composite steps and cleanup after failure. Launch
each `run` in a fresh process. On the Ubuntu image use `bash -e {0}` by default
and `bash --noprofile --norc -eo pipefail {0}` for explicit `shell: bash`.
Apply workflow, job and step environment precedence and working-directory
defaults. Preserve workspace files between steps.

Implement bounded [workflow commands and environment files](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands)
including `GITHUB_ENV`, `GITHUB_PATH`, `GITHUB_OUTPUT`, `GITHUB_STATE` and
`GITHUB_STEP_SUMMARY`. Validate reserved names and isolate per-step files.
Treat outputs as untrusted data when evaluating downstream jobs. Job timeout
includes checkout and post steps. Hard retirement has a separate deadline.

Validate paths lexically before startup and against the sandbox filesystem at
use: relative working directories must remain inside the worktree after symlink
resolution. Never follow repository-controlled symlinks into runner control,
credential or spool paths. Background descendants cannot outlive job retirement.

## 5. Durable event, run and job model

All identities below are proposed internal records; use existing UUID, Git OID,
timestamp and bounded string types where suitable.

| Record | Essential facts |
| --- | --- |
| Workflow | Repository UUID, workflow UUID, path, enabled revision and authorized definition |
| Trigger | Stable source event ID, event kind, source publication/PR revision, actor and policy snapshot |
| Run attempt | Logical run UUID, monotonically increasing attempt, workflow/definition/plan and catalog digests, tested SHA, definition SHA, target kind, captured comparison and ownership epoch |
| Job attempt | Job key, matrix values, attempt, immutable profile digest, dependency outputs and outcome, absolute deadline, sandbox checkpoint and execution evidence |
| Publication | Run/attempt version, workflow identity, tested SHA, result digest, native provider identity and permanent receipt |
| Output manifest | Run/job/attempt, ordered chunk digests and sizes, final sequence, completeness and retention state |

Use indexed tables/pages for growing collections. Do not put all jobs, logs,
artifacts or run history in one document. Existing Cell request/result limits
remain hard boundaries. Large immutable definition/plan bytes live in object
storage with verified identities before their Cell pointer is committed.

### State transitions

Run execution states: `queued -> planning -> running -> completed`.
Run conclusions: `success`, `failure`, `cancelled`, `skipped`, `timed_out`,
`infrastructure_failure`, or `invalid_workflow`.

Job execution states: `blocked -> queued -> starting -> running -> completed`;
queued/starting/running may enter `cancelling` before completion. Evaluate
dependency conditions after their inputs settle. Default success conditions
skip dependent work on failure. Honor explicit failure and cleanup conditions
such as `always()` within the remaining authority and deadline. Distinguish
step outcome from conclusion after `continue-on-error`. Record skips and
matrix cancellations individually. A run whose jobs were all skipped yields
`skipped`, as on GitHub.

A run completes only after every job has a final disposition and cleanup is
accounted for. Whole-run cancellation wins over late completion. Otherwise
aggregate timeout, infrastructure failure, unhandled failure and success in
that order. Conditions cannot suppress infrastructure faults. A six-hour
absolute deadline covers planning, queues, checkout and execution. Cleanup
can continue after that deadline.

Track cleanup independently: `not_allocated`, `pending`, `confirmed`,
`needs_attention`. A terminal execution cannot erase pending cleanup or free its
capacity charge. A success remains ineligible for required-check publication
until its sandbox retirement is confirmed. Cancellation becomes terminal after
confirmed retirement; a permanently uncertain retirement is an infrastructure
failure with continuing cleanup and a visible operator action.

Retries create new attempt identities and fresh sandboxes. Explicit user reruns
create a new attempt with the captured source, plan, catalog and image.
Running a newer ref is a new dispatch. The first release has no automatic rerun
of entered commands. Pre-submission capacity refusal stays queued until the
queue deadline. Unknown execution outcomes require reconciliation and can never
be inferred successful from a timeout, missing heartbeat or missing container.

### Delivery and fencing

- Push reservation uses the immutable publication plan ID and ref update index.
  PR events use repository UUID, PR UUID/number, activity/comparison revision
  and event kind. Manual/rerun commands use the existing submission identity.
- Repository admission transaction reserves a run index row, queued check and
  start outbox. An ActionRun initializer accepts only the exact saved digest.
  Destination duplicate delivery returns the same run, including after restart.
- Run initialization and each job transition install their next alarm/wake in
  the same transaction. Reconciliation is bounded; notification is only a hint.
- Each external reply is checked against the run attempt, job attempt, sandbox
  generation, profile digest and current cancellation/policy fence.
- A terminal result and its result outbox commit together. Repository receipt
  publication rechecks source eligibility and writes the check/provenance
  pointer atomically. Retrying the message cannot create another selected result.
- New PR heads, target definitions or queue candidates fence old eligibility
  immediately in the Repository owner, even if sandbox cancellation is delayed.
  Late results remain historical and cannot overwrite the current requirement.
- Revocation has a finite admission lease. Jobs renew authority through short
  trusted control calls; failed renewal stops new steps and starts retirement.
  It cannot recall bytes already read or side effects already performed.

Admission leases have a monotonic deadline enforced on the trusted runner host,
independently of the serving/run Cell's reachability. Control loss cannot extend
the lease or the absolute job deadline. Fencing rejects further output/check
publication immediately; physical termination can remain uncertain during a
host/engine failure and continues as cleanup work. Do not claim instantaneous
revocation of an already accepted remote side effect.

Selecting a new eligible run/rerun immediately advances the requirement's
selected-attempt pointer to queued. Its previous success stops qualifying before
new compute begins. Selection is scoped to workflow, authorized definition,
tested SHA, target/comparison and policy identity; an unrelated event cannot
replace that pointer by sharing a display name. Terminal run erasure retains
minimal admission/result tombstones so delayed events cannot recreate old work.

Cancellation linearizes in the Repository decision before returning accepted:
it revokes admission and fences the selected result, then delivers cancellation
to ActionRun. If successful result publication already committed, cancellation
returns `already_completed`; otherwise cancellation wins over late completion.

Repeated cancellation recovers that same decision. A rerun is refused while an
older attempt has unconfirmed retirement, preventing duplicate live workloads.
Concurrent rerun submissions use the logical run revision; only one advances
the attempt.

Rerun does not renew expired source retention or old authority.

### Alarm ownership

The Repository class already uses its alarm for issue-transfer recovery. Add a
bounded earliest-deadline composition for existing and Actions work; do not
overwrite another owner's alarm or introduce independent `set_alarm` writers.
Preserve organization recovery behavior. ActionRun owns one alarm that combines
its scheduling, deadline, delivery retry and cancellation work. Cellar's sandbox
cleanup continues through its independent internal maintenance mechanism.

## 6. Execution and failure contract

### One job attempt

1. Validate its current repository/policy lease, definition, dependencies,
   concurrency permit and absolute deadline. Persist startup intent.
2. Reserve the named child and immutable profile parameters. Reconcile a
   retained reservation before issuing another effect.
3. Start the pinned image with verified action content, job-scoped service
   endpoints and the captured event. Verify that all inputs still match the plan.
4. Execute the ordered steps and hooks from section 4. At checkout, verify
   HEAD against the approved revision before the next step. Apply conditions
   and time budgets. Terminate descendants on cancellation or deadline.

5. Collect output and step evidence through the Phase-0-qualified transport.
   Obtain host-observed termination for the assigned execution, seal output,
   and persist completion intent. An in-sandbox HTTP callback alone is not a
   provider-authenticated successful check.
6. Destroy the exact child; confirm retirement through Cellar. Publish the
   eligible result through the durable Repository outbox/receipt.

The step executor carries no check-publishing credential or fleet identity.
Job-controlled input cannot select another attempt, object prefix, unapproved SHA,
image, runtime, profile, or provider. Results bind observed execution to the
assigned test; they do not attest that arbitrary project tests are honest.

### Long-running execution and logs

Use short durable control invocations around the job lifetime. The implementation
must prove that a job longer than the normal handler/client budgets continues
under its declared lifetime and remains observable after a control invocation
ends. Do not increase every Cell budget to the maximum CI duration.

The in-sandbox agent executes steps. Trusted hosts collect logs and observe
termination. The [live Linux test](#live-linux-cellar-probe) covers synthetic
output. Sandbox messages alone cannot authorize a successful check.

Cancellation persists intent before signalling or destruction. A lost response
leaves cancellation pending. On host/owner loss, recover control state and
observe the original execution; if continuation cannot be proven, report
infrastructure failure and retire it. Never claim process or working-tree resume.

### Git retention and checkout

Captured SHA strings alone do not retain Git/Xet/LFS data. Reserve internal
`refs/crab/actions/events/<event>/...` roots for the captured commits
through the shared publication owner before releasing source protection. Runs
hold references to that capture; a rerun reuses it while retained. Validate the
namespace against receive, advertisement, GC and native read consumers.
The server's shared ref mutation policy rejects writes to the event tree
and its ancestors, including deletions. Sibling names such as
`refs/crab/actions/events-other` remain available. The server creates as few
of these roots as it can:

| Event | What keeps its commit |
| --- | --- |
| Manual run | A `source` root |
| Approved PR opening or update | A `source` root at the private test merge |
| Push to an opted-in branch | The branch. If it is rewritten or deleted, one `before` root at its previous tip keeps the commits of all its events |

Crab reads the workflow definition from the same commit. A root is expensive:
it stores the object list of its whole history, and each later ref capture
lists its head object even after its deletion.
Merge queue events still need capture.
Hosted Git filters the event tree from both upload
and receive advertisements. Fetch uses the same filtered roots for native
and planned object selection. The server's current and cached browse readers
exclude event roots before binding the commit graph or walking history.
Projected ref rows omit the same namespace. Direct storage, SDK access,
other read surfaces and the complete GC lifecycle still need verification.
Internal root publication must not recursively trigger another workflow.

For a server-mediated push, reserve the event before publication. A publication
that rewrites or deletes a branch with events creates the previous-tip root in
the same receipt-bound Capsule ref transaction as the user ref update. Shared
write/ref/GC fences protect the transition; preserve acknowledgement of the
user's original ref commands.

For PR/manual/queue events, hold the existing source read-retention and ref/policy
leases until capture-root publication is proven, then commit/admit the event.
Release those guards only after durable roots exist or a proven nonpublication.
No later background task may try to pin a SHA already left unprotected.

The target recovery protocol below still needs reference accounting for
shared roots. A Repository alarm settles an uncertain manual capture from its
Git receipt.

Capture intent records the plan, exact before/after values and expected roots.
The reconciler admits work only from a matching committed publication receipt;
it retries observation after an uncertain reply. Confirmed nonpublication
retires unused intent.

An unknown plan remains quarantined, counted and visible;
receipt absence or elapsed grace alone cannot authorize root deletion or replay.
Capture roots and run references have a transactional reference index, including
pending run initialization, so expiration cannot race a newly admitted rerun.

These roots use ordinary Git refs in the existing Capsule format.
Phase 3 must prove the full retention closure through GC and compaction. Runtime
read-retention sessions alone are insufficient across owner loss. A required
new storage/GC contract must be resolved with its owning crate before execution.

The initial checkout route reuses upload-pack with an exact allowed ref/SHA
scope. Its token cannot enumerate unrelated refs, fetch unrelated objects, push,
or access API administration. Broader history, submodules and pointer hydration
are explicit capabilities. Initially refuse required large-file hydration with
an actionable error, rather than silently running tests on pointer text.

The official [checkout v4 URL builder](https://github.com/actions/checkout/blob/11d5960a326750d5838078e36cf38b85af677262/src/url-helper.ts)
requests `/{owner}/{name}` over HTTP without a `.git` suffix. The Phase 0
probe observed both `info/refs` and `git-upload-pack` at this address.
`crates/crab-server/src/git/mod.rs` requires the suffix in `transport_tail`,
`advertise` and `upload_pack`. The shared HTTP boundary uses it to resolve
repository identity. Phase 3 must serve the observed paths under the
job-scoped origin using the existing read owner. Test the action against
Crab with the assigned SHA, a moved branch and an expired grant. Keep ordinary
browser and Git authorization separate from job credentials.

At the declared checkout position, use an isolated Git process with clean
HOME/config, no hooks, submodule recursion or source-controlled filters.
Validate tree modes, attributes and control paths before materialization.
Implement the [checkout v4 input contract](https://github.com/actions/checkout/blob/v4/action.yml)
for default shallow checkout, path and credential persistence. The trusted
fetch grant stays private to that process. For default authenticated follow-up
Git reads, bind a job-scoped helper to the admitted Crab remote and revision.
Honor `persist-credentials: false`, remove helper state in post-job cleanup
and revoke access on termination even if cleanup hooks fail. No write grant.
Refuse unqualified fetch depths, refs and inputs explicitly.

Retain roots while a run can execute or be explicitly rerun. Expiration disables
rerun visibly, then releases roots only after terminal execution, confirmed
cleanup and no active output/checkout leases. Queue replacement cannot remove a
still-running attempt's captured source.

### Scheduling and capacity

ActionRun owns the expanded job graph, dependency outputs and matrix limits.
Only ActionRun schedules jobs. Repository admission serializes workflow and
job concurrency groups, including superseding pending work and fencing
cancelled attempts through the normal cancellation path. Repository
admission owns a bounded active-run window and a fair queue; multiple runs must
not multiply the repository's concurrency limit. Cellar supplies final engine
admission and compatible-node placement. No capacity is a queued state with a
deadline, rather than a busy-loop or permission to run on another profile.

Hold admission charges through uncertain startup and cleanup. Release exactly
once after proven pre-submission refusal or exact-resource retirement. Profile
configuration changes retain the original executor/image/configuration while
older generations still need observation or cleanup.

Repository job permits are durable, attempt-keyed receipts. Request them through
an outbox before sandbox admission and return them through a deduplicated release
after refusal/retirement proof. Their occupancy does not expire with the shorter
authorization lease. Distinguish a refused sandbox open from a refused
command on a ready sandbox. The latter leaves a live allocation, so the
permit must stay charged through a bounded retry of the same command or
confirmed retirement. Never replay an ambiguous command as a new attempt.
Queue overflow records a visible admission rejection and blocking result.
It cannot drop a publication event or overcommit compute.

The queued-run limit counts active records; terminal rejection tombstones do not
retain plans/logs or source roots. Refuse a new managed publication before its
commit if required capture/admission metadata cannot be durably reserved.

Once
Git publication is committed, return/recover its committed outcome and retain
the event's visible rejection or queue state; never report an uncommitted push
to hide a CI error. Account pending captures, cleanup and output staging by
repository and at fleet level to prevent many repositories exhausting the pool.

## 7. Credentials, isolation and output storage

### Trust and authorization

- Ordinary HTTP run/log reads require current repository Read. Dispatch, rerun
  and cancel require current Write initially; repository Actions policy and
  approved-profile selection require Admin. Infrastructure profiles are operator-owned.
  Use repository UUID and ownership epoch, not owner/name strings, as authority.
- Native orchestration/observation is host-authenticated. Public endpoints cannot
  create arbitrary ActionRun Cells or call the execution namespace directly.
- Checkout uses an expiring, attempt-scoped grant with revocation and exact
  resource ceilings. Trusted hosts collect/upload logs through private native
  authority; sandbox processes receive no output-upload grant. These paths
  cannot mint tokens or publish checks. Never expose operator storage/fleet credentials.
- Captured plans, parameter manifests and durable assignments contain grant IDs,
  not raw credentials. Deliver short-lived capability values only to their
  immediate consumer; persist digests or protected issuer state for verification.
- Recheck authority at dispatch, sandbox admission, checkout, control renewal,
  output disclosure and result publication. Repository archival/deletion,
  transfer, workflow disablement and grant revocation fence new effects and
  schedule cancellation. Coordinate these with the existing policy leases.
- Preserve existing Git-only deploy/automation and GitHub token semantics.
  Reuse auth key/verification mechanics where appropriate, not credential scope.

Policy changes revoke before acknowledging the edit. Capture the qualified
triggering account or organization automation identity and its issuance revision;
short renewals recheck its current repository grant and Actions ownership epoch.
Automation-triggered pushes remain admitted through their existing independent
automation grant and do not inherit a human bypass.

Repository deletion first
tombstones public access/admission, then cancels and drains Actions before final
source/output purge. Preserve a protected cleanup locator and original executor
configuration after catalog removal; cleanup must not require a live user grant.

Transfer cancels old-epoch work and starts new authority explicitly. Historical
output disclosure still follows current access to the transferred repository.

### Native job services

Populate `github.*`, `GITHUB_*`, `RUNNER_*` and the event JSON from the same
captured Crab event. Point server, API, Git and job service URLs at Crab.
Issue a short-lived Crab identity for `github.token` and `secrets.GITHUB_TOKEN`
with at most read access to the admitted repository content. Apply explicit
`permissions` reductions, including `{}`. Refuse unsupported grants. Never
substitute a user PAT, deployment token or external GitHub credential.

Give artifact/cache operations separate, expiring capabilities bound to the
job and allowed namespace. Implement only the service requests exercised by
qualified versions and inputs. Capture protocol fixtures for requests, status
codes, retries and errors. Reuse native Git and repository API owners. Do not
forward unknown calls to GitHub. Keep the job interfaces distinct from browser
sessions, trusted log collection, host control and required-check publication.

### Execution profile

Start with an approved Linux image digest, `runsc` isolation, dropped capabilities,
no privilege escalation, CPU/memory/PID bounds and a bounded ephemeral disk.
Disk limits must be enforced by the chosen engine/runtime/storage profile;
Cellar's memory capacity accounting does not establish a filesystem quota.
Refuse admission if a required isolation/resource property is unavailable.

Use a dedicated runner node pool with no source-repository or operator volumes
inside job containers. Restrict egress and cloud metadata/private infrastructure
access through a measured network profile. Internet access for dependency
downloads is an explicit operator policy. Permit only approved project
endpoints. Deny GitHub services throughout native operation, including indirect
requests via redirects or mirrors that fetch upstream on demand. Report a
blocked dependency at the failing step without disclosing credentials.

Cellar's HTTP/HTTPS interception has profile-specific prerequisites.
Do not assume its `runc` helper works under `runsc`. Prove the selected runtime
and network combination in Phase 0.

Cellar 0.3.0 starts `runsc` sandboxes without a network, and its helper needs
`runc`. Crab therefore opens a path of its own for the servers that
[an approval names](../../../crates/crab-server/CELLAR.md#network-access-for-jobs).
A small proxy runs in the sandbox under another user than the job. It passes
each HTTPS request over the streams of a container exec to `crab-server`, which
checks the host, port and TLS server name and opens the connection. A sandbox
gets no route, address or resolver, so metadata services and private networks
stay out of reach.

The fleet operator owns the engine socket; jobs never receive it. Docker actions,
service containers and container builds remain outside first-release scope.
Adding them requires a qualified orchestration/build mechanism that preserves
this boundary. Rootless image builds are a later capability, not an implicit
fallback when a Docker action requests privileges.

### Logs and artifacts

Place native Actions objects beneath the existing server storage root in a new
dedicated Actions namespace. `crab-storage` owns the resulting layout API; exact
key encoding is fixed with that owner during implementation. Every write/read
is repository/run/job/attempt-bound. Do not let uploads supply arbitrary keys.

Logs use immutable numbered chunks with byte length and content digest. Reserve
an upload slot, verify the uploaded bytes, then commit a manifest entry. A
duplicate sequence with different bytes fails. Incomplete uploads have their own
bounded cleanup ledger; a LIST result is not a manifest.

The reader pages by sequence/byte cursor and returns explicit EOF/completeness.
Escape terminal/control output for the UI; never render it as HTML. Resume after
refresh without losing or duplicating visible chunks. Quota exhaustion, missing
chunks and transport failure have explicit unsuccessful outcomes. Success
requires a sealed complete log manifest; an interrupted build cannot appear
successful with an empty log.

Reserve quota in the same transaction as upload intent. An immutable write uses
create-only/conditional semantics through `crab-storage`; conflicting bytes
cannot replace a sequence. Verify existence, digest and size before indexing,
recover a lost upload/manifest reply by exact identity, then acknowledge the
Cellar output cursor.

Accept only the next sequence per channel; a final seal
names each channel's final position. This bounds orphan writes and prevents
out-of-order gaps from being mistaken for completion. Encrypted local spools
have their own host/fleet byte admission and are drained or retired on shutdown.

Redact job tokens, service grants, checkout capabilities and derived forms at
the trusted collection boundary with bounded overlap across chunk boundaries.
Test leakage through logs, outputs, summaries and post-job hooks. User secrets
remain deferred.

Serve artifacts and caches from Crab storage. Seal artifact name, run attempt,
paths, sizes and digests before making downloads visible to downstream jobs.
Verify extraction paths and links. Enforce repository read access, immutable
publication, quotas and expiration. Partition caches by repository, trust
boundary, ref, key and version. Test exact hits, restore keys, misses and
post-job saves. A PR cannot populate a trusted branch cache. Record the cache
selection separately from immutable runner and action inputs. An unavailable
required service must fail visibly. Never simulate a successful upload.

### Expiration, collection and restore

Repository retention owns `live -> expiring -> deleting -> expired` output/capture
records. The first transition atomically closes rerun, upload and new read-lease
admission. Wait for existing bounded leases, active/pending run references and
confirmed sandbox retirement before conditional root removal or object deletion.

Delete bounded exact-key batches from the sealed ledger, record progress and
retry after failure; do not infer completeness from object listings. Incomplete
uploads are collected by their reservation ledger. Cleanup obligations, domain
deduplication and retirement barriers are never removed by the age sweep.

Keep compact source/definition/result digests and terminal receipt metadata after
logs expire. Expected output expiry is displayed as expired and does not revoke
an already accepted successful check; corruption or missing output before the
successful seal cannot produce that check.

Rerun of expired inputs is refused.
Run/child Cell erasure follows native retirement proof and the Repository's
permanent minimal receipt. Deleting a repository cannot abandon this ledger.

Backup/restore covers the complete server and Cellar roots, capture refs,
output manifests, retained catalog content and images, issuer state and permanent
retirement metadata. Restore in a fenced isolated fleet first. Never attach
a restored copy while the original fleet can still own its identities.
Expired deadlines and grants stay expired.
Require explicit recovery of pending executions and cleanup before reopening
Actions admission, and test unread result/DELETE replies across restore.

### Proposed initial product budgets

These are the original design targets. For current enrollment, use the
[signed v7 profile](../../../crates/crab-server/CELLAR.md#concurrent-jobs)
and [Linux CI timeout contract](crab-actions-implementation.md#1d-make-long-builds-predictable).
The 150-minute limit supersedes the original one-hour proposal.

| Resource | Proposed bound |
| --- | --- |
| Workflows discovered per captured tree | 32 files; 64 KiB each; 1 MiB aggregate |
| Plan | 32 jobs after matrix and workflow expansion, 64 expanded steps/job, 256 dependency edges, 4 nested calls |
| Encoded input | 256 KiB plan; 16 KiB command/step, 32 KiB evaluated environment/job including step overlays; a YAML alias counts like a copy, and there are no recursive ones or multiple documents |
| Expressions and outputs | 16 KiB/expression, 128 KiB outputs/job, 1 MiB outputs/run, bounded evaluation work |
| Artifacts and caches | 1 GiB artifacts/run, 5 GiB cache/repository, enforce extracted size and entry limits |
| Scheduling | 2 running jobs and 2 admitted runs/repository; 100 queued runs |
| Lifetime | 30-minute default job, 60-minute maximum; 60-minute queue deadline; six-hour absolute run deadline |
| Control | Short calls within normal SDK budgets; 60-second admission lease with renewal before expiry |
| Logs | 64 KiB chunks; 64 MiB/job, 256 MiB/run; bounded in-flight bytes |
| Reads | 50 rows/page, bounded response bytes; at most 1 MiB/log page |
| Retention | 30 days for run source/output and rerun eligibility; cleanup obligations never expire by age alone |

Operator execution profiles must declare actual CPU, memory and disk budgets.
Reuse existing service/Cell admission configuration and report measured pressure.
Introduce only necessary `[actions]` execution/profile configuration; keep
ordinary defaults product-owned. `crab-server` preflight must explain missing
engine, runtime, disk quota, image, network, class routing and dependency support.

The initial Ubuntu proposal requested 2 vCPUs, 4 GiB memory, 16 GiB ephemeral
job disk and at most 128 MiB encrypted output spool. Validate checkout before
materialization against a 1 GiB logical-tree/250,000-entry ceiling as well as
the disk reservation.

These are selected deployment targets to qualify, not
claims that the pinned engine exposes every required quota. Refuse readiness
where the full profile cannot be enforced; adjust it only through a reviewed
profile revision. Drain every sandbox before a new configuration digest.

## 8. Checks, APIs and browser behavior

### Provider-bound checks

Reuse canonical check records for display and the existing final merge admission.
Add an explicit native required-workflow reference to branch/ruleset policy;
keep `required_integrations` bound to external CI connections. Do not reuse a
connection issuer or accept a display-name match.

A native gate binds repository/workflow UUID, authorized definition, plan and
catalog digests, event, tested SHA, target kind, eligible run attempt,
policy/comparison identity and confirmed success. A manual check with the same
name cannot satisfy it. Queued/running, cancelled, skipped, timed out, missing, invalid,
disconnected, cleanup-pending and infrastructure-failed results block.

The Repository transaction selects the native result and named/provider reports
for one captured comparison. Project the PR merge test onto that comparison
and retain its actual tested SHA. Recheck both parents and the merge identity.
Keep head and queue-candidate results separate. Final Git publication revalidates the
same requirement under existing ref/policy leases. Existing provider head and queue
dispatch tests must preserve their exact-SHA and connection checks.

Project richer native reasons onto the existing check enum: success only after
the complete proof, `cancelled`/`timed_out` for those terminal outcomes, and
`failure` for infrastructure/parse/admission errors with a native reason link.
Do not silently enlarge existing serialized enum values or output limits.

Reruns reuse the canonical native check row for the same required-target identity
at that SHA; immutable attempts/results remain in Actions storage. Reserve the
slot before compute. A new identity that exceeds the current 100-checks/commit
limit is a visible blocking admission failure, not permission to evict unrelated
checks.

Project at most 32 job summaries into the existing 50-step check output;
the native run page owns the fuller per-job steps/logs. Keep check output within
192 KiB and annotations within 50, as required by the existing owner.

### Proposed HTTP surface

All public routes live under `/api/repos/{owner}/{name}/actions` and apply the
existing repository boundary. Mutations use the existing versioned submission
and uncertain-write contract.

| Suffix / method | Purpose |
| --- | --- |
| `settings` GET/PUT | Admin-owned enablement, registry and approved-profile selection; expected revision and submission ID on edit |
| `workflows` GET | Discovered paths, compatibility diagnostics and required-rule bindings |
| `runs` GET | Paged authorized run history |
| `workflows/{workflow}/dispatch` POST | Capture authorized manual intent |
| `runs/{run}` GET | Captured source, definition, catalog, image, attempts, jobs, artifacts and cleanup |
| `runs/{run}/cancel` POST | Persist versioned cancellation |
| `runs/{run}/rerun` POST | New attempt for the retained original inputs |
| `runs/{run}/jobs/{job}/logs` GET | Cursor-based verified output |
| `skipped` GET | Recent events that started no run, with a reason code and remedy |
| `caches` GET | Paged published cache entries and repository quota, for writers |
| `caches/{cache}` DELETE | Expire one published entry so its key can be saved again |

The browser sends the displayed attempt on every log page, artifact download
and cancellation. Run detail and artifact requests default to the latest
attempt. Cancellation and log cursors default to attempt 1 to isolate delayed
requests. Job keys must match validated plan identifiers. Public reads use private cache
policy and current authorization even when data objects are immutable.

Checkout is a separately classified machine route authenticated by an
Authorization-header capability, with redirects disabled and strict body limits.
Output publication uses private host authority. IDs, cursors and attempts are
validated/bounded wire values; a URL alone never conveys authority. No GitHub runner registration,
Actions REST, `gh run`, or GitHub job-token compatibility is implied by these APIs.

Add Actions navigation alongside the existing repository views. Show discovered
workflows and compatibility diagnostics immediately after import, without
executing historical commits. Link each issue to the original source location
and identify missing bundles, services or permissions. Runs show
workflow/source/definition, tested commit type, queue reason, duration, job DAG,
steps, log progress, conclusion and cleanup state. PR checks deep-link to the
native run. Run pages remain accessible after branch deletion while retained
and authorized. Surface unavailable runner, invalid workflow, stale source,
revoked access, uncertain cancellation, expired output and cleanup failure.

No optimistic green check or terminal cancellation before durable evidence.
Rerun/cancel retains its exact submission through refresh or uncertain replies.
Use current repository/account boundaries on navigation, polling and completion.

## 9. Implementation sequence

Each phase is a reviewable vertical slice. Do not begin execution-dependent
phases before Phase 0 resolves its contracts. Implementation issues should carry
the phase's owner boundaries, dependencies and end-to-end exit gate.

### Phase 0 — qualify Cellar and choose the workflow engine

**Dependencies:** none. **Output:** a small dedicated-environment prototype and
retained evidence, plus an amendment here naming exact selected APIs/versions.

- Freeze the positive and negative workflow corpus in section 10. Inventory
  runner tools, nested dependencies, distribution rights and service protocols.
  Evaluate an `act`-based engine against it before committing to an executor.
  The engine must execute exactly one admitted job in the assigned sandbox.
  It cannot reschedule dependencies, access the host engine socket, schedule
  other jobs or fetch missing actions from the network.
  Prove this by observing effects. A CLI job filter alone is insufficient.
  Record the chosen engine, version, license and gaps. Use one executor for
  shell and action steps throughout the following phases.
- Consume the exact published SDK; assess the matching `cellar-container`
  adapter instead of copying its lifecycle. Any missing generic primitive goes
  upstream and must be released before use. Review manifest/lockfile changes.
- Prove named child creation, generation fencing, repeat-safe destruction,
  unknown-start reconciliation and API-node/runner-node capacity routing.
- Prove a job outlasting request budgets, incremental bounded output,
  authoritative exit observation, timeout/cancel and remaining descendants.
- Qualify the published managed execution and output cursor operations.
  Prove duplicate submission cannot re-enter the Engine and that collection
  stops on spool exhaustion or shutdown.
- Prove explicit `runsc`, effective CPU/memory/PID/disk ceilings, egress policy,
  absent engine/cloud credentials and pre-effect refusal when unavailable.
- Prove engine/node restart and owner loss; record which cases reconcile and
  which require infrastructure failure. No process-resume claim is allowed.

**Exit gate:** with GitHub unreachable, the selected engine runs a bundled
action without repeating its upstream job. A Linux fixture shows output before exit,
cancels a long command, proves exact-resource absence, and recovers interrupted
control without duplicate execution or false success. Failure to prove a
required mechanism blocks the affected implementation, with a concrete upstream
change/release requirement recorded here.

#### Phase 0 results and remaining gates

Evidence from 2026-12-12 on Crab `48c316ed31b8` plus the
[qualification fixtures](../../../crates/crab-server/tests/actions/).
Select [act v0.2.99](https://github.com/nektos/act/tree/9ae6f10002ba61c3af7112d2a2df1458e22d872a)
(MIT, Go 1.26.11) for the single-job prototype. This choice remains
provisional pending the broader corpus and remaining lifecycle gates.

- Call [`runner.RunContext.Executor`](https://github.com/nektos/act/blob/9ae6f10002ba61c3af7112d2a2df1458e22d872a/pkg/runner/run_context.go#L716)
  for a single ordinary job with one assigned matrix value and completed
  dependency results. Keep scheduling in ActionRun. `PlanJob` includes upstream
  jobs and `NewPlanExecutor` expands the matrix. Reusable jobs require separate
  planning because act can start another plan for them.
- Inside the disposable Linux environment, map the Ubuntu label to
  `common.HostPlatformImage`. Host mode inherits the process environment.
  Start it with an explicit clean environment inside the sandbox only.
  Bind `runner.Config.ActionCache` to local bytes and reject misses.
  [act's offline cache](https://github.com/nektos/act/blob/9ae6f10002ba61c3af7112d2a2df1458e22d872a/pkg/runner/action_cache_offline_mode.go)
  attempts a fetch before checking its saved reference.
- Require an explicit successful job result and no executor error. A failed
  shell step returned a nil executor error. The job result carried the failure.
  Cellar must still supply independent termination and retirement evidence.

| Assigned case | Observed effects in order | Job result | Executor error |
| --- | --- | --- | --- |
| Second matrix leg | `captured second`, `finished second` | success | None |
| First leg, shell exits 23 | `captured first` only | failure | None |
| Missing bundled action | No writes, local miss for `fixture/record@v1` | failure | Fetch refused |
| Failed dependency | No writes or action request | skipped | None |

The composite action received the saved `needs` output and wrote `GITHUB_ENV`
for the next step. No case wrote the upstream or downstream marker.

#### Unchanged mixed-platform workflow

The probe read Crab's original `workflow-native.yml` from Git and expanded
the three `matrix.os` values. It passed only the two unsupported assignments
to the executor. Both `macos-15` and `windows-2022` returned no error, no
job result, no action request and zero steps. A false job condition instead
produced an explicit `skipped` result. See
[act's platform decision](https://github.com/nektos/act/blob/9ae6f10002ba61c3af7112d2a2df1458e22d872a/pkg/runner/run_context.go#L862-L894).

Validate every expanded platform before dispatching any leg. Report this
workflow as unsupported and include both unresolved labels. The probe
establishes the engine behavior. Whole-workflow refusal still needs a Crab
admission test. Parse a fresh workflow for each assignment because act
resolves `runs-on` expressions in place.

#### Unchanged Node workflow

The [section 4 fixture](../../../crates/crab-server/tests/actions/node.yml)
ran unchanged in two push events. Both started after `main` advanced to the
broken revision. The test created a real repository containing the workflow,
a package and a lockfile with no external dependencies. It served Git protocol
v2 over loopback with `git-http-backend`. The job started with an empty
workspace. The install hook and test script recorded the Node version and the
test read its actual Git HEAD.

| Captured push | Observed result |
| --- | --- |
| `09a64d917fb1f534c3250fcf4e8f5105bd6a67e3` | Checked out the earlier commit, ran `npm ci` and passed `npm test` on Node 22.24.0 |
| `e5b35be88a278c5b35bd38dd680ccefe27a5fb1f` | Checked out the newer commit, installed successfully and reported the intended test failure |

The probe loads the original [checkout](https://github.com/actions/checkout/tree/11d5960a326750d5838078e36cf38b85af677262)
and [setup-node](https://github.com/actions/setup-node/tree/49933ea5288caeca8642d1e84afbd3f7d6820020)
v4 action archives. Both declare Node 20 and include their own JavaScript.
The test supplies Node 20.20.2 for actions and puts Node 22.24.0 in the
tool cache for setup-node. Keep the MIT notices for both actions. Review
bundled dependencies, tool licenses and runtime support before redistribution.
The loopback server requires an authorization header and the test uses a
dummy token. Two additional workflows check for the Git HTTP header by
configuration name immediately after checkout. The default kept it for
later steps and `persist-credentials: false` removed it. A third variant
created a file before checkout, fetched into `packages/web` and ran both
npm commands there with `working-directory`. The earlier file survived,
the workspace root had no `.git` and the test saw the captured SHA even
after the branch moved. The engine removed the job workspace after
both passing and failing npm runs. These checks
cover stock Git. Crab authentication, actor permissions, real registry
dependencies, cache services and artifacts remain unqualified.

The [SHA-pinned fixture](../../../crates/crab-server/tests/actions/node-pinned.yml)
also ran unchanged with the branch already moved. On the captured commit
`3620b06540ac36a72b66886671db1436eb837f60`, both npm steps recorded
Node 22.24.0. The probe maps only revisions from the verified archive list
to [act's local cache](https://github.com/nektos/act/blob/9ae6f10002ba61c3af7112d2a2df1458e22d872a/pkg/runner/local_repository_cache.go#L25-L43).
Removing the checkout SHA mapping while leaving the v4 mapping available
failed at the missing pin before either npm effect. This fixture trusts
the checked-in mapping. Independent catalog signing and provenance remain open.

#### Reproduce the engine probe

Use a Git checkout containing the mixed-platform blob below, Go, jq, shasum,
Docker with [gVisor registered as runsc](https://gvisor.dev/docs/user_guide/quick_start/docker/)
and a local Linux image with Bash, GNU tar, coreutils, gzip, Git and
`git-http-backend`. Supply the two action archives and both matching
Linux Node archives named in [inputs.sha256](../../../crates/crab-server/tests/actions/inputs.sha256).
Use the archive filenames exactly as listed. For development, the source
URLs are `https://codeload.github.com/actions/<action>/tar.gz/<commit>`
and `https://nodejs.org/dist/v<version>/<filename>`. A disconnected test host
can receive the files on offline media. The script verifies their SHA-256
digests before the build. A corrupted checkout archive failed this check.

From the repository root, set `image` to the local image and `inputs` to the
directory containing the archives. The first build needs Go module access.
The second uses that scratch directory's prepared Go cache.

```sh
scratch=$(mktemp -d "$HOME/Workspace/crabbuild-target/crab-scratch.XXXXXXXX") || exit
probe=crates/crab-server/tests/actions/qualify_engine.sh
"$probe" "$image" "$scratch" "$inputs"
GOPROXY=off "$probe" "$image" "$scratch" "$inputs"
```

The Linux ARM64 run passed all ten cases with `GOPROXY=off`, Docker 29.5.2,
`runsc release-20261207.4`, Git 2.56.1 and cached image
`sha256:10b27a808cadac719f97ba54e0aad3f97de2809fae33a9d7c0e7173147952359`.
This was an existing GitHub runner image with its entrypoint replaced by the
test shell. The probe streams inputs into a fresh filesystem, disables image
pulls and external networking, and records input hashes and job results in
`engine.log`. No GitHub runner service or registration participates.
Keep the successful run's `probe.tar` and its SHA-256 from that log.
The [input installer](../../../crates/crab-server/tests/actions/install_inputs.sh)
checks the staged hashes again before unpacking the action archives,
action runtime and Node tool cache in both environments. Appending bytes
to a staged checkout archive failed verification before extraction.
The script refused a daemon with only `runc` before building or starting
the job. In the dedicated VM the test ran as UID 65534 without a Docker
socket. A separate 513 MiB write to the same 512 MiB workspace profile
stopped at exactly 536,870,912 bytes. This limit applies to the probe's
`/probe` tmpfs only. The [managed Linux probe](#live-linux-cellar-probe)
checks Cellar's root overlay and workspace separately. Independent
distribution and request tracing remain open.

| Initial corpus input | Git blob ID | Evidence |
| --- | --- | --- |
| `crates/crab-server/tests/actions/workflow.yml` | `21918af73ac37d9d5145395c6714fabd8ed11018` | Four cases above |
| `crates/crab-server/tests/actions/action.yml` | `dd53a64f39e15507d2d4186c87e7253e7a4a7667` | Local composite action |
| `crates/crab-server/tests/actions/node.yml` | `140a09423c02475b5c94571f26d3f8ebf3eead72` | Exact section 4 bytes, two push cases above |
| `crates/crab-server/tests/actions/node-pinned.yml` | `5bbe222a2d4116782355fd0f1406488b368eabf8` | Full SHA checkout and setup-node, then refusal with the checkout pin missing |
| `.github/workflows/workflow-native.yml` at `48c316ed31b8` | `0167e4c100f045ac3d98d4e06e4f42b7a8ea783f` | Two unsupported legs returned empty results |

#### Offline workflow inventory

Run the [inventory](../../../crates/crab-server/tests/actions/qualify_corpus.py)
with PyYAML from `crates/crab-server/tests/process-requirements.txt` and Git
with `--no-lazy-fetch` support. Supply an existing local checkout and the
full commit. Uncommitted edits, replacement objects, subdirectories and
other branches cannot supply fixture bytes.

```sh
python3 crates/crab-server/tests/actions/qualify_corpus.py . ec94a4feb8ad32997bcd1d6bcd0de2067f578634
python3 -m unittest discover -s crates/crab-server/tests/actions
```

The report retains rejected paths and object IDs. It separates step actions
(`uses`) from job-level workflow references (`calls`). For each caller it
records the reachable local workflow blob IDs (`local_workflows`) and their
step actions (`nested_uses`). Runner labels, labels outside the Linux profile
and review findings include all reachable local jobs. Only direct files in
the captured tree that declare `workflow_call` supply dependencies. Missing
or rejected files, cycles, external calls and missing triggers get review
diagnostics relative to each caller.

Read `catalog_gaps` to distinguish missing actions from missing revisions.
Each workflow includes direct steps and reachable local calls. The scanner
uses its own [pinned archives](../../../crates/crab-server/tests/actions/inputs.sha256)
and the major tags that Crab implements. It never substitutes a tag for an exact
commit. An empty map covers references only. Check the inputs, runner
profile and signed release separately.

At Crab `8dbe13b7251`, 14 of 17 scanned workflows needed at least one
missing reference. Three more files failed inventory. Of the 15 distinct
missing references, 12 named actions outside the catalog and three used
unavailable revisions. The most common gaps were `dtolnay/rust-toolchain`
in 11 workflows and `Swatinem/rust-cache` in ten. All six external
workflows at the revisions below had catalog gaps.

At Crab `26f90520a78`, 17 of 20 files passed inventory. Fourteen had catalog
gaps, including ten using `dtolnay/rust-toolchain@stable` and nine using
`Swatinem/rust-cache@v2`. None referenced `actions/cache@v4` directly.
The native cache contract alone cannot run those Rust workflows.

For artifact actions, look up the job in `artifact_steps`. Each entry
identifies the one-based step and lists input shapes to review. The report
omits the input values. An expression flag includes supported contexts
such as `github.run_id`. Follow `local_workflows` to locate steps in a
callee. Callers inherit its review findings. An empty review list does
not guarantee admission or execution.

At Crab commit `f41faaf310118a4e6546a4fd6407cee466dbdcb2`, 17 of 20 files
passed inventory. The scanner rejected one YAML alias and two oversized
files. The remaining 13 workflows with artifacts used 38 upload steps and
15 download steps. All 53 steps used input expressions. Among those steps,
45 mentioned `github.run_id`, 38 mentioned `github.run_attempt` and 28
mentioned `runner.temp`. Twenty upload paths used pattern characters and
14 had multiple lines. These groups overlap.

At `1d39c32172c` the 53 artifact steps included one input mentioning
`github.workspace` and none mentioning `github.sha`. Across all 20 files
a literal text search found 26 uses of `github.workspace`, 12 of
`github.sha` and 11 of `GITHUB_SHA`. Fourteen of 17 scanned workflows
still require actions or revisions outside the catalog. Three files
failed inventory.

Use `command_files` to locate shell steps that mention a command file.
The report lists one-based step numbers and known names. Callers inherit
warnings for `GITHUB_STATE` and `GITHUB_STEP_SUMMARY`. Comments can
match. Generated names can be missed. The report omits shell text.

At `6ce1cccbbf8`, 13 of 17 inventoried workflows mentioned command files
in 30 shell steps. Of these, 15 mentioned `GITHUB_ENV`, 14 mentioned
`GITHUB_PATH`, six mentioned `GITHUB_OUTPUT` and two mentioned
`GITHUB_STEP_SUMMARY`. A step can mention several files. Three workflows
failed inventory and are excluded from those counts.

The scan never evaluates expressions, executes steps or downloads dependencies.
Production admission must still check call depth, permissions and inputs,
evaluate actual matrix assignments and verify the signed catalog.

On 2026-12-13 the inventory read 27 files from four commits. All three
external repositories had MIT licenses at those revisions. They remain
read-only inputs. No external workflow was executed or bundled.

| Repository and commit | Files | Observed gaps |
| --- | ---: | --- |
| Crab `ec94a4feb8ad32997bcd1d6bcd0de2067f578634` | 21 | `release.yml` and `s3-gateway.yml` exceed 64 KiB. Five other files declare unsupported labels. Five contain GitHub hosts in shell text. These groups overlap. |
| cenkalti/backoff `b1a30d947ca896d37518610255281904b439c619` | 2 | `go.yaml` uses checkout and setup-go v6 with a Go matrix. The catalog probe lacks both revisions. |
| go-chi/chi `3d1777a1ef8881f7d1da0b02c76ca8f0a29cd2bc` | 1 | `ci.yml` pins two actions by SHA and combines Linux with `windows-latest`. Refuse the entire workflow in the Linux profile. |
| immerjs/immer `8848a5b16938e5681a890d73de7bda24b5080498` | 3 | `test.yml` requires pinned actions, Node 24, Yarn and a Coveralls integration. The Node 22 fixture cannot establish compatibility. |

At that Crab commit, `pb-provider-qualification.yml` calls
`provider-cdn-qualification.yml` (blob `0bd2997f2ceb8533dfe49a37b9c24f802db520b9`),
which calls `provider-cdn-transport.yml` (blob `89cc7173be36ffd0825e8b077ace6877678e7b5a`).
The scan found seven nested action references, including Azure and Google
authentication actions absent from the top-level steps. Repeated calls
share these inventory entries. Scheduling must preserve each invocation.

At Crab `8246b846b0c`, the transport workflow selects a runner using an
input expression. Both callers now report `expression in runs-on`. Inspect
the input before assuming either caller can run on a standard Ubuntu host.

A repeat at Crab `0800c98dc2b5ec26eb466701f6cad647cdc6a60f` found 21
workflows. The 64 KiB cap still excludes `release.yml` (72,781 bytes)
and `s3-gateway.yml` (101,621 bytes). The remaining files reference
20 distinct step actions by name and revision, including an unbundled
checkout SHA and both upload and download artifact actions.

At Crab `4d17b575299fdf4f198df57f52ccbfce517e0bee` the scanner found
20 workflows. It rejected the same two oversized files and a YAML alias
in `desktop.yml` at line 180. Of the 17 inventoried files, 13 directly
reference `actions/upload-artifact`, five reference
`actions/download-artifact` and ten reference `Swatinem/rust-cache`
across all revisions. These groups overlap. Only `rust.yml` declares
`merge_group`. Its first checkout requests full history with
`fetch-depth: 0`. The bounded queue trial below uses a different workflow
and does not qualify Crab's own CI.

On 2026-12-24 the planner itself read the 21 workflows of Crab `df108e4bdb2`. It
treated the public actions that they use as imported:

| Result | Workflows |
| --- | --- |
| Planned | `cache-service`, `gc-qualification`, `http-server-release`, `replica-enterprise`, `rust`. For a push and a pull request also `workflow-native` |
| Planned with approved runner labels | `sdk` for a push and a pull request |
| Refused for macOS or Windows | `dataset-scale-rustfs`, `git-protocol-v2-partial-clone`, `large-repository-rustfs`, `nfs-mount`, `desktop`. For a manual run also `sdk` and `workflow-native` |
| Refused for a commit of a native action | `architecture`, `http-server-container` |
| Refused for their size | `release`, `s3-gateway` |
| Refused for an environment | `pb-provider-qualification`, `replica-live-evidence` |
| Refused for write permissions | `container-images` |
| Only called by others | `provider-cdn-qualification`, `provider-cdn-transport` |

`workflow-native` selects two more systems for a manual run and is the negative
fixture for them. Of the planned workflows only `rust` names a GitHub host in a
command, to build a linter. None has run on Crab. Their jobs also need a
compiler in the runner image, package registries and a larger disk.

#### Cellar qualification

The [qualification script](../../../crates/crab-server/tests/actions/qualify_cellar.py)
runs the adapter's original `child_execution` and `named_allocations` suites
at the Cellar revision that `Cargo.lock` pins for both the SDK and the adapter.
It clones that commit from a local Cellar checkout into the scratch directory,
so the suites use Cellar's own lock and fixtures. It leaves the checkout
untouched.

On macOS the published 0.2.4 adapter passed all seven child execution
tests and the named allocation recovery test. The adapter and Crab
resolved the same SDK checksum.

On macOS ARM64, the published 0.3.0 pair passed seven of nine child
tests on the first complete run and eight on the next. Both passed the
named allocation test. Both failed inspection after a capacity refusal
with `CapacityExhausted`. The first also lost a shared sample refresh
race in the replacement fixture. An interrupted run passed both split
cases before it stopped. Keep these failures open until repeated
qualification succeeds under load.

From the repository root, use Python 3.11 or newer and a short scratch path
for the Unix socket. Set `cellar` to a local checkout containing the pinned
commit. Once the locked dependencies are cached, set `CARGO_NET_OFFLINE=true`
to repeat the tests without network access.

```sh
scratch=$(mktemp -d "$HOME/Workspace/crabbuild-target/ac.XXXXXX") || exit
export TMPDIR="$scratch"
python3 crates/crab-server/tests/actions/qualify_cellar.py "$cellar" "$scratch"
```

The adapter exposes `container.execution.submit`, `.observe`, `.read`, `.ack`
and `.cancel` for one command per native child generation. The parent supplies
an immutable manifest digest and attests to each committed output entry.
The host uses a single ordered cursor across both channels and an encrypted
memory spool limited to 8 MiB or 4,096 frames. Crab must assign channel-local
log sequences when committing entries. Loss of unread output makes the
outcome unknown.

On 2026-12-12 all six `child_execution` tests and the `named_allocations`
test passed on macOS with a running Cellar node and an Engine protocol peer.
All seven passed again with `CARGO_NET_OFFLINE=true`.
The managed case observed stderr before exit, replayed the same frame until
acknowledgement, recovered exit code 7 after restart and returned `unknown`
for lost unread output. Duplicate submission did not restart work. The suite
also exercised cancellation before and after submission, uncertain creation,
capacity routing and retirement across restart.

#### Live Linux Cellar probe

Use a disposable Linux VM with cgroup v2, a local Docker daemon at
`/var/run/docker.sock`, [gVisor](https://gvisor.dev/docs/user_guide/install/)
and no source or operator mounts. Keep it separate from serving nodes.
Cellar installs bridge rules using its trusted network fence image.
The test creates real children and reads host cgroups. Discard the VM after
qualification, including after a failed run. Run the cases serially on
an otherwise idle daemon. The owner-loss test deliberately exits a separate
process without invoking Cellar shutdown. Its ignored helper runs only from
the parent test. Run only the specific ignored cases documented below.

Install the complete matching gVisor bundle. A fresh VM with only `runsc`
and its shim failed before the first fault injection because the separate
`gvisor-bin/gvisor_sentry` executable was missing. Verify the companion
binaries against the same release and smoke-test a sandbox before launch.

For this small profile register `runsc` with the sole runtime argument
`--overlay2=root:self,size=134217728`. On the disposable VM with the
gVisor binaries installed, use `sudo runsc install -- --overlay2=root:self,size=134217728`
and reload Docker. Verify the runtime arguments in `docker info` after
each boot. The test refuses a missing runtime or a different quota.
The image creates a writable directory under `/tmp` before startup because
[gVisor mounts a separate tmpfs over an empty directory](https://github.com/google/gvisor/blob/release-20261207.4/runsc/boot/vfs.go).
With an empty directory a 129 MiB write there succeeded despite a 128 MiB
root quota. With the job directory present the same write stopped at
134,217,728 bytes. This addresses the root overlay and job workspace only.

Build the [test](../../../crates/crab-server/tests/actions/runsc/main.rs) from the
repository root with the same scratch and Cellar checkout as above. Set
`target` to the VM's Rust target, for example `aarch64-unknown-linux-gnu`.
Cross-compiling needs a matching C/C++ toolchain and Cargo linker. The
script registers a test in the temporary adapter manifest and uses Cellar's
dependency lock unchanged.

```sh
python3 crates/crab-server/tests/actions/qualify_cellar.py "$cellar" "$scratch" --linux-target "$target"
```

Stage the resulting `cellar-runsc`, the engine probe's `probe.tar` and
`engine.log` in a fresh directory on the VM. The tar contains the
[Dockerfile](../../../crates/crab-server/tests/actions/Runsc.Dockerfile),
the Go test and its offline inputs. Use the same local base image ID as the
engine test. Prepare the [Cellar fence image](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/cli/deploy/mod.rs#L896)
before running the test.

```sh
set -eo pipefail
printf 'FROM alpine:3.20\nRUN apk add --no-cache nftables\n' | docker build -t crab-probe-fence -
awk '$2=="probe.tar" {print}' engine.log | sha256sum -c -
docker build --pull=false --network=none --build-arg BASE="$image" \
  -f Runsc.Dockerfile -t crab-runsc-probe - <probe.tar
./cellar-runsc --test-threads=1 --nocapture 2>&1 | tee cellar-runsc.log
```

The host submits only fixed fixtures through `SandboxCatalog`. Cellar owns
creation, cancellation and retirement of every child. The Docker CLI supplies
independent observations. The opt-in spool test also stops the exact
test containers after command exit to separate compute from output
retention. After shutdown and a ten-second watch for late
helpers, the harness removes only empty bridges with the exact test host
label and expected name. Each test uses unique temporary state. Production
hosts reuse these networks across restarts and must retain them. The local
output sink accepts synthetic fixtures only. Production needs redaction and
durable object storage before acknowledgement. The fixture uses a test
parent. It does not enroll a server or dispatch user workflows.

On 2026-12-19 the Node command exited zero after 85 seconds. The
observer had already failed its 80-second budget and left the test
container and two bridges. After verifying their owner and removing
them, we changed the observer to retire the original allocation before
reporting the failure. The budget remains 80 seconds. A forced timeout
on Linux ARM64 removed the child, cgroup and bridges without publishing
a result in 13.55 seconds. A late exit still fails qualification.

The full local rerun passed nine tests in 521.64 seconds on the same
small profile. The Node workflow acknowledged 51 frames within budget.
The PID probe observed one limit hit and 493 children. After restart,
the parent recovered the success, failure, cancellation, timeout and
overflow receipts. This single pass leaves timing under load open.

On 2026-12-12 the Linux ARM64 test ran on Ubuntu 24.04, kernel 6.8.0-117,
Docker 29.5.2 and gVisor release-20261207.4. The Go executable had SHA-256
`5847a9c1aa5198657e64176c4db23c368ce33c788960cc92e34ad6447213aec0`.
Cellar 0.2.1 used an internal Docker network. The host checked the actual
cgroup v2 files for the running child and observed a CPU quota of 25,000
per 100,000 microseconds, 1 GiB of memory and 1,024 PIDs. This small test
profile leaves the production disk, traffic and capacity budgets open.

| Case | Observed on the released SDK |
| --- | --- |
| Assigned job | The same submission returned the same container and exec IDs. The parent acknowledged stderr before exit. The child waited 12 seconds across a 10-second handler budget, ran the bundled second matrix leg once and exited zero with every frame acknowledged. |
| Cancellation | The child started a background sleep. Cancellation stopped the container before retirement. Its ID and cgroup disappeared. |
| Output overflow | A 9 MiB write without a reader exceeded the 8 MiB spool. The host observed `unknown`, no exit code and a stopped container before retirement. |
| Node restart | After an unacknowledged read, preserving and reopening the node returned `unknown` for the original target on resubmission. Retirement removed that target. This covers a controlled restart only. |

All four job IDs disappeared. In three runs a later Docker inspection found
a firewall helper in `created` state after the recovering node stopped.
An immediate empty container list missed the late create. The test now watches
all containers with the exact host label for ten seconds after shutdown.
It caught the same failure on 0.2.1 in a fourth run. The two shared bridge
networks persist for host reuse and are outside the container assertion.

The same Linux test passed twice against the change in
[Cellar PR #395](https://github.com/crabbuild/cellar/pull/395) applied to
`3e8b5db6bfe7`. Prewarming loads both images
without creating a helper. The first admitted start still waits for
`ensure_fence()` before creating the job container. Both runs completed
the ten-second check with no containers left for the host. Cellar shipped this change in 0.2.2.

Two additional 0.2.1 runs during concurrent builds hit the fixture's
five-second event RPC deadline at first open. The caller received `Ambiguous`.
One aborted test left a never-started job container in Docker. Treat a lost
open reply as an unresolved allocation.

#### Pre-release Linux evidence, 2026-12-13

The expanded test ran against Cellar `163f730768d7`. Its container, adapter,
node and sandbox lifecycle sources match the [merge of #395](https://github.com/crabbuild/cellar/commit/cbdfff2fda8b229e913b91aad1d4251ee7e98598).
At the time of that source build both published crates were at 0.2.1.
For source qualification only, stage the harness under
`crates/cellar-container/tests/runsc/` in an isolated Cellar checkout.
Include `executor.rs`, `sandbox.rs` and `shell.cjs` from
`crates/crab-server/src/cells/` alongside `main.rs` and `host.rs`. Build with
`cargo test -p cellar-container --locked --no-run --target "$target" --test runsc`.
Run that executable in the disposable VM. Use the published build procedure
above for release qualification. The test image
`sha256:f6b489776369404cd2019f35144759d182907f4863bdc33e88588032e5e50c39`
used the original eight-case Go binary. All eight engine cases passed separately
with networking disabled. The managed test used the internal bridge.
The final Linux executable had SHA-256
`89cdecde0236eeb4e418ef726bb962cc0154de53cbae33ed57c29a6133955ea8`.
All three top-level tests passed together in 121 seconds. The owner-loss
test invoked its subprocess helper three times. The dedicated daemon had
no remaining containers after the suite.

| Case | Observed on the source build |
| --- | --- |
| Unchanged Node job | The managed child ran checkout and setup-node from the bundle, installed and tested the captured passing commit after the branch moved. Output arrived while running, all frames were acknowledged and exit was zero. The broken revision was tested in the offline engine suite only. |
| Capacity | With two class slots and a 1 GiB host budget, a running 1 GiB child caused a typed capacity refusal. Only the original container existed. The refused name subsequently ran after retirement. |
| Fleet placement | An API node without an Engine service or container spec opened a child on a runner node. Docker identified the runner as owner. The API retired that child at capacity. The previously refused name then ran the unchanged Node job and delivered output through the API. |
| Workspace and network | A 129 MiB write exhausted the 128 MiB overlay shared with the job directory. The host connected to a test listener on its bridge gateway. The child could not reach that listener. Registering a different 64 MiB quota failed the preflight before any job was created. |
| Ambiguous start | The test held the real provider reply after container startup until Cellar returned a typed ambiguous delivery error. The owner exited without shutdown. Recovery found the original reservation, child phase `starting` and provider `stopped`. |
| Lost ready reply | The owner exited after allocation but before sending the HTTP reply. Recovery found the original `ready` allocation and a stopped provider. |
| Lost unread output | The process exited after reading a frame without acknowledging it. Resubmitting the same manifest returned the original target with `unknown` and no exit code. |

The initial combined run passed. A repeat passed owner loss but hit an
ambiguous event RPC deadline at the next workflow open. The expanded suite
then passed with an explicit fault at the provider reply boundary. This
case requires successful provider startup before the deadline. It cannot
explain every timeout or authorize an automatic retry.

On restart [Cellar reaps the prior node's containers](https://github.com/crabbuild/cellar/blob/cbdfff2fda8b229e913b91aad1d4251ee7e98598/crates/cellar/containers/mod.rs#L842-L846).
For both interrupted opens the parent incarnation, generation and execution
scope matched the original. Inspection found no replacement. The catalog
records intent and cannot establish process liveness. All three recovery
cases confirmed retirement and exact container and cgroup absence. No helper
with the same host label appeared during the ten-second shutdown checks.

The [two-node fixture](../../../crates/crab-server/tests/actions/runsc/host.rs)
uses distinct Cellar identities, signed peer requests and a shared development
bucket in one process. The first admission immediately after retirement
still received a capacity refusal. Fleet slot samples can lag the Engine.
The probe waits 100 ms between attempts for the same name
within a ten-second retry window. Only a [typed pre-submission capacity refusal](https://github.com/crabbuild/cellar/blob/cbdfff2fda8b229e913b91aad1d4251ee7e98598/crates/cellar/application/sandbox_catalog/execution.rs#L113-L119)
allows another attempt. A lost RPC reply still fails normal admission.

One fleet run lost the HTTP reply for frame 46 and aborted before retirement.
An isolated loopback test dropped a reply to the probe client and verified
that it sent the [same receipt](https://github.com/crabbuild/cellar/blob/cbdfff2fda8b229e913b91aad1d4251ee7e98598/crates/cellar/runtime/sandbox_command.rs#L258-L270)
again. A dropped open reply produced exactly one request. Only reads at the
current cursor, observations and the latest immutable acknowledgement get
one transport retry. An HTTP error response still fails the probe.

#### Published Cellar 0.2.2 qualification

On 2026-12-13 the Linux ARM64 probe used the published `cellar-container`
and `cellar-main` 0.2.2 packages from
[`f8ce5f3e5975`](https://github.com/crabbuild/cellar/commit/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9).
The adapter test lock and Crab lock agreed on the SDK checksum. The original
suite passed in 120 seconds and the expanded suite passed in 162 seconds.
Both ran serially on a dedicated VM with the small `basic` profile.

On macOS all six published `child_execution` tests passed twice. The first
`named_allocations` run returned HTTP 500 at the [tombstone check](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-container/tests/named_allocations.rs#L194-L211)
after exceeding the [250 ms fixture budget](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-javascript/tests/support/native.rs#L155).
The identical executable passed immediately before and after repeating the
six child tests. The cause of the deadline miss remains unresolved.

Four focused `crab-server` tests passed against the updated checkout.
An authenticated Git push exposed the original workflow blob at the new
commit, a second push removed it and anonymous reads failed. Native
execution stayed disabled. The two GitHub pipeline tests and Buildkite
advisory review test used local provider fixtures.

| Expanded run input | SHA-256 |
| --- | --- |
| Published SDK | `90cce032c235b85f1e877d20a55bb35446c1123fcd666d5c9c3adc9e76647212` |
| Ten-case Go executable | `7f3a0c97b53499eef3259c78017688d7898d8ee84f05b9884b6c0c8eaa60971a` |
| Offline build context | `022b0c736a909d36ff23ca1c16f6ac180c4d16f640400ae29802615f8dbce0aa` |
| Job image | `4304ec2297e3430866a7b7d43582b467d5243d845f5c9971e5305bba6ce7d5b5` |
| Linux executable after stripping debug symbols | `4fcc91b1e60639f78fda891377a3ef914ddf36b911c9d201b94d0e6a464c2643` |

All three top-level tests passed. The parent invoked the ignored owner-loss
helper three times. The interrupted provider start and lost open reply
recovered the original allocations with stopped providers. Lost unread
output remained unknown. The split-role test routed the Node job through
the API to the runner on the same VM. The ten-second shutdown checks found
no late helpers and the daemon had no remaining containers.

- Both captured Node pushes ran inside managed children. The passing
  revision produced 53 acknowledged frames and the broken revision 50.
  The latter probe exits zero only after observing the expected failed
  workflow result and the install and test effects for that revision.
- A silent command stayed running with zero frames until the test host's
  two-second deadline. The host cancelled the same target and observed it
  stop before retirement. Its container and cgroup disappeared. The separate
  descendant cancellation and unread spool overflow checks also passed.
- The probe checks environment names in the image and each allocated job.
  A synthetic owner-only variable stayed out of the child configuration.
  Adding an unexpected image key or changing the root quota to 64 MiB
  independently failed preflight before allocation. This checks Docker's
  configured keys only. Credential tracing across all child processes and
  network paths remains open.

#### Signed offline bundle probe

The [bundle verifier](../../../crates/crab-server/tests/actions/qualify_bundle.sh)
binds the exact tar and planning catalog digests to the installed base image
ID, OS and architecture. Before Docker consumes the private copy, the
[archive check](../../../crates/crab-server/tests/actions/verify_catalog.py)
requires one regular file per expected member. It compares the installer,
Dockerfile, architecture-specific manifest and each action and Node archive
against local pins. The signature covers the engine and workflow fixture.
Provide a trusted public key independently of the media. For qualification,
sign the following four-line record with an isolated test key. The
producer must verify the base and build inputs before signing.

```sh
base=$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$image")
catalog=$(shasum -a 256 <crates/crab-server/tests/actions/inputs.sha256)
digest=$(shasum -a 256 <probe.tar)
printf 'crab-actions-probe-v2\n%s\n%s\n%s\n' "$base" "${catalog%% *}" "${digest%% *}" |
  openssl dgst -sha256 -sign "$signing_key" -out probe.sig
crates/crab-server/tests/actions/qualify_bundle.sh "$trusted_key" "$image" probe.tar probe.sig
```

On ARM64 the v2 verifier refused an altered tar, a signature over the wrong
catalog and a correctly signed tar with a changed checkout archive. The
valid context rebuilt the same image offline. Run `python3 -B -m unittest
test_verify_catalog` in `crates/crab-server/tests/actions` for malformed
member and architecture cases. This experiment
used a temporary test key. Production key provisioning, revocation, version
retention and upgrade testing remain open. The serving process cannot load
or execute this test bundle.

#### Direct sandbox pressure probe

Run [qualify_limits.sh](../../../crates/crab-server/tests/actions/qualify_limits.sh)
only on the disposable, idle Linux VM after verifying the offline image.
The script runs three bounded workloads with the same image, `runsc`,
network disabled, 0.25 CPU and 1 GiB memory with no extra swap allowance.

On ARM64 the allocator logged 896 MiB before Docker reported exit 137
and `OOMKilled=true`. With a PID limit of 256, the control started all
65 children. At 64, the same program started 17 before receiving
`ENOMEM`, with no OOM kill. The guest child count is not a measure of
the host's task count. All three containers were removed.

This isolates Docker runtime behavior. The reduced PID limit is a control for
the probe. It does not establish the guest process count at Cellar's limit.

#### Managed pressure and host lifetime

The [managed fixture](../../../crates/crab-server/tests/actions/runsc/main.rs)
now holds 576 MiB of touched buffers and twelve sleeping children, reports
the live cgroup charge and task count, and cancels the exact execution.
A separate allocation repeats that load before crossing the memory ceiling.
It must acknowledge the final output, match the Docker `exec_die` event for
that execution, independently verify the container OOM kill, then retire
the allocation and confirm the original container and cgroup are gone.

With the published 0.2.2 adapter and ARM64 probe image above, the loaded
cancel case charged 631,287,808 bytes and increased the cgroup task count
from 33 to 62. The second case charged 631,406,592 bytes before the final
allocation loop. Cellar reported exit 128, matching Docker's event for
that exec ID. Docker independently reported `OOMKilled=true` and exit
137 for the container. Both output frames were acknowledged. Each case
confirmed retirement before the next allocation. [Cellar inspects the exec](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/mod.rs#L2452-L2473)
so the exit code alone cannot identify a container OOM kill.

Repeated runs on a reused VM exposed a host lifetime problem in the
qualification harness. With 29 empty Cellar bridges, Docker refused a
fresh network because its default address pools were exhausted. The
managed open returned an unknown outcome. [Cellar's network owner](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/mod.rs#L1085-L1155)
retains compatible bridges for each stable host. Fresh temporary state
directories create different hosts. A stopped child alone does not release
those subnets. The harness now checks bridge teardown after the final
shutdown of each temporary host.

The memory-pressure Linux binary had SHA-256
`c1b57e75795474570677a5bb0d1ac8f3ae8ba732498a00ff0fdecc1c9326c63a`.
All three top-level tests passed in 149 seconds. The owner-loss test
invoked the ignored helper in its own subprocesses. The final daemon
inventory showed no containers and only the three default networks.

A second Linux build (SHA-256
`2482ca784c90734bd8b0830566276629fd8287b6e8296be21d80cd89737826b6`)
added a bounded process fan-out on a fresh managed allocation. Node started
493 sleeping children before reporting `ENOMEM`. The host observed one new
`max` event in that allocation's `pids.events` at a 1,024-task ceiling.
The guest error alone cannot identify the limit, and guest children do not
map one-to-one to host tasks. The parent released its children before
cancellation. The probe verified the exact target, stop and retirement.
All three top-level tests passed in 196 seconds. The daemon retained no
containers or custom networks.

The PID result was **not repeatable**. After the workspace layout change,
two runs of the same rebuilt probe (SHA-256
`07e6d35fe82bc2b42c52c3c15f94be8135429b1d3ed4950d3347ee373519fa1e`)
hit the kernel PID controller on their exact container cgroups. In both
cases Docker recorded exec exit 128 and container exit 2. The first
acknowledged output was no longer live. The first container reported
`OOMKilled=false`. These observations establish enforcement, but leave
graceful cancellation under PID pressure unproven. They do not identify
the reason for the runtime exit. One repeat also failed the independent
owner-loss shutdown check after retiring the allocation.

The fixture now runs the PID case after the other pressure and workflow
checks. If the first frame arrives too late to prove live output it records
the observed state and exec exit, retires the allocation and verifies host
cleanup before failing. Keep the same live-output, PID refusal, cancellation
and retirement requirements on subsequent runs.

The follow-up isolates sustained PID pressure by yielding for five
milliseconds between launches. Each leaf still sleeps for 60 seconds.
An isolated managed run reached 493 children, one kernel refusal and a
live acknowledged frame before cancellation and confirmed retirement.
This does not qualify an unpaced burst. In the combined run the owner
loss and two-node cases passed, then a fresh workflow open exceeded the
five-second RPC limit inherited from the JavaScript fixture. The probe
failed without repeating the start.

Ordinary single-node and fleet calls now use Cellar's
[15-second transport budget](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/actor/mod.rs).
The injected deadline keeps five seconds inside the ten-second handler
budget. Both entry and successful return from the provider must match the
reserved execution scope before owner loss. One earlier trial timed out
after entry while the container was still in Docker's `created` state.
The observer now records that distinction so recovery can retire the
reservation before failing the trial. Final shutdown reports distinguish
undrained events and dispatches from an expired shutdown deadline.

Two consecutive runs of the same ARM64 probe (SHA-256
`f786bbe1ddacfc73d9634ff75fc8c8821e3a132c91969be543523a4e7f77cd26`)
passed all three top-level tests in 167 and 155 seconds with Cellar 0.2.2.
Each run recovered the three owner-loss cases, routed a job across nodes
and observed one PID refusal at 493 children with live output and confirmed
retirement. Both left zero containers and zero custom bridges. Neither
reproduced the premature deadline during create.

The follow-up adds a fourth fault in the owner subprocess. A private Unix
socket holds the sandbox start request after Docker returns its container ID.
The test requires a typed ambiguous delivery, a matching provider entry
marker, no completion marker and that exact ID in Docker state `created`
with PID zero. Restart must recover the same parent incarnation, generation
and scope, retire the reservation and remove the container and test bridges.
The normal deadline probe still fails if startup did not complete. This
covers a known successful create with a withheld start. A create request
still in flight at daemon recovery remains a separate case.

The four-fault ARM64 build (SHA-256
`b06363b1e2f1f660309a4c8ffb32c5836b79085fa323b19bae29d0e656f8db61`)
passed all three top-level tests in 166 seconds on the same released SDK.
The paced run reached 494 children and recorded one kernel PID refusal.
Live acknowledgement, cancellation and retirement completed. No containers
or custom networks remained.

An isolated repeat passed the created-container fault and retired the
target from the stalled provider. Handoff then reported a drain timeout.
Ingress drained and local durability closed. The cell and application
drain flags were false even though the final sample showed zero pending
events and dispatches. The process deadline had not expired. There were
no remaining containers or custom bridges. Keep the drain assertion and
investigate the handoff stall separately from resource retirement.
The fixture now reports Cellar's numeric handoff counters when the SDK
emits a stalled-drain event. It discards the actor snapshot.

The ARM64 result-persistence build (SHA-256
`dd14647ae752b8150e2652b14da6bb8d79390d75aef0ebaf6e64048e7920a084`)
passed all three top-level tests on 0.2.2 in 196 seconds. The subprocess
ran for all four owner-loss cases. At the paced PID limit the probe
reported 493 children and one kernel refusal, then acknowledged the log
and cancelled the job. No test containers or custom bridges remained.
An isolated repeat reproduced the handoff timeout after unread-output
recovery. After 25 seconds Cellar reported one occupied, quiescing cell,
one settled handoff and zero activations, evictions, releases or adoptions
in flight. The original sandbox, cgroup and custom bridges were gone.
The fixture also extracts request, output-gate and socket counts from
Cellar's drain pins. Two subsequent four-fault trials with this extra
instrumentation passed in 73 and 63 seconds. Neither reproduced the
stall, so its cause is still unknown. Keep burst PID
stability and clean handoff as separate gates.

The next ARM64 build (SHA-256
`cdfbcc150ac4235b611d0276936363d118d6d22390d53d8d5435a945c910e703`)
passed the three top-level tests in 349 seconds on the same released SDK.
The fifth subprocess fault exited after the parent synced a failure receipt
but before replying or retiring the child. On restart the receipt was hidden
until the original allocation reached confirmed deletion. The recovered
execution target, exit code 23 and acknowledged log position matched the
checkpoint. The separate unread-output fault stayed unknown and could
not seal a result. The paced PID trial reached 493 children and one new
kernel refusal. No containers or custom networks remained.

The ARM64 run with Cellar 0.2.2 and probe SHA-256
`5bdf667e4467f7ebd53cf4263af0e7e8d02594b1becc4a452bd4b80d450dac5a`
passed all three top-level tests in 213 seconds, including six subprocess
faults and split-role routing. The paced PID case reached 493 children and
one kernel refusal. No containers or custom bridges remained. The managed
jobs used the existing probe image. The new checkout persistence cases
ran separately with the rebuilt offline engine.

The sixth fault exits the owner after managed cancellation returns and
before the parent can reply or record a result. On restart the parent
read the original cancellation intent, execution target and acknowledged
cursor from Cellar. It sealed `cancelled` without replaying the command.
The receipt became readable only after confirmed retirement. The test
observer saved the original cgroup path before cancellation because the
stopped container no longer had a live PID. Recovery uses no observer files.

The seventh fault kills the owner after Cellar records a zero exit and
the parent acknowledges all output, before the parent writes any result.
The new owner observed the original target and cursor and recovered a
success after retirement. This relies on [Cellar's recovery rule](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/runtime/sandbox_command.rs#L99-L132).
When the spool is gone, the SDK requires a recorded exit and matching
acknowledged and observed positions to preserve a known exit.

The unread-output case follows a separate path. The original target
remains `unknown` with its unacknowledged position intact. After
`inspect_child` confirms a stopped provider, the parent records
`infrastructure_failure` and `logs_complete: false`. No missing bytes
are acknowledged. A pre-submit observation has no target and cannot
produce a result. Both cases require confirmed retirement for visibility.

The ARM64 probe (SHA-256
`e5aa549d496ba05706f087e9a35da2fa7e9efa62850f9da165a242d65cbad6ff`)
passed all three top-level tests in 250 seconds on Cellar 0.2.2. The seven
faults ran in subprocesses. The overflow case recovered the same
infrastructure failure and incomplete log marker after restart. The
paced PID trial reached 493 children and one kernel refusal. No containers
or custom bridges remained. The seven Node cases, including nested
checkout, ran in a separate offline gVisor test with the rebuilt engine.

The eighth fault interrupts the deadline alarm after the managed stop
returns, before the alarm can reply or the parent can save a result.
On restart the parent uses the durable expiry reason to recover
`timed_out` with the original target and zero observed and acknowledged
frames. It clears the matching deadline alarm in the receipt transaction.
A delayed alarm checks for an existing receipt before touching the child.
The result stays hidden until confirmed retirement.

Two initial runs stalled in Cellar handoff after successful retirement,
one after unread output and one after the lost alarm reply. Each reported
one quiescing cell after 25 seconds, with zero active requests, output
gates or regular or outbound sockets in the drain pin. Both runs passed
the separate API routing and managed workload tests. The ARM64 build
with explicit alarm cleanup (SHA-256
`cdb7272355576c1da51760c878e185ca6b148b0abcc3cbe56deb449d6f5cf677`)
passed all eight owner-loss cases. In that run fleet capacity remained
unavailable for ten seconds before submission, and the managed workload
recovered all five outcomes but stalled on its final handoff. Isolated
repeats of those two tests passed in 37 and 93 seconds. The paced PID
test observed one refusal at 494 children. The final combined run passed
owner-loss recovery and API routing. It recovered all five outcomes
before stalling again in managed shutdown with one pending dispatch,
one quiescing cell and no recorded drain pins with nonzero counts.
The host had no containers or custom bridges left. Alarm cleanup does
not establish reliable shutdown.

#### Shutdown diagnosis and recovery

The [Cellar drain diagnostics](https://github.com/crabbuild/cellar/pull/400)
reproduced the stall after retiring an allocation with unread output.
A quiescing sandbox reported `alarm_uncovered` with no firing alarm,
active request, output gate or socket. The local SQLite fixture lacks
the [replicated wake coverage](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/runtime/cells/state.rs#L377-L385)
required to evict a Cell with an armed alarm.

For a local restart the probe requests `Preserve`, verifies complete drain,
log quiescence and local close, and reopens the original state. A local
node cannot [certify a replicated reload](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/runtime/mod.rs#L1392-L1399).
In the fleet, the API requests `Handoff` while the runner stays live.
The runner reads back the same deleted allocation and must produce a
clean reload certificate on `Preserve`. All paths reject outstanding
dispatches, application work and elapsed drain or process deadlines.

On released 0.2.2 the eight-interruption build
`7b998ef938f08fadf6997173909a05a71f4207c6b802d6e65736e8200469244b`
passed all three combined Linux ARM64 gVisor tests in 232 seconds.
The nine-interruption build
`54563770f2ec19c10dd163e2ee40e59eddc294ac98e9c9f937e5febefa6a726e`
passed the same suite in 267 seconds. A crash after confirmed deletion
left the executor permit charged. Reading the result after restart
released the charge. Repeating retirement returned the identical failure
receipt. The paced task test hit the PID limit once at 494 children.
Neither run left test containers or custom networks.

A repeat on Linux ARM64 with the pre-v4 SDK fixture completed in 304.14
seconds. The paced test reached the 1,024-task cgroup limit at 493
children, observed one kernel refusal, acknowledged live output and
retired the child after cancellation. The memory and output overflow
cases also retired before the next allocation. Unpaced bursts and
fleet-wide output storage remain unqualified.

On 2026-12-20 the Cellar 0.2.4 Linux ARM64 managed probe passed in
89.70 seconds. It hit the PID cap at 493 children and recovered success,
failure, cancellation, timeout and output overflow after restart. The
separate owner-loss probe passed all nine interruption points in 147.32
seconds. Both used the same host and retained its disk. Neither covers
permanent host loss.

#### Fleet placement and disk contention

Both split-role probes use Crab's 10-second serving lease, default log
publication timeout, 30-second replica durability budget and on-demand
paging. They leave batching and wake scheduling at SDK defaults. They
stop retrying explicit capacity refusals after 10 seconds. A single
start request can take longer. A cold refresh can hold the shared
[capacity claim](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/fleet/ownership.rs#L67-L90)
for three sample intervals without a previous answer. The basic fixture
samples once a second, allowing takeover inside the retry window while
reducing offered scans from 20 per second. The compute probe keeps the
SDK sample period and handler budget used by Crab Server.

| Profile | Host capacity | Fleet sample | Handler | Peer operation |
| --- | --- | --- | --- | --- |
| `basic` | Two slots sharing 1 GiB | 1 s | 10 s | 15 s |
| `standard-4` | One slot with 12 GiB | 5 s | 300 s | 30 s |

The compute probe also uses the server's 90-second shutdown budget.
Both profiles verify the exact CPU, memory and PID limits on both jobs,
refusal at capacity, streamed output and deletion after handoff. They
use two nodes on one VM with a SQLite bucket and a fixture parent.
Neither exercises HTTP workflow admission or real object storage.

On a disposable Linux VM with the two pinned images above, stage
[qualify_pressure.py](../../../crates/crab-server/tests/actions/qualify_pressure.py)
beside the binary. Use the same disk as the fleet databases and an empty
scratch directory. Run one probe at a time. Use separate disposable hosts
for the 128 MiB `basic` fault fixture and the 64 GiB `standard-4` probe.
For the latter follow the [current slot requirements](../../../crates/crab-server/CELLAR.md#concurrent-jobs).

```sh
mkdir scratch
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --trials 3
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --profile standard-4 --trials 3
```

Use an idle, dedicated Docker socket at `/var/run/docker.sock`. The
default is one trial. The harness checks the exact test name and
whether the selected profile requires an ignored test before accessing
Docker. The default `basic` and `standard-4` tests run normally. The PID
and spool cases require explicit opt-in. Repeated trials run serially and stop on the first
failed test, missing I/O stall evidence, leftover container or changed
network inventory. The probe never removes unfamiliar resources.

The writer reuses 8 MiB and syncs 64 KiB per iteration with a 25 ms pause.
A separate thread watches the 150-second probe deadline so a stalled sync
cannot prevent termination. A writer error or a writer still blocked
five seconds after the probe exits fails the trial. Even on failure,
the harness compares container and network IDs with the starting set.
Check the disposable host for leftover resources before retrying.
The report measures the share of elapsed time when at least one task in
the guest was stalled on I/O. Check the exit code, both node log seals,
the surviving peer's exact deletion record and the empty Docker inventory.

On 2026-12-19 three separate Cellar 0.2.4 `basic` pressure invocations
on a 2-vCPU, 3 GiB ARM64 VM failed at the first open. Each returned
HTTP 500 at the 10-second handler deadline. Guest I/O stalls occupied
71.0%, 67.2% and 68.8% of the respective trials. Two left an exited
fence helper and one left a created job container. Each also left two
empty bridges. The operator verified each image, host label and resource
ID before cleanup. The same binary without the writer passed in 95.63 s
and restored the initial inventory. The shared host had concurrent builds.
These are fixture failures. The production handler has a longer deadline.

On 2026-12-20, the first `compute-2` run with Cellar 0.2.4 on a
3-vCPU, 6 GiB ARM64 VM passed in 112.88 s with 72.1% I/O pressure.
The next run hit the capacity retry limit while the fleet sample
was refreshing. It left the Docker inventory unchanged. A five-second
sample can hold a refresh claim for 15 seconds, beyond the ten-second
probe window. Keep cold placement open.

After sharing the server's capacity retry code with the probe, three
consecutive trials on that VM passed. The second job first received
a capacity refusal while the first occupied the slot. Once the first
job retired, each retry consumed its refusal and reused the exact
reservation. Both jobs had 2 vCPUs, 4 GiB and a 1,024 PID cap. Each
trial streamed output, sealed both logs, recovered the same deletion
receipt on the surviving peer and restored the initial Docker inventory.

| Elapsed | I/O PSI some | Disk syncs | Acknowledged cursor |
| ---: | ---: | ---: | ---: |
| 39.09 s | 34.9% | 776 | 53 |
| 36.10 s | 44.4% | 601 | 53 |
| 37.56 s | 45.3% | 515 | 54 |

The probe retried typed refusals every 100 ms. The server retries on
its dispatch alarm and rechecks its own lease. These runs do not
establish a latency improvement or a production placement guarantee.

On the same VM the first `basic` trial retired the first job but
missed the second placement deadline after the fleet sample expired
during refresh. I/O pressure reached 51.1%. No containers remained.
The operator checked the host labels and removed the two empty test
bridges by ID. Three repeats passed in 31.95, 61.42 and 26.46 seconds
at 20.6%, 48.5% and 4.8% I/O pressure. All three recovered the original
reservation and restored the Docker inventory. The second repeat waited
for a refresh. The failures under heavier load remain unresolved.

With released Cellar 0.2.2 on a two-CPU ARM64 VM, two initial trials
with the default sample period and the old shorter lease and log budgets
missed placement. Both reported a refresh in progress. This comparison
changes multiple settings and does not isolate a cause. With the settings
above, the unassisted run passed in 59.81 seconds. Three runs with the
writer passed in 58.50, 51.67 and 63.76 seconds with 45.3%, 44.9% and 46.6%
I/O pressure respectively. Each routed and retired a job at capacity,
streamed the next job, sealed both logs and verified the deleted generation
after handoff. No containers or custom bridges remained. These were two
nodes on one host using a local SQLite bucket.

The 0.2.3 ARM64 probe with the shared
[disposable host cleanup](../../../crates/crab-server/tests/actions/runsc/cleanup.rs)
passed on one three-CPU VM in 104.76 seconds. Both nodes sealed their logs.
Linux recorded 44.99 seconds of I/O stalls during the trial with concurrent
host compilation. There was no synthetic writer. No containers remained
and the Docker network IDs matched the starting set.

A three-trial repeat with the existing ARM64 Cellar 0.2.2 fleet fixture
completed in 79.61, 91.28 and 88.34 seconds including the pressure
writer. Guest I/O stalls occupied 28.8%, 14.0% and 17.2% of those
intervals. Both nodes sealed their logs in each trial. The dedicated
daemon had no remaining containers and the network IDs matched before
and after each trial. This excludes whole-host loss and partitions.

#### Recovery across two hosts

The ignored `host::live_parent_handoff_between_hosts` case in the
[host fixture](../../../crates/crab-server/tests/actions/runsc/host.rs)
uses two isolated Linux hosts with independent disks. Only the runner
has the test images, gVisor and Engine service. The API starts the parent,
the runner executes the fixed `lost` job and the surviving parent observes
the same target and unread frame without another submission.

Use fresh working directories on both hosts. Connect each loopback peer
to its opposite host with private port forwards. The runner listens on
19881 and the API on 19882. Forward 19880 on both hosts to the same empty,
disposable S3 emulator with a bucket named `actions-fleet` in `us-east-1`.
Verify conditional creation and ETag replacement, including stale writes.
The fixture uses test-only identities. Never expose these ports or reuse
a backend between trials.

1. Write `runner` or `api` to the local `role` file. On the API write
   the runner's two image IDs (probe then fence, whitespace separated)
   to `images`. Start the identical probe on both hosts with
   `./cellar-runsc --ignored --exact host::live_parent_handoff_between_hosts --nocapture`.
2. Wait for both `ready` files. Create `begin` on the API. Once the API
   writes `witness`, create `running` on the runner. After `checked`,
   copy the witness to the runner. It is used only for final assertions.
3. For a handoff, create `release` on the API and require a clean exit.
   For abrupt loss, power off the disposable API VM instead, verify it is
   stopped and allow the 10-second serving lease to expire. Create `recover`
   on the runner. Require the runner test to pass and the test containers
   and bridges to be gone. Bound each process externally to 215 seconds.

For remote cancellation, run `host::live_cancellation_between_hosts`
instead on both machines with a fresh bucket. Use the planned handoff
sequence. At `release` the API sends cancellation to the exact target on
the runner before relinquishing ownership. After `recover` the runner
checks the durable cancellation and stopped container before replaying
cancellation or requesting destruction. The original target, generation
and unread frame must still match the witness. This exercises the SDK
transport with separate hosts and no access to Docker from the API.

With Cellar 0.2.2, two ARM64 Linux VMs and Moto 5.2.7, the runner passed
after planned handoff in 23.19 seconds and abrupt API VM loss in 53.42
seconds. The serving peer changed from `api` to `runner`. The container ID,
catalog allocation, execution target and unread frame matched. This covers
loss of the orchestration host with a surviving executor and object store.

On 2026-12-19, two Linux ARM64 VMs ran the same Cellar 0.2.4 probe
(`2adf99f21c41475e42304b9d9a12c920f5edd94766269373d7abef7fd5b251e7`).
Each trial used a new Moto 5.2.7 bucket with conditional writes checked
before launch. The runner verified the original target and unread frame,
rejected a stale generation and replayed retirement without changing
the tombstone. Docker returned to its original inventory each time.

| Trial | Runner elapsed | Observation |
| --- | ---: | --- |
| Remote cancellation | 18.99 s | The container had stopped before the runner retried cancellation. |
| Planned handoff | 15.31 s | Both logs sealed. The execution remained live through takeover. |
| Forced API VM shutdown | 30.44 s | The surviving runner took ownership after lease expiry and found the same running job. |

These trials used a test parent and the `basic` profile. The runner VM
and object store stayed available throughout.

#### Runner restart and peer partition

Use the two-host setup above through `checked`, substituting the same
test name on both hosts. Keep the API and object store alive. Verify the
runner's sole container is running and matches the target in `witness`.
Use a separate connection for storage so a peer outage leaves it reachable.
These two cases require room for a single `standard-4` sandbox (4 vCPUs,
12 GiB) plus the host services. The runner checks the effective cgroup
limits before writing `checked`.

For `host::live_runner_loss_between_hosts`, use a disposable runner VM.
Power loss will interrupt everything on that VM.

1. Save the runner's `original` file off-host for assertions. Force the
   VM off. Verify it stopped and wait longer than the 10-second lease.
2. Create `release` on the API. Wait for `held` before booting the runner
   from the same disk. Restore the runtime settings and port forwards.
3. Keep `state/` intact. Copy the saved file to `restart` on the runner.
   Run the same test there again. Once it writes `restarted`, create
   `recover` on the API. The same submission must return the original
   target with unknown status, no exit code and unread output. The result
   stays hidden until deletion and then reports incomplete logs and
   infrastructure failure.

For `host::live_partition_between_hosts`, keep both VMs running.

1. Disconnect both peer forwards, including established sessions. Check
   both peer ports are unreachable from the opposite VM and both storage
   endpoints still respond. Wait 70 seconds, within the 100-second
   coordination timeout and the command's 120-second lifetime.
2. Create `release` on the API. After `held`, create `isolated` on the
   runner. Wait for `live` before restoring the peer links. The API must
   retain the original permit and pending deletion without a result while
   the runner still sees the original live container.
3. Restore both links and create `recover` on the API.

In either case, require a passing API process before creating `finish` on
the runner. The API verifies the original tombstone, repeated retirement,
permit release and output from a new command in a different container.
Require a passing runner process and the original empty Docker inventory.

On 2026-12-19 the Cellar 0.2.4 probe
(`b37135bf7dd8ca6d5be87a85fa1e57c94b5d87c56b3a85833cf957b8d0a9c261`)
ran on two ARM64 Linux VMs with independent disks and a fresh Moto 5.2.7
bucket per trial. The runner had 3 vCPUs and 6 GiB of memory. Both fault
cases measured `cpu.max = 200000 100000`, `memory.max = 4294967296` and
`pids.max = 1024` on the live sandbox.

| Fault | Elapsed through cleanup | Observation |
| --- | ---: | --- |
| Forced runner power loss | 55.2 s | The API still held the permit 13.4 s after the power cut began. The same disk yielded an unknown outcome after restart. |
| Bidirectional peer outage | 99.5 s | After 70 s of isolation, teardown left the original job live and charged. Restoring the links allowed deletion and fresh execution. |

These are elapsed test times, including setup and a ten-second cleanup
check. The test parent calls the shared Crab executor directly. This
does not exercise the production Repository ledger, host watchdog or
HTTP admission path. Storage stayed online. Neither trial saturated the
resource limits.

#### Remaining Cellar gates

Burst PID pressure, sustained fleet handoff, unresolved daemon creates,
automatic runner failover, partitions across hosts, production-profile
pressure, broader traffic checks and credential tracing remain open.
See [power loss and storage isolation](#power-loss-and-storage-isolation)
and [replacement after disk loss](#replacement-after-disk-loss).

The earlier 0.2.2 qualification identified two release constraints.

- The [0.2.2 resource table](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/mod.rs#L139-L153)
  has no 2 vCPU, 4 GiB class. `standard-1` reserves 0.5 vCPU and 4 GiB.
  `standard-3` reserves 2 vCPUs and 8 GiB. Require a reviewed profile revision
  or a released Cellar class with the selected limits. The `basic` probe
  cannot authorize either substitution.
- Cellar [bounds each encrypted spool](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/managed.rs#L15-L16)
  but can [release container capacity on exit](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/mod.rs#L1772-L1782)
  while a [collector or reader retains output](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/containers/managed.rs#L117-L145).
  Running slots alone cannot bound host memory. Require Cellar to reserve
  output capacity before starting execution and retain the charge through
  the final spool release. Prove refusal with unread output from exited
  children and reuse only after that memory is released.

[Cellar #400](https://github.com/crabbuild/cellar/pull/400) merged
`compute-2` and one reserved output spool per configured host instance. A native node test with a
simulated Engine held unread data after exit, refused another submit at
revision zero without creating an exec, replayed and read the first target,
then accepted the second command after explicit retirement.

Two temporary tests of Cellar `bfbbcca74433` repeated the single-slot
sequence on a real ARM64 Docker daemon with gVisor. Linux reported
`cpu.max = 200000 100000` and `memory.max = 4294967296`. The second
trial touched 2 GiB of buffers and reached 2,211,115,008
bytes in `memory.peak`. In both tests, stopping the original container
freed compute capacity while its unread output still blocked execution.
The old target replayed, the original frame remained readable and a new
command started only after retirement. The temporary harness used the
upstream checkout independently.

This trial used the published 0.3.0 SDK and adapter. The enrolled
`crab-steps-v6` profile defaulted to one `compute-2` instance with 4 GiB
of capacity. A [signed second slot](../../../crates/crab-server/CELLAR.md#concurrent-jobs)
required another 4 GiB. The SDK charges a retained spool against its slot
through the last reader. Its encrypted payload is limited to 8 MiB
and 4,096 frames. Reissue approvals and drain peers before changing
the runtime. Repeat the pressure and partition trials on this release,
including competing collectors, before production deployment. The
standalone `basic` qualification fixture keeps its original limits.

#### Guest and host process limits

Use the [dedicated VM](#fleet-placement-and-disk-contention) with the
two pinned images. These tests intentionally exhaust task limits.
Run each separately and check the exit status and inventory.

```sh
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --profile compute-pids --trials 3
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --profile compute-burst --trials 3
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --profile compute-guarded --trials 3
```

| Probe | Load | Required result before cancellation |
| --- | --- | --- |
| `compute-pids` | One child every 5 ms | Live output and a new kernel PID refusal |
| `compute-burst` | Unpaced | Same kernel refusal and live output |
| `compute-guarded` | Unpaced through the managed job launcher | Both guest limits at 400, EAGAIN, no kernel refusal, peak below 1,024 |

On 2026-12-21 the published 0.3.0 adapter passed three standard
`compute-2` trials and three paced trials with the disk writer. The
paced trials reached 494 children apiece. Two raw bursts passed, then
the third hit the PID controller and lost live output. Docker recorded
exec exit 128 and container exit 2. The probe retired the child,
sealed both node logs and failed. The same host passed the managed
restart probe and nine separate owner-loss cases with its disk intact.

A direct Docker reproduction with the same script, no network and
gVisor diagnostic logging failed on trial five. The sandbox boot log
recorded `newosproc` and errno 11 creating an OS thread. Docker reported
exit 2 without an OOM kill. With Docker's guest `nproc` limits set to
400, all 12 direct bursts reached 392 children, reported EAGAIN and
left the container running.

The [managed command](../../../crates/crab-server/src/cells/executor.rs)
sets the same soft and hard limits in the guest before Node starts.
The bound applies to the job user. The host still enforces 1,024 tasks
across the runtime and workload. Do not infer a fixed ratio between guest
and host tasks from one image, CPU architecture or gVisor version.

On the published release a guarded split-role trial without the writer
passed in 24.94 seconds at 391 children and 820 peak host tasks. Four
writer runs and a separate idle run stopped at cold placement before
the workload started. One read-only observation showed two node leases
and a refresh claim without a previous sample. The claim lasted beyond
the 10-second retry budget.

[Cellar #457](https://github.com/crabbuild/cellar/pull/457) moves the
embedded node's first fleet scan after lease acquisition. With this
unreleased change and the same deadlines, all six guarded trials and
three standard `compute-2` trials passed with the writer. Each guarded
trial reached 391 children with EAGAIN and zero kernel PID refusals.
Host peaks ranged from 818 to 820 tasks. Live output, cancellation,
handoff and inventory checks passed. The guarded trials took 21.85 to
60.73 seconds with 4.9% to 57.4% I/O stalls.

The candidate used the Cellar source workspace on the same ARM64 VM.
Crab used published 0.3.0 in this trial. Repeat on the next published
adapter. Check other architectures, highly threaded workloads, independent
hosts and raw burst failures before approving a production profile.

#### Retained output across two slots

On the [disposable Linux VM](#fleet-placement-and-disk-contention)
provision eight CPUs, at least 32,000 MiB RAM and 128 GiB free on the
Docker disk for two `standard-4` slots. Allow extra space for the host.
Use the same empty daemon and scratch disk. This probe stops its own
job containers by ID after both commands exit.

```sh
TMPDIR="$PWD/scratch" python3 qualify_pressure.py ./cellar-runsc --profile spool --trials 3
```

The [probe](../../../crates/crab-server/tests/actions/runsc/host.rs)
leaves 6 MiB each on stdout and stderr in separate jobs. A second
parent can start a container but must see two explicit output capacity
refusals with revision zero and no execution target. The first precedes
any read. The second follows durable acknowledgement of all stdout
frames. A stale observer cannot consume the retry. Retiring one child
allows the saved command to run while the other job retains stderr.
The test verifies every sequence, channel, byte and digest across both
streams, each cgroup and the final inventory.

The [executor](../../../crates/crab-server/src/cells/executor.rs)
uses the existing dispatch alarm and command key. Each refused submit
adds one synchronized checkpoint of the command, bounded by Cellar's
256 KiB request limit plus checkpoint metadata. The next attempt replaces
it with intent before calling Cellar. A retry adds a Repository authority
read after the initial lease check. It makes no direct Git, artifact or
log object requests and adds no idle polling. The test uses local storage
and does not measure physical fleet replication costs.

On 2026-12-21, published Cellar 0.3.0 passed three trials without
the writer and three with it. One ARM64 Linux VM used Docker 29.5.2,
gVisor release-20261207.4 and the 128 MiB overlay. Each sandbox had
two CPUs, 4 GiB and 1,024 PIDs. Docker recorded nine exec creations
and nine starts in each set of three trials. Inventory returned to
baseline after each run. The six trials verified 72 MiB across
2,615 frames. These fixture parents share one physical host.
Independent host loss and sustained high pressure remain open.

| Disk writer | Elapsed | Syncs | I/O PSI some | Stdout frames | Stderr frames |
| --- | ---: | ---: | ---: | ---: | ---: |
| Off | 35.05 s | 0 | — | 228 | 205 |
| Off | 53.89 s | 0 | — | 213 | 205 |
| Off | 31.04 s | 0 | — | 235 | 234 |
| On | 32.21 s | 1,094 | 5.8% | 225 | 201 |
| On | 36.69 s | 1,042 | 14.6% | 218 | 220 |
| On | 33.66 s | 1,060 | 13.8% | 236 | 195 |

#### Earlier split-role trials

The 0.2.4 split-role trial passed in 66.26 seconds on one Linux ARM64 VM.
The API node routed to the runner, observed refusal at capacity and
confirmed retirement. After handoff, the surviving peer returned the
same deletion receipt. Both node logs sealed. Guest I/O stalls totalled
17.39 seconds. Docker returned to its original inventory.

On Linux ARM64 the 0.2.3 split-role fixture completed three consecutive
`basic` trials on one 3-vCPU, 6 GiB VM. The API peer routed to the
runner, refused a second allocation at capacity and retired the first.
The surviving peer read the same deletion receipt after handoff.
With the bounded writer syncing an 8 MiB file, elapsed times were
31.95, 25.21 and 24.65 seconds. Linux I/O PSI `some` measured 9.2%,
4.7% and 3.8% over 1,073, 849 and 840 syncs. Each trial restored the
initial Docker inventory after fixture cleanup. These trials cover
neither whole-host loss nor the larger enrolled resource profile.
The published adapter's seven child execution tests and one named
allocation test also passed on macOS.

The 0.2.3 Linux ARM64 `basic` run recovered success, failure,
cancellation, timeout and output overflow receipts after restart. The
paced PID trial reached 494 children and recorded one kernel refusal.
Workspace observations, collector disconnection and lease expiry passed.
The first abrupt-owner trial timed out after provider entry, before the
probe could prove the intended created-container fault. The reservation
retired and two empty test bridges required manual cleanup. An unchanged
repeat passed all nine process-loss cases in 124.47 seconds. Another
combined owner-loss and managed execution run passed in 232.62 seconds
with a PID refusal at 493 children. Keep cold-start timing, unattended
cleanup and full host loss open.

### Phase 1 — durable admission, parser and workflow-run state

**Dependencies:** Phase 0's interface decisions. **Owners:** `actions/`,
Repository actions, ActionRun, Cell address/application registration.

The [planning API](../../../crates/crab-server/docs/checks.md#inspect-native-workflow-sources)
can proceed independently of the execution driver. Discovery and event
preview read an authorized default-branch snapshot. Manual admission binds
the submission to the actor, repository, ownership epoch, filename, inputs,
branch selection and expected commit. Each new admission reconciles the
default branch's complete path set against the last reserved Git generation.
Older generations cannot overwrite newer ones. A path absent from a capture
loses its UUID, and a transfer resets all workflow identities.

After the first reservation, normal Git publication and recovery check the
default branch before they delete the publication decision. Receive validation
has compared the workflow directories of the old and the new commit by then.
If they match, the decision already names the next commit, and its completion
needs no storage request for it. Such a push takes 81 storage requests in
`api::actions::tests`, a push to another branch 73, and one that changes a
workflow 141. Any other changed tip triggers a directory listing. A partial or
failed listing breaks identity continuity for every path. The next complete
capture assigns new UUIDs. This process never dispatches a workflow.

The Repository reserves quota with the frozen intent. Only confirmation of the
source transaction can convert that charge into a run and retryable start.
The ActionRun owns the job
rows, queue expiry and cancellation. One run or queued job holds a
concurrency group and the newest other claimant waits. A newer one replaces
the waiting claimant in the admission transaction. It stops the holder
only when its `cancel-in-progress` is true. A claimant that the enrolled
executor cannot start ends instead of replacing one that it can. So does a
run whose event is older. The group passes on once the holder's sandbox
retires. A job replacement cancels only the displaced matrix leg and
records the replacing run.
The planner freezes the inputs, event fields, conditions and expanded
ranges of each dependency and matrix leg. Admission and cancellation
walk the same graph in dependency order. Each reusable workflow applies
its inner rules first, then its caller's condition and parallelism limit.
A partially settled group keeps its dependents blocked. Once the last leg
settles, the group contributes one result. The order of precedence is
failure, cancellation, success, then skipped. A tolerated failure counts
as success. A matrix with `fail-fast` cancels unfinished siblings after
an untolerated failure. Explicit status checks can queue cleanup in that
transaction. Replacement of the last outstanding job delivers the normal
terminal receipt.

For an otherwise ready matrix, the next eligible leg
fills the vacated `max-parallel` slot. Start and cancellation replies carry
the current set of queued job indexes. The Repository applies that demand
only for the matching delivery, claims newly eligible groups once and
reserves up to two jobs across all attempts. With an enrolled executor it
reserves only for runs that the current approval covers, up to the signed
slot count. Waiters rotate by attempt
after each grant. Each reservation also arms durable delivery to ActionRun.
Only the matching attempt can record the grant for still-queued jobs before
the run expires. A run expires at its queue deadline until its first job
opens a claim, then at its run deadline. Replay cannot shrink the accepted
set. Cancellation
preempts delivery and removes the affected receipts in the same transaction
as the job changes. The Repository delivers any surviving set again.
Run detail reports `reserved_jobs`, `permits_pending` and `executor_jobs`.
A private Repository command binds an acknowledged reservation to the
immutable attempt, job, executor and manifest before open. Retries
reconcile the same name. The ledger keeps one charge while either the
queue or the executor holds the job. An unknown outcome retains it.
A permanent refusal before provider submission or a newer Deleted
record for the exact bound generation clears the executor claim. A terminal receipt
waits for cleanup. These state transitions use the native Repository.
ActionRun binds the first generation in the configured sandbox class.
A typed capacity refusal keeps the slot charged while the 60-second
lease runs down. The next dispatch alarm must consume the stored refusal
before trying the exact same reservation. This uses the open checkpoint
and the existing three-second dispatch alarm. A second retry needs
another capacity refusal. No waiting job renews its placement lease.
A separate [execution capacity refusal](#retained-output-across-two-slots)
can follow staging. Only that explicit refusal allows the alarm to retry
the same staged command under the original deadline.
After an ambiguous start it records the original reservation. While
the lease remains live, the next alarm can inspect that same child.
Recovery from a reservation requires both a ready child and a running
provider, even when the parent already saved Ready. The alarm records
the exact allocation and checks Repository authority again before
submission. It never repeats create after an ambiguous reply. A stopped
provider leaves the charge pending until retirement.

When the open intent exists but the named reservation is absent, only
a terminal attempt can close admission for all its children. ActionRun
awaits both Cellar retirement checkpoints and checks the name again.
Cellar retains deleted allocation names, so a reservation racing closure
cannot pass as an unstarted job.

Partial cancellation leaves sibling admission open. After durable
revocation, the parent checks the original assignment name while
excluding an in-flight open. A busy open retries on the existing alarm.
A delayed opener rechecks its permit under the same lock. An absent
reservation releases only the unbound claim for that revoked job.
This requires Cellar to fence previous activations and persist a
reservation before any provider request. See the
[executor claim lifecycle](../../../crates/crab-server/CELLAR.md#cell-classes).

On 2026-12-19 the [signed enrollment test](../../../crates/crab-server/src/cells/native_tests.rs)
exercised this gap with Cellar 0.2.4 on macOS ARM64. It observed the
matching intent in the ActionRun alarm before the first reservation,
then restarted Cellar on the same disk. A second signed submission
waited for the slot. Cancelling the first run produced a Deleted parent,
an empty executor claim set and a grant for the waiting run. The test
used the native Repository and ActionRun without a container service.
It covers an interrupted open before provider contact. It does not
prove recovery after losing a runner disk.

The two-leg variant also replaces only the first job after restart.
It checks that the sibling holds the sole claim and reaches the open
checkpoint on the same parent while the replaced job stays cancelled.
Then it cancels the remaining job and checks that the next signed run
receives the slot after the parent reaches Deleted.

A writer may cancel the whole attempt through the manual API. This shares
the durable delivery queue with replacements, even while waiting for
start acknowledgement. The attempt keeps its charge until its terminal
receipt arrives. These records grant no execution or check-publication
authority.

The planning subset covers typed manual inputs, branch and path previews,
dependency ordering, static matrix expansion, [bounded conditions](../../../crates/crab-server/docs/checks.md#planning-conditions)
and local reusable jobs. A fully skipped prerequisite propagates through
implicit success conditions. Explicit status checks can queue work when
all prerequisites have settled. A skipped matrix or local call contributes
one result. A run with only skipped jobs records `skipped`
and sends a terminal receipt without claiming concurrency groups. Values
that only an admitted run has, such as its pull request number, stay
unresolved in the approved plan. Admission binds them before it evaluates
job conditions and concurrency groups, so one approval covers every pull
request. Plans
retain exact source text, the SHA-256 of the same inventory used by the
offline bundle verifier, and the action revision and SHA-256 of each
selected archive. A new reservation checks these against the compiled
catalog before charging quota. Submission replay keeps its original plan.
Until verified external plan storage is available, refuse encoded plans over 96 KiB to
stay within the 128 KiB Cell document limit.
This is more restrictive than the proposed 256 KiB product budget.

The [private report command](../../../crates/crab-server/src/cells/repository/actions/reports.rs)
accepts signed heartbeats and terminal observations for a matching ready
allocation. The [scheduler](../../../crates/crab-server/src/actions/plan/schedule.rs)
reads those observations to resolve job outputs, including step outputs,
runner fields and `hashFiles`. An inventory contains only relative names
and SHA-256 values from the executor. The server hashes the selected
digests in lexical path order. No matches yield an empty string. Missing
inventory fails evaluation. The collector takes an inventory only when the
following step or the job outputs use `hashFiles`. Each literal pattern
requests a start directory and a path ending. The collector walks from
those directories without entering linked ones and sends only candidate
hashes. A linked file counts as its target's content. The server
rejects a pattern whose scope was not reported and applies all glob and
exclusion rules to the candidates. Dynamic patterns require
all hashes. An inventory over its limits fails only the `hashFiles` call
that needed it. The supported patterns are the same bounded
subset as path filters. Matrix outputs merge in frozen leg order. Local
calls expose only their declared links.

The private ActionRun step read reuses the scheduler's call, dependency
and matrix contexts. It reads the captured YAML and bounded observations
without opening Git or the host filesystem. The caller supplies the
workspace inventory and prior step outcomes. Only a held grant may
prepare a step. This read neither verifies a heartbeat nor permits launch.
The signed heartbeat now caps renewal at its own absolute expiry. When
the Repository revokes an assignment the original parent requests managed
cancellation for the bound manifest before destroying the generation.

For each workflow the operator pins one repository, ownership epoch, expanded
plan and executor identity to two immutable image IDs using a signed policy.
The source scope selects one commit or one exact trusted branch and workflow
path. The latter trusts scripts and other source changes across commits. In
place of a plan digest it can also say `any`. Whoever changes the workflow file
on that branch then decides its jobs as well.

A server reads up to 256 of these policies from
[one directory](../../../crates/crab-server/src/cells/approvals.rs) and follows
its changes every five seconds. A document that does not match the server
approves nothing, but stops neither Git nor the other workflows. The automatic
policies of a repository name the same trusted branch, and one event starts up
to 16 workflows. Each run and its sandboxes name the digest of their policy
without its expiry. Replacing one policy therefore leaves the runs of the others
alone, and renewing it also its own. Several policies can name one workflow, so
that an operator can approve its next version in advance. An event records only
the paths of its workflows, and the plan decides which policy covers the run.

A policy can name an image that the operator derived from the released one, for
example to add a compiler. The server configuration then names the same image,
because a Cell class has one image. The signature of the deployment authority
covers its ID, and the release catalog says nothing about it.

A Repository Cell grants as many jobs as the server has slots and knows nothing
of the other repositories. The server therefore keeps the granted jobs of all
its repositories in one queue in memory. Only a job at its turn claims a
sandbox. A waiting job has no claim, lease or time limit. When a sandbox is
gone, the server wakes the next run. If that fails or the server restarts, a
waiting run asks again within a minute.

Each run still uses the immutable commit captured at admission. A manual
preview on the default branch returns the plan digest without queueing work.
A grant wakes the parent. The Repository acknowledges the claim before the
parent opens an isolated child. A fresh authority read gates submission.
One managed command runs up to 48 steps in a shared workspace.
The alarm checkpoints and acknowledges bounded observations, evaluates
the next step and rechecks the Repository lease before sending it.
A fixed in-sandbox helper publishes each numbered instruction by rename.
Docker archive writes did not reach the private runsc root overlay in
the disposable Linux probe. A retry can repeat a delivery to the same
slot. Only the original command consumes that slot. Terminal reports
require a drained stream and a successful collector exit. Discovery,
preview and submissions without an approval stay inert.

The enrolled parent renews a confirmed running execution when at most
30 seconds remain in the 60-second lease. The Repository verifies the
next signed sequence against the original permit. The signed renewal must
advance the ticket. The original job, run and approval deadlines stay fixed.
A workflow cancellation removes the leases and their alarms in the same
transaction. The sandbox still occupies its slot until confirmed retirement.
The parent sends only the committed expiry signed for the child scope.
A separate local receipt makes missed delivery replayable without
changing the frame acknowledgement digest. Each renewal normally adds one
managed status check, one Repository mutation, one sandbox write and one
local receipt. It does no Git transfer. Idle runs have no heartbeat.

The collector accepts a valid
extension only before the previous deadline's five-second margin.
A missed renewal prevents a success report and stops every process of the
job. The collector finds them by session, because gVisor can lose track of
a process group whose leader has exited.
The worker verifies the same signed expiry before submission and on
renewal. Each delivery adds one filtered local engine lookup. Startup
inspects both immutable image IDs. A monotonic worker timer kills that
container at expiry without relying on the parent or collector. Cellar
routes cancellation and records deletion intent before asking the child
host to destroy the generation. The worker fences renewals and signals
the bound ID at this boundary. A separate process watches for worker
death via a private pipe. It can signal only the original ID. It runs
without server configuration and cannot release capacity. The worker
also watches that guard. An exit while armed prevents renewal and
triggers an immediate stop for the original container ID. Normal disarm
removes the timer first. The monitor identity fences delayed exits and
late engine replies across replacement. The surviving guard still needs
the local engine. Host failure or simultaneous loss of
the worker and guard remains outside this protection.

#### Execution logs

The signed approval decides what a log shows. By default the collector
encodes only approved line indexes and redaction markers. With `log_text`
it sends each line as a terminal would show it, without control characters,
and hides the values that a step names with `add-mask`. A job holds no token
or service grant, so nothing else needs redaction yet. Filter credentials at
this boundary before any job receives one.

[Writers can page through logs](../../../crates/crab-server/docs/checks.md#execution-logs)
as commands run. ActionRun keeps a checksummed manifest per job.
Repository storage holds up to 64 immutable pages per job. A page ends at
256 lines of a stream or 31 KiB of encoded lines. Each step allows 4 MiB per
stream and eight pages. Readable logs let a step use the pages that earlier
steps left over. A longer step keeps its approved lines
and its newest others on the final page, with a count of the lines left out.
Raw output shares a 16 MiB limit
across both streams and all steps. A step over either byte limit fails.
The collector charges incoming bytes
and ActionRun checks cumulative receipts, counting each completed step
once. The frame checkpoint charges up to 3 MiB for all observations
and log pages in a job, with no additional charge on ack replay. This
does not qualify aggregate spool space across jobs on Cellar 0.3.0.
A managed frame can contain multiple
pages or part of a page. Checkpoint it before provider acknowledgement.
Consume one complete page and advance the saved byte position atomically.
Only the final observation can release a new instruction. Stream drain
still gates a successful seal.

A quiet command would otherwise hide its last lines until its page is
complete. The collector sends the visible lines of an unfinished page once
the oldest has waited for three seconds, or 1% of the job's age if that is
longer. ActionRun keeps them beside the manifest, joins later ones and
finally stores the whole page. A steady printer costs at most about 350 such
records in its first hour, each with three Cell commits and no object of its
own. Redacted lines wait for their page. A job that ends early keeps the
lines it already sent.

A step that fails without output of its own needs a reason in its log. The
collector reports only a code, such as `timeout` or `directory`. The server
adds the matching sentence after the output. The guest cannot place
text in a log this way.

The [log ledger](../../../crates/crab-server/src/cells/action_logs.rs)
reserves the next page's size and digest before any upload. The parent
reserves billed storage before a conditional PUT. A lost reply requires
an exact match at the same repository, run, attempt, job and cursor.
The parent rechecks the job permit before publishing the page. Unpublished
pages stay out of the visible count and digest. An authorized read checks
the attempt, up to 32 job IDs, the deadline and one manifest. It verifies
the requested object's length and SHA-256 before decoding or rendering.

The [storage test](../../../crates/crab-server/src/cells/application/action_output_tests.rs)
covers lost replies, revoked permits, corruption and expiry. Budget one
PUT and up to two verification reads per page attempt, one GET per page
view and one DELETE per key per collection attempt. No LIST, Git read
or idle log polling is needed. Each object is at most 32 KiB. The 32-job
limit bounds an attempt to 2,048 objects and 64 MiB. These figures exclude
retries, Cell replication, billing and the managed frame spool.

After retirement and terminal delivery, the 30-day expiry alarm removes
up to four frame checkpoints and schedules up to eight page deletions
for one job per pass, including any outstanding upload. The cursor advances
only after deletion and billing release. Expired reads return receipt
metadata even while cleanup retries. Source expiry is independent.

Remaining gates include automatic failover, cross-host partitions, arbitrary
actions and multiple checkouts, object-backed logs at the full output
budget and end-to-end failover. The operator still needs certified
release media, independent production keys, provenance and upgrade
evidence. Phase 4 covers opt-in PR updates and required check selection.

#### Phase 1 requirements

The full phase requires the following capabilities.

- Implement automatic discovery, section 4 parsing, event filters, expression
  phases, matrix and local workflow expansion. Verify the catalog and freeze
  dependencies in the validated plan. Surface source-located diagnostics.
- Add repository schema preparation and new-run initialization; ordinary serving
  never installs missing feature DDL. New repository creation initializes it.
- Add ActionRun state, domain deduplication, deadlines, job dependencies,
  repository-wide admission accounting and result/start outboxes.
- Compose existing Repository alarm recovery with native Actions deadlines.
  Preserve current class/target checks and native output/durability gates.

**Exit gate:** real Cells accept a manual intent, recover the same run after a
lost response/restart, expose its queued jobs, and refuse altered duplicate
payloads, unsupported YAML and stale authority. Existing issue-transfer recovery
still completes while Actions work is due.

#### Offline release catalog verification

Run the [media verifier](../../scripts/release/verify_actions_catalog.py)
from the trusted release checkout. Supply the PEM verification key,
expected server commit and target platform independently of the media.
The detached Ed25519 signature covers the exact JSON bytes (at most 16 KiB).
The catalog has these fields.

| Field | Required value |
| --- | --- |
| `schema`, `source` | `crab.actions.v2` and the full server commit |
| `expires`, `platform` | Future Unix time in seconds and `linux/arm64` or `linux/amd64` |
| `inventory_sha256` | SHA-256 of the exact checked-in `inputs.sha256` bytes |
| `image_sha256`, `fence_sha256` | SHA-256 of the uncompressed OCI archives `runner.tar` and `fence.tar` |
| `image`, `fence_image` | Distinct Docker image IDs, each the selected manifest digest or its configuration digest with the `sha256:` prefix |
| `manifest`, `fence_manifest` | Each selected OCI manifest descriptor with `digest` including the `sha256:` prefix and byte `size` |
| `labels` | `["ubuntu-24.04", "ubuntu-latest"]` |

The media directory contains `catalog.json`, `catalog.sig`, `runner.tar`, `fence.tar`
and the action and platform-specific Node archives named in the inventory.
Keep it immutable during verification. The tool verifies the selected
manifest, configuration, platform, compressed layer digests and uncompressed
[DiffIDs](https://github.com/opencontainers/image-spec/blob/v1.1.0/config.md#diffid).
Use Python 3.14 or later for zstd layers. Each image can expand to at most
4 GiB. Put `TMPDIR` on a volume with space for the largest expanded runner
layer and both selected images when installing.

The [image check](../../scripts/release/actions_image.py) compares the installed
checkout and setup-node trees, Node 20 binary and Node 22 tool cache with the
verified inputs. It checks regular file contents, modes, npm links and the
completion marker without extracting files to the host. Build with the
[offline installer](../../../crates/crab-server/tests/actions/install_inputs.sh)
and its standard umask. Use a numeric non-root user, no image volumes and no
entrypoint. The server's idle command would only become its arguments.
The selected trees must be installed once. Later replacements and
[whiteouts](https://github.com/opencontainers/image-spec/blob/v1.1.0/layer.md#whiteouts)
that hide them fail verification.

Export each image as one OCI manifest. The tool refuses Docker media types,
and attestations would add an index. Run this in the build context of the
image on a daemon with BuildKit.

```sh
docker build --pull=false --network=none --provenance=false --sbom=false \
  --output type=image,name=crab-actions-runner,oci-mediatypes=true,unpack=true .
docker save crab-actions-runner -o "$media/runner.tar"
```

On an offline release host, select reviewed manifest digests and an
expiry in Unix seconds. Set both IDs from the release host's immutable
image records. Docker can use the platform manifest digest or the config
digest. A tag or multi-platform index ID is refused. Require the same
ID on every enrolled engine. Review the prepared bytes before signing.
On the installation host run only the verification command with the
independently trusted Ed25519 PEM public key.

```sh
python3 -B crab/scripts/release/verify_actions_catalog.py "$media" \
  --prepare --source "$(git rev-parse HEAD)" --platform linux/arm64 \
  --runner-manifest "$runner_manifest" --fence-manifest "$fence_manifest" \
  --image "$runner_id" --fence-image "$fence_id" \
  --expires "$expiry" > "$media/catalog.json"
openssl pkeyutl -sign -rawin -inkey "$offline_release_key" \
  -in "$media/catalog.json" -out "$media/catalog.sig"

python3 -B crab/scripts/release/verify_actions_catalog.py "$media" \
  --key "$trusted_key" --source "$(git rev-parse HEAD)" --platform linux/arm64
python3 -B -m unittest crab.scripts.tests.test_verify_actions_catalog
```

Verification alone prints a receipt and leaves Docker untouched. To load
both images on a drained Linux executor, use the same command with the
local Docker socket. Check the daemon's `runsc` registration after any
restart. Use `--overlay2=root:self,size=68719476736` for the CI runner.

```sh
python3 -B crab/scripts/release/verify_actions_catalog.py "$media" \
  --key "$trusted_key" --source "$source" --platform linux/arm64 \
  --install-socket /var/run/docker.sock
```

Supply `source` from trusted build records. The installer stages only the
two selected manifest graphs in private files and rechecks their bytes.
It discards source tags and unrelated images. Both graphs and the
catalog must pass before the first import. It checks the daemon platform,
capacity and runtime, loads the fence first and compares each Docker ID
with its signed value. Keep the host drained if any check fails. An import
can leave an image installed. Correct the cause and rerun with the same
media. Require the JSON receipt before signing a deployment policy.

The ARM64 qualification used a disposable release key, the local action
archives and the two images below. On an empty Docker daemon, the Linux
installer loaded only those IDs. Its receipt matched the independent
verification on macOS. A repeat install of both images also passed.
An offline gVisor process reported Node 20.20.2 and 22.24.0, npm 10.9.9
and Git 2.56.1.

| Image | Selected manifest |
| --- | --- |
| Runner | `sha256:4304ec2297e3430866a7b7d43582b467d5243d845f5c9971e5305bba6ce7d5b5` |
| Fence | `sha256:95d5e2f33d4dd3443768adc201d8da95c12f7678a6f1dc2afe6bce1e203ed06b` |

Before the admission checks, two artifact trials on a 2-CPU, 4 GiB VM
returned HTTP 502 on the second job. Cellar logged memory shedding.
Both left an exited container and two empty bridges. The operator
verified the immutable IDs and ownership labels before removing them.
After resizing, the VM lost its `runsc` registration. One launch failed
and retirement remained pending through the six-minute test deadline.
The startup check covers a missing runtime at enrollment. The
[start check](../../../crates/crab-server/src/cells/watchdog.rs)
also runs on the selected host before calling the container provider.
Losing the runtime during a provider call still requires reconciliation.

On the same VM with 6 GiB and the runtime restored, the unchanged
artifact trial passed twice in 50.17 and 50.20 seconds. With the initial
512 MiB server allowance it passed in 50.71 seconds. The Node workflow passed in
120.05 seconds and the worker-loss probe in 12.01 seconds. These HTTP
fixtures sign synthetic catalog descriptors for the installed image IDs.
Neither HTTP trial triggered memory shedding. Both still logged missing
wake sources during shutdown.

#### Standalone offline installation

For qualification, build from the trusted release checkout after signing
the catalog. Use Python 3.11 or later and OpenSSL 3. Set `source` to the
full commit from the server build record. Use a new `release` directory
and keep `receipt` outside it. Run from the repository root.

```sh
set -eu
python3 -B crab/scripts/release/package_actions.py "$media" \
  --output "$release" --key "$trusted_key" --source "$source" \
  --platform linux/arm64 > "$receipt"
openssl pkeyutl -sign -rawin -inkey "$installer_signing_key" \
  -in "$release/crab-actions.pyz" -out "$release/installer.sig"
```

The [packager](../../scripts/release/package_actions.py) checks the finished
archive with the packaged verifier before publishing the directory. The
receipt includes both SHA-256 digests. The installer carries the verifier
and input pins. The archive contains only the catalog, signature, two OCI
archives, pinned actions and target Node distributions. Leave room for
the archive, its unpacked copy and temporary layer data. Import also needs
space for the staged graphs and Docker storage. Packaging and installation
make no object-store requests.

Keep the separate Ed25519 installer signing key offline. Transfer only
`crab-actions.pyz`, `installer.sig` and `media.tar` to a protected directory.
Obtain the installer public key (`installer_key`), catalog public key
(`trusted_key`), expected commit and platform independently. Authenticate
the executable before running it. On a drained Linux executor with the
runtime above, run from the transfer directory. Set `new_media` to an
unused path under an operator-owned directory.

```sh
set -eu
openssl pkeyutl -verify -pubin -inkey "$installer_key" -rawin \
  -in crab-actions.pyz -sigfile installer.sig
python3 -I crab-actions.pyz media.tar --unpack-to "$new_media" \
  --key "$trusted_key" --source "$source" --platform linux/arm64 \
  --install-socket /var/run/docker.sock
```

Omit `--install-socket` for verification and unpacking on a controller.
The installer accepts only the packager's fixed USTAR layout. Limits are
4 GiB per OCI archive and 256 MiB per pinned input. It checks signed
archive digests before inspecting image contents and rechecks expiry
after import. The new directory appears only on success.
If import fails, keep the host drained and inspect both image IDs
before retrying. Compare the receipt with the build record before pointing
`catalog` and `catalog_signature` at the new directory's `catalog.json` and
`catalog.sig`. Retain previous media and images for outstanding jobs and
cleanup. Follow [executor enrollment](../../../crates/crab-server/CELLAR.md#actions-executor-enrollment)
before admitting work.

On 2026-12-20, two ARM64 builds from the same signed inputs produced
identical bytes for both files. The disposable catalog named the debug
server source `eceb385ff31` before rebase. The build tree's Rust sources,
manifests, lockfile and pins matched that revision.

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `crab-actions.pyz` | 23,997 | `8f2a1cda14f90a1a0d81b50feb8f47e2ef938543d3ce25ac20a19221c843076b` |
| `media.tar` | 705,525,760 | `1fd83f119b1929c378770e2673d4f3cfc8b482ff3f3f641d88fc985fc6820e17` |

An initial installer on an empty ARM64 daemon loaded both images from
test media for `981ae4f886a`. It rejected the replacement catalog under
the old public key, then accepted it with the new key. With the replacement
media, `--split late` held the original claim until the private runner
joined. Both jobs, eight log pages and the ZIP replayed after restart
in 273 seconds. The controller and runner shared one VM.

The installer listed above reloaded the same two image IDs on the drained
host. The old installer key and stale server source failed verification.
A repeat unpack preserved the active directory. With the replacement
catalog and `--cold-replay`, the [process test](#signed-media-through-process-restart)
finished in 244.5 seconds. It restored both jobs, the 300,206-byte ZIP
and eight sealed pages without another sandbox launch. Direct RustFS
inspection found 3,236 bytes across eight log objects. The host had no
remaining containers or volumes.

These trials used disposable keys and a separately supplied debug binary.
Only the install client ran in an empty network namespace. Release signing,
AMD64, whole-host DNS and connection evidence, and reruns across an action
revision change remain open.

#### Measure offline installation and execution

Use only a disposable Linux VM with console access. The
[test firewall](../../../crates/crab-server/tests/actions/offline.nft)
blocks outbound traffic, including DNS and clock sync, and drops all
forwarded traffic. It permits loopback except DNS and replies to inbound
SSH on port 22. Applying it on a shared host can disconnect users and
interrupt services.

1. Provision Docker, gVisor, Python, OpenSSL, Git and `nft`. Use a guest
   with a dedicated `systemd-timesync` user and an accurate clock. Stage
   the trusted binary, installer, verification keys, archive and test
   files. Use loopback for RustFS or an inbound SSH reverse tunnel.
2. Run from the directory containing `offline.nft` before installing
   images. Verify that the full table is present and keep the counters.

   ```sh
   sudo nft -c -f offline.nft
   sudo nft -f offline.nft
   sudo nft list table inet crab_actions_trial
   ```

3. Run the [standalone install](#standalone-offline-installation) and
   [process test](#signed-media-through-process-restart). After each,
   read the table again. Require unchanged rules and zero increases in
   `dns`, `other_output` and `forwarded`. Report the SSH reply, clock
   service, IPv4 membership and IPv6 control counters separately. The
   firewall still drops membership reports and clock traffic. Dispose
   of the VM.

These counters measure packets at the guest's output and forwarding
hooks. They cannot detect calls rejected within an isolated namespace
or identify names served from a local cache. Keep separate application
and resolver evidence for the release gate.

On 2026-12-20 the ARM64 debug build for `43817a2a819` used Cellar
0.2.4. The binary's SHA-256 was
`82ab4794347ab7302ea696c2503feed43a7973e99d6284bb078514db41d76607`.
The server with local or remote placement and the private runner all
rejected a stale configured commit, even with the stale value supplied
in the process environment. The matching build and catalog used
disposable keys.

The initial network trial failed its traffic check despite successful
job and log replay. Five blocked packets totaled 477 bytes. A repeat
with protocol counters observed four 40-byte IGMPv3 membership reports
to `224.0.0.22` when the Docker bridges appeared. The final fixture
counts those drops separately.

A fresh VM started with no images, containers or volumes. The table
below shows packet increments between rule checks. The guest used
loopback and an inbound SSH tunnel to a separate RustFS instance.
The firewall rules stayed unchanged. Each unexpected count includes
DNS outside the clock service, other outbound packets and forwarding.

| Interval | SSH replies | Clock DNS | IPv4 membership | IPv6 control | Unexpected |
| --- | ---: | ---: | ---: | ---: | ---: |
| Install both images | 37 | 60 | 0 | 2 | 0 |
| Stage fixture and check revisions | 66 | 0 | 0 | 0 | 0 |
| Cold replay | 3,879 | 120 | 4 | 25 | 0 |
| Late private runner | 4,416 | 100 | 4 | 24 | 0 |

Cold replay took 135.6 seconds. Late enrollment with two processes
on the same host took 120.4 seconds. Each trial launched two job
sandboxes, restored the 300,206-byte ZIP and replayed eight sealed log
pages. Direct inspection of each bucket found eight log objects totaling
3,236 bytes with only redactions and approved line indexes.

After both trials, requesting a DHCP renewal on the idle guest caused
exactly one 317-byte drop. A separate UDP port counter confirmed the
lease request. That reproduces the remaining packet size from the first
trial at the guest's 30-minute renewal deadline. Its original sender
was not recorded. Keep unexpected drops visible on long-running hosts.

#### Signed media through process restart

Use a disposable Linux VM with the images installed above, an otherwise
empty Docker daemon, Git, Python, OpenSSL 3 and the Linux server binary.
Persist the `runsc` registration with `--overlay2=root:self,size=68719476736`
in the host's Docker daemon configuration. Verify it again after a reboot.
A runtime binary and loaded images alone cannot start an executor.
The probe checks the active daemon before creating replacement Cellar
state and when confirming runtime restoration.

Follow [executor enrollment](../../../crates/crab-server/CELLAR.md#actions-executor-enrollment)
to embed the source revision during the build. On a fresh trial the
probe checks `cells runtime` against the verified catalog before creating
the repository. Both placements require the configured source to match
the binary. Enrollment also checks the signed catalog against that pin.

Use a fresh bucket in a disposable RustFS instance. Supply local test
credentials through `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
Set `AWS_ENDPOINT_URL_S3` to `http://127.0.0.1:PORT` and `TMPDIR` to a
private writable volume. Run from the repository root.

```sh
python3 -B crates/crab-server/tests/actions/qualify_process.py \
  --binary "$server" --bucket "$bucket" --media "$media" \
  --key "$trusted_key" --source "$source"
```

On a host without a checkout, copy the process script, `qualify_pressure.py`
and `artifact-context.yml` together. Pass `--installer /path/to/crab-actions.pyz`
after authenticating it as above and set `media` to the verified directory.

The [process test](../../../crates/crab-server/tests/actions/qualify_process.py)
verifies the media again, pushes the [two-job fixture](../../../crates/crab-server/tests/actions/artifact-context.yml)
over Git HTTP, signs the returned plan with a disposable issuer and
restarts with execution enabled. Expect two successful jobs, an exact
ZIP digest and contents, the same dispatch response, download and nine
log pages after another restart, no containers, unchanged Docker volumes
and the same two host bridges. Check two pages of 256 redactions
followed by the approved `build ready` line. The extra page records
setup-node. The parallel and rerun fixtures each retain their eight-page
check. Only the trusted local operator path is exercised. Dispose of the
VM and bucket after inspection. Failed runs retain private keys and logs
under `TMPDIR`.

For retained checkout, stage [artifact-rerun.yml](../../../crates/crab-server/tests/actions/artifact-rerun.yml)
beside the script. Use a disposable repository. The test grants permission
to replace its only branch and pushes an unrelated root with a lease
on the original tip. Append `--rerun`. Add `--split late` for separate
API and runner processes, `--cold-replay` for empty local Cellar directories
after shutdown, or both for a cold restart of both roles.

1. After the first success, confirm that no branch or tag advertises
   the original tip. Restart and preview the new tip.
2. Rerun the original commit under the same approval. Only the attempt
   number and scheduling window may change. An old cancellation must
   return 409 and leave the new jobs running.
3. Restart again. Replay both submissions and check for exactly four
   sandbox starts. The two `bundle` ZIPs must contain `captured-1` and
   `captured-2` respectively. Swapping attempts must return 404.

For a wall-clock renewal trial append `--long-job`. Allow 80 minutes of
signed catalog validity. The producer requests 150 minutes and sleeps
for 61 minutes inside its first step. Expect at least 3,660 elapsed seconds,
successful artifact delivery and the same replay and retirement checks.
The harness waits up to 70 minutes for completion. Repeat on a fresh
two-slot host with `--long-job --parallel`. Run outage cases separately.

For a two-slot host, repeat with `--parallel` on a fresh deployment.
The [three-job workflow](../../../crates/crab-server/tests/actions/parallel.yml)
starts two independent 80-second shell commands. The test observes
two live Docker execs and both HTTP claims. A dependent job checks
that the commands overlapped for more than the 60-second lease and
verifies the downloaded artifact. Expect three distinct sandbox starts
and eight log pages, with no extra starts on replay.
Combine `--parallel --worker-loss` to kill the server while both commands
are active. Both children must stop within the same ten-second window
before restart. Replay must return the original attempt, which has
[ended](#runtime-outage-and-worker-loss) without artifacts.
The fresh run must exercise both slots again, for five distinct starts
across the two attempts.

On Linux ARM64, debug build `7107e181317` used Cellar 0.2.4, offline
test-signed images, gVisor, a four-CPU VM with 14 GiB RAM and a 12 GiB
server cgroup. The default workflow admitted 96 resident Cells and
the two-slot workflow admitted 48. Both live sandboxes had two CPUs,
4 GiB, zero swap and 1,024 PIDs each. Each successful run restored
eight redacted pages (3,236 bytes) and the same 300,206-byte ZIP.

A loopback counter measured RustFS traffic from repository creation
through restart and replay, including retries and background operations.
GET includes ranges. Batch deletes count requests. Bytes count HTTP
payloads in each direction. The parallel fixture adds a third job and
two long commands, so these totals cover different workloads.

| Fixture | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Default | 116.0 | 1,417 (42) | 22 | 235 | 781 | 91 | 6 | 1,597,416 | 2,100,345 |
| Parallel | 210.2 | 1,938 (43) | 28 | 293 | 1,115 | 153 | 9 | 1,985,951 | 2,298,015 |
| Parallel with worker loss | 271.6 | 2,930 (72) | 39 | 436 | 1,571 | 240 | 11 | 2,648,723 | 3,234,856 |
| Parallel with storage loss, failed | Incomplete | 1,891 (56) | 40 | 368 | 1,077 | 124 | 8 | 1,637,402 | 1,631,075 |
| Parallel with storage loss, repeat | 345.3 | 2,720 (72) | 42 | 445 | 1,515 | 221 | 11 | 2,670,076 | 3,290,612 |
| Default with late runner | 191.5 | 2,365 (52) | 28 | 302 | 931 | 98 | 6 | 1,790,517 | 2,553,041 |

The late-runner trial used separate processes on the same VM. The API
reported zero local sandbox slots and held the claim without starting
a container until the runner joined. Both jobs completed. This trial
did not restart the runner during execution.

The worker-loss trial stopped both original sandboxes before restart,
released their claims and observed exactly five starts. With
`--parallel --storage-partition`, the first trial fenced the node in
10.3 seconds and stopped both children. After 65.8 seconds offline,
the cancelled attempt replayed and both replacement commands started.
The next run's detail endpoint later returned HTTP 503
(`Cell(Unavailable)`) following a successful read that took 5.42 seconds.
The server log did not identify which Cell read failed.

The repeat passed with the same binary and assertions. The node fenced
in 8.9 seconds. After 65.6 seconds offline the next submission completed
and replayed. The storage counter recorded one HTTP 502. Requests that
could not reach the counter during disconnection are excluded. Across
68 five-second samples the VM's ten-second I/O pressure average peaked
at 26.26%. The first trial lacked corresponding samples. Keep the
post-recovery availability gate open.

With Cellar 0.2.4, the 6 GiB VM admitted 20 resident Cells. In a full
process trial with RustFS the server activated 24 distinct Cells. The
sandbox handed off during execution, the container exited with status
137 and the first job was cancelled. Memory shedding did not fire.
A catalog read alone visits 17 row partitions. The server now requires
room for the [catalog and execution Cells](../../../crates/crab-server/docs/limits.md#resource-and-lifecycle-limits)
and a full 1 GiB below the high watermark after the sandbox charge.
After resizing to 8 GiB, the server refused the missing runtime before
dispatch. Restoring the overlay registration allowed the signed run
to finish with 44 slots. The ZIP was 300,206 bytes.

The ARM64 debug binary and test catalog for `3883e9987df` passed the
process test with a 6,400 MiB server cgroup and 27 resident slots. A
second run in the same size cgroup with a process file limit of 342
passed with 25 slots. Both used the 8 GiB VM and a separate local
RustFS instance. The capacity command refused 4,096, 6,144 and 6,399 MiB
and a separate 300-descriptor trial. These limits apply to the server
process. The Docker daemon ran outside its cgroup. These results do
not establish survival under contention or cross-host recovery.

#### Run detail after storage recovery

The [read policy](../../../crates/crab-server/CELLAR.md#receipts-and-retries)
limits replay to the Repository lookup and ActionRun inspection. The
[native restart test](../../../crates/crab-server/src/cells/native_tests.rs)
discards the first reply from each owner after it succeeds. It checks
the admitted run, permit, queued job and eventual terminal receipt.
The [client tests](../../../crates/crab-server/src/cells/client_tests.rs)
cover a second failure, explicit overload, backoff, closed admission,
denied access, other status codes and ordinary reads.

Run `--parallel --storage-partition` as above. Check the process
summary for failed ingress replies during the whole trial and separately
from the first restart's readiness through final replay. A replay count
counts failed second calls. It does not count successful retries.
Keep raw process logs private.

Debug build `6cbe1f79e98` used the same four-CPU Linux ARM64 profile,
Cellar 0.2.4 and disposable signing keys. The first trial passed in
532.0 seconds with 66.1 seconds offline. Both original sandboxes
stopped before restart and both replacement commands overlapped.
All three jobs, eight redacted pages and the 300,206-byte ZIP replayed.
The first summary counted 23 unavailable Repository responses across
all stages. Separate post-restart counters were added for the later trials.

One bucket creation returned 503 before the server started. The local
test controller then waited for an authenticated bucket listing before
creation. On the next trial Docker started two containers 19 seconds
apart. Two persistent commands did not appear within the 60-second
window. The probe stopped before disconnecting storage. Ten-second
I/O pressure peaked at 38.1% during that window, with two ambiguous
node lease renewals. Both containers were removed. Keep concurrent
startup under pressure open.

The next trial passed in 423.4 seconds, with 66.0 seconds offline and
27 unavailable ingress replies in total. None occurred between the
first restart's readiness and final replay. Both completed trials had
five distinct starts, including the two interrupted jobs. Neither proves
the upstream cause of the earlier run-detail 503. Neither observed
unexpected outbound DNS, forwarded traffic or other outbound packets.

The same loopback counter recorded the following requests and payload
bytes. GET includes ranges. Storage 502s count responses at the counter,
separate from Cell ingress failures and public HTTP status codes.

| Trial | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received | Storage 502s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First outage | 3,335 (74) | 46 | 580 | 1,789 | 255 | 11 | 2,901,639 | 4,742,518 | 9 |
| Startup timeout | 948 (29) | 28 | 242 | 648 | 51 | 6 | 982,857 | 728,433 | 7 |
| Repeat outage | 2,875 (73) | 44 | 507 | 1,636 | 239 | 11 | 2,807,289 | 3,401,133 | 1 |

#### Concurrent startup under disk pressure

The [ActionRun alarm](../../../crates/crab-server/src/cells/application/action_recovery.rs)
advances the whole grant, bounded at two jobs. A fresh claim can reach
submission in one alarm. The [dispatcher](../../../crates/crab-server/src/cells/application/action_dispatch.rs)
reads back the committed lease and allocation before submitting. Each
job has its own open guard. Retirement still takes a separate turn.
The [native test](../../../crates/crab-server/src/cells/native_tests.rs)
checks both durable opening records after the first open attempts fail
without a provider.

On a disposable two-slot host, add `--startup-pressure` to
`--parallel --storage-partition`. Use the same scratch disk for
`TMPDIR` and the Cellar directory. The [writer](../../../crates/crab-server/tests/actions/qualify_pressure.py)
reuses 8 MiB, syncing 64 KiB at a time. It runs from dispatch through
confirmation of both HTTP claims on each attempt. Require completed
syncs and measurable Linux I/O stalls. The probe reports the time from
dispatch acknowledgement to observing both Docker execs across the same
two samples. An inspect call that returns after 60 seconds fails the
trial. Only the downstream workflow checks actual shell overlap.

Check Docker create and start events as well as final inventory. Each
created sandbox must have one start, in any order across siblings. A
startup timeout reports cumulative counts for the trial, including
children that never started. The report omits IDs and command arguments.

Debug build `31234463631` used the four-CPU ARM64 VM, Cellar 0.2.4,
gVisor and disposable signing keys. Each trial used a fresh local
RustFS bucket. The two startup columns show elapsed seconds and the
fraction of the writer interval with at least one task stalled on I/O.

| Fault | Initial pair | Replacement pair | Outcome |
| --- | --- | --- | --- |
| Storage offline 65.5 s, writer off | 13.42 s | 12.42 s | Passed in 376.8 s |
| Storage offline 65.7 s | 15.74 s, 19.7% | 8.51 s, 17.2% | Passed in 357.8 s |
| Worker killed | 22.33 s, 28.8% | Timed out, 55.8% | Failed before replacement commands |
| Worker killed again | 25.34 s, 38.0% | 14.20 s, 33.3% | Passed in 383.3 s |

Both original sandboxes stopped before every restart. The three
completed fault trials had five distinct starts, a cancelled first
attempt, a successful three-job replacement and exact replay of eight
redacted pages and the 300,206-byte ZIP. The storage trials counted
22 and 23 unavailable Repository replies respectively. Neither recorded
a failed ingress reply after restart. The completed worker trial recorded
none. The VM recorded no unexpected outbound DNS, other outbound or
forwarded packets.

On the failed trial Docker recorded two replacement creates in the same
second and no starts. Both were destroyed. The server recorded five
ambiguous node renewals, one rejected renewal and two cancelled network
startups requiring cleanup. No containers or volumes remained after
shutdown. The history check added after this failure identified both
unmatched creates and verified all five starts on the repeat. Keep
sustained pressure and ambiguous creation open. These measurements do
not isolate a cause or establish a safe operating threshold.

Two additional `--parallel --startup-pressure --cold-replay` trials
restored all three jobs, eight pages and the ZIP from object storage
after clean shutdown. Each had three matched creates and starts.
The first observed the pair in 35.52 seconds at 40.0% I/O stall time.
The application passed in 280.9 seconds but the firewall check failed.
One dropped 317-byte outbound packet matched the independent DHCP
counter (UDP 68 to 67). A fresh VM with the unchanged rules observed
the pair in 8.15 seconds at 33.3% and passed in 220.7 seconds, with
zero unexpected packets. Keep long-lived VM network evidence open.

The loopback counter recorded the following totals. GET includes ranges.
Sent and received are payload bytes. The last column counts storage
responses with status 502 or 503.

| Trial | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received | 502 / 503 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Outage, writer off | 2,675 (68) | 48 | 481 | 1,477 | 190 | 11 | 2,492,423 | 3,220,308 | 1 / 0 |
| Outage, writer on | 2,668 (74) | 39 | 448 | 1,408 | 198 | 11 | 2,474,228 | 3,235,173 | 0 / 0 |
| Worker timeout | 1,722 (49) | 46 | 375 | 1,032 | 102 | 8 | 1,549,917 | 1,527,868 | 5 / 0 |
| Worker repeat | 2,918 (72) | 40 | 485 | 1,560 | 205 | 11 | 2,619,976 | 3,348,263 | 2 / 1 |
| Cold replay | 2,166 (47) | 27 | 358 | 1,131 | 139 | 7 | 1,951,626 | 3,327,084 | 3 / 2 |
| Cold repeat | 2,216 (43) | 29 | 356 | 1,128 | 139 | 7 | 1,952,322 | 3,363,877 | 0 / 0 |

#### Private runner qualification

Append one option below to the [signed process trial](#signed-media-through-process-restart)
on a disposable Linux VM. Use a fresh bucket per trial. The harness
requires `unshare`, `mount` and permission to make a private mount
namespace. It hides the Docker socket from the API and leaves the
public port occupied while starting the private runner. Both peers use
the same signed approval and separate local directories.

| Option | Required observation | Linux ARM64, Cellar 0.2.4, `981ae4f886a` |
| --- | --- | --- |
| `--split late` | Keep one claim for eight seconds with no runner or starts. Start the runner and finish both jobs. | Passed twice in 95.0 and 92.3 seconds |
| `--split cancel` | Cancel a running job over HTTP, prove cleanup, then admit a new dispatch. | Passed in 102.4 seconds |
| `--split restart` | Kill the runner during the first job. Keep the API up, wait for lease expiry, restart the runner and require cancellation, cleanup and another dispatch. | Failed the 120-second terminal check |

The successful trials replayed the same 300,206-byte ZIP and six log
pages after restart. The API reported 75 resident slots at 6,400 MiB.
The combined profile reported 27 and passed in 95.2 seconds. These
trials used test-signed media on one VM.

After runner loss the guard stopped the original workload. The API
acquired the child at epoch 2 and retained its record in `deleting`
without an Engine. A missing container cannot prove retirement. Keep
split deployment closed until a qualified Cellar release routes recovery
to eligible peers and the restart trial passes without replaying a start.

#### Independent API and runner VMs

Run the [signed process trial](#signed-media-through-process-restart)
from the runner with `--api-host qual-api` and one of the split modes.
Use two trusted, disposable Linux hosts with Python 3.11 or newer.

1. Stage the same server binary, [controller helper](../../../crates/crab-server/tests/actions/qualify_api.py),
   `catalog.json` and `catalog.sig` at matching absolute paths. Create
   private scratch parents at the same path on separate disks. Keep the
   engine, images and action archives on the runner only.
2. Configure the runner's `qual-api` SSH alias with a pinned host key and
   a dedicated test identity. Use a private route with loopback-only
   forwarding in both directions and no agent forwarding. For the
   [offline rules](#measure-offline-installation-and-execution), tunnel
   the API's SSH port to runner loopback before starting the probe.
3. Use a fresh bucket per test. Run `--split cancel`, then
   `--split late --rerun --cold-replay`, then `--split restart`.
4. With two slots on the runner, run `--api-host qual-api --split partition --parallel`.
   Allow two SSH connections to the same pinned helper. Check both
   hosts before destroying them and their test buckets.

The runner host creates the repository and signs the plan. The API
handles Git HTTP, dispatch, cancellation and replay. The helper checks
the boot IDs differ, the binary hashes match and the API lacks a Docker
socket. It receives disposable storage credentials and the peer identity
over SSH. Only enrolled launches receive the executor key and approval.
The CA and issuer private keys stay on the runner. Cold replay rotates
both peers' local Cellar directories after clean shutdown.

The partition trial starts both 80-second commands from
[parallel.yml](../../../crates/crab-server/tests/actions/parallel.yml).
It checks both commands wrote their start markers and suspends only
the SSH process carrying the two private peer routes for 70 seconds.
HTTP, storage and both servers stay up. No firewall changes are needed
to interrupt the link.

Require HTTP 202 during the interruption and both containers stopped
within 65 seconds of the cut, including five seconds for signaling and
observation after the maximum lease. On restoration, require cancellation,
empty claims, no artifact and no remaining container. Replay the original
submission and run a fresh workflow through both slots. After restart,
verify the ZIP and all eight log pages. Count exactly five distinct
container starts, including the two interrupted jobs.

On 2026-12-21 two Linux ARM64 VMs on one Mac ran the same binary
at `1d39c32172c` with Cellar 0.2.4, test-signed media, separate
6,400 MiB service cgroups and local RustFS. Only the runner had gVisor
and the images. The API had no Docker socket. Both peers published
serving leases. The successful runs held the initial claim for eight
seconds before runner startup and recorded no Cell ingress failures.

- HTTP cancellation stopped the first job without publishing an artifact.
  The next dispatch completed both jobs. After restart the API returned
  the same 300,206-byte ZIP and eight log pages.
- The cold rerun checked out the admitted commit after a force-push to
  an unrelated root. Two cold restarts preserved both 300,208-byte ZIPs
  and 16 log pages across four starts.
- **Runner loss failed.** The harness killed the runner during the
  first job. The sandbox stopped within one second. The replacement
  runner passed readiness at 52.9 seconds, but the API still reported
  one claim at the 120-second terminal deadline. Read-only snapshots of
  the API's epoch 2 sandbox database showed `ready`, then `deleting`.
  The record remained in `deleting` after shutdown. No container
  or observed job cgroup remained. [Cellar #442](https://github.com/crabbuild/cellar/pull/442)
  landed after v0.2.6.

The [Cellar v0.3.0 tag](https://github.com/crabbuild/cellar/blob/v0.3.0/.github/releases/v0.3.0.md)
includes placement recovery, slow fleet refresh, lost sandbox and peer key
create replies, and SQLite shutdown fixes. The [published pair trial](#private-peer-interruption-and-recovery)
repeats the independent VM test. Also inject a delayed fleet refresh
and require terminal cancellation, proof of deletion, zero held claims
and a successful subsequent dispatch.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Cancel | 99.6 | 2,379 (60) | 33 | 297 | 994 | 114 | 9 | 2,024,914 | 2,591,171 |
| Cold rerun | 147.4 | 3,910 (97) | 37 | 452 | 1,360 | 162 | 10 | 3,053,540 | 6,159,874 |
| Cancel repeat | 100.7 | 2,400 (60) | 33 | 300 | 993 | 114 | 9 | 2,020,962 | 2,589,646 |
| Runner loss, failed | 175.3 | 2,121 (43) | 22 | 277 | 673 | 65 | 4 | 974,179 | 1,217,167 |
The metered RustFS tunnel includes app requests, retries and background
work from repository creation. GET includes ranges. Byte counts exclude
headers, bucket setup and media staging. The earlier single-VM split
trials used 3,814 requests for cancellation and 6,027 for cold replay.
Here the corresponding totals were 3,826 and 3,849 for cancellation
and 5,931 for cold replay. Three harness failures before these checks
completed cost another 2,292 requests in total. Two stopped at setup.
One assumed that an intermediate `cancelling` response had job details.

Each observed job used runsc with two CPUs, 4 GiB of memory, no swap,
1,024 PIDs, UID/GID 65534, no capabilities and an internal network.
The successful runs left no job containers or observed job cgroups.
DNS, other output and forwarding counters stayed at zero on both VMs.
The firewall counted blocked clock traffic separately. The trials
share hardware and storage. They cannot qualify physical host failure
or production signing.

#### Private peer interruption and recovery

On 2026-12-21 two Linux ARM64 VMs on one Mac shared local RustFS.
The runner used four CPUs, 14 GiB of RAM and an 11,520 MiB service
limit. The API used two CPUs, 8 GiB and a 6,400 MiB limit. Only the
runner had an engine. Both used test keys and blocked outbound traffic.

With Cellar 0.2.4 at Crab `baa356e2b78`, cancellation returned HTTP 202
one second after the cut. Both sandboxes stopped after 39.3 seconds.
The API released both claims 21.2 seconds after reconnection. The next
three jobs passed. A clean restart restored the 300,206-byte ZIP and
eight log pages. Five distinct starts left no containers or observed
job cgroups. The combined log recorded two Cell ingress failures. The meter saw
five 502 and nine 503 responses during concurrent builds. An earlier
bucket creation failed before any workflow ran.

With both published Cellar 0.3.0 crates at Crab `b0e92cfa946`,
killing the runner stopped the job within 0.3 seconds of observing
its command. The replacement became ready at 108.3 seconds. The
controller returned terminal cancellation without an artifact or claim
30.9 seconds later. The next two jobs passed and restart returned the
300,206-byte ZIP and nine log pages. All three containers used runsc
and the required resource limits. No job cgroup or container remained.
The combined log recorded no Cell ingress failures. The API firewall
dropped one unidentified 317-byte outbound packet. Exclude this run
from zero-attempt network evidence.

In the 0.3.0 partition trial, the API accepted cancellation within
0.2 seconds of the cut. Both jobs stopped after 38.3 seconds. The
claims cleared 16.9 seconds after reconnection. All three fresh jobs
passed, both initial steps overlapped for more than a minute and restart
restored the 300,206-byte ZIP and eight log pages. Five starts left no
containers or observed job cgroups. The combined log reported three
Cell ingress failures. The runner firewall dropped one unidentified
317-byte outbound packet. Neither trial recorded DNS or forwarded
traffic outside the separate clock counters.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0.2.4 partition | 520.0 | 5,923 (60) | 34 | 606 | 1,903 | 215 | 11 | 3,017,474 | 4,142,928 |
| 0.3.0 runner loss | 258.4 | 3,650 (66) | 33 | 413 | 1,226 | 142 | 9 | 2,117,009 | 4,047,919 |
| 0.3.0 partition | 465.0 | 4,796 (62) | 33 | 548 | 1,581 | 195 | 11 | 2,587,534 | 4,748,424 |

The partition trials cost 8,692 requests on 0.2.4 and 7,164 on 0.3.0.
Counts use the same meter as the independent VM tests. Wall time and
storage errors differed, so this is not a throughput comparison. The cut
isolates peer traffic while both hosts and storage remain available.
Test a separate storage outage and independent physical hosts before
production rollout.

#### Retained checkout across process restart

Linux ARM64 debug build `e54148d9e26` used Cellar 0.2.4 and offline
test-signed media. The API and private runner ran as separate processes on
one four-CPU, 14 GiB VM with a 12 GiB trial limit. The combined cold trial
replaced the local Cellar directory after each clean shutdown, before the
rerun and before final replay. The Docker host stayed the same. Each rerun
trial restored 16 log pages (6,482 bytes stored) and two 300,208-byte
ZIPs. No extra sandbox started on replay.

An earlier trial with a fast-forward passed HTTP replay in 154.4 seconds
but failed the independent storage check. Git printed a pack ID, giving
513 redacted lines per attempt. The repeat checked the checkout line
separately from 512 private lines and the approved attempt marker. Neither private text
nor the pack ID appeared in the returned lines.

Each row covers a fresh RustFS bucket from repository creation through
restart and replay, including retries and background work. GET includes
ranges. Sent and received count payload bytes. The rerun scenarios add
checkout, a ruleset change, a second push, another restart and two more
jobs to the single-attempt control. The two-slot trial uses
`--parallel --cold-replay` with one attempt and three jobs. The dependent job
verified an overlap longer than the 60-second lease.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Split late | 90.8 | 2,059 (50) | 22 | 251 | 801 | 88 | 6 | 1,683,236 | 2,366,052 |
| Split cancel then dispatch | 95.4 | 2,394 (60) | 34 | 297 | 997 | 113 | 9 | 2,012,104 | 2,608,010 |
| Split rerun, network check failed | 167.6 | 3,690 (97) | 34 | 367 | 1,331 | 157 | 9 | 3,034,011 | 4,487,358 |
| Split rerun repeat | 143.8 | 3,593 (97) | 37 | 370 | 1,317 | 158 | 10 | 3,036,029 | 4,460,453 |
| Combined cold rerun | 126.9 | 2,642 (82) | 34 | 389 | 1,240 | 153 | 10 | 2,849,553 | 5,430,111 |
| Two slots with cold replay | 163.8 | 2,125 (43) | 22 | 306 | 1,007 | 137 | 7 | 1,866,514 | 3,235,507 |

All 20 observed sandboxes used `runsc`, UID and GID 65534, two CPUs,
4 GiB, zero swap, 1,024 PIDs and an internal network. No containers or
observed job cgroups remained. Each deployment retained its two host
bridges. The guest counted no forwarding, clock sync packets or DNS
outside the clock service. Other packet counters increased as follows.

| Trial | SSH replies | Clock DNS | IPv4 membership | IPv6 control | Other drops |
| --- | ---: | ---: | ---: | ---: | ---: |
| Split late | 4,111 | 32 | 4 | 25 | 0 |
| Split cancel then dispatch | 4,884 | 32 | 4 | 31 | 0 |
| Split rerun | 7,401 | 60 | 4 | 43 | 1 |
| Split rerun repeat | 7,046 | 50 | 4 | 42 | 0 |
| Combined cold rerun | 6,089 | 50 | 4 | 41 | 0 |
| Two slots with cold replay | 4,884 | 42 | 4 | 34 | 0 |

The first split rerun with branch replacement passed workflow replay
but failed the [offline traffic check](#measure-offline-installation-and-execution).
The firewall blocked a 312-byte outbound packet near the VM's first DHCP
renewal deadline. The repeat kept the same firewall rules and recorded
zero unexpected drops.

An immediate renewal request on the idle VM produced no packet. At the
next retry, after the server and jobs had stopped, a separate counter
observed one 312-byte UDP packet from port 68 to port 67 on `eth0`.
The original drop counter advanced from one packet to two and from 312
bytes to 624. This reproduces the packet size. The first packet's sender
remains unknown. Cross-host recovery and production distribution remain open.

#### Artifact expiry after restart

Use the [signed process trial](#signed-media-through-process-restart)
on a disposable Linux VM with a dedicated loopback RustFS instance and
curl with `--aws-sigv4`. Add `--rerun --cold-replay --wait-for-expiry`.
This takes two days on a normal clock. The script never sets the clock.

1. Verify both ZIPs with exact storage HEAD requests. Stop the server,
   remove the test executor configuration and signing keys, then wait
   for the first deadline.
2. Recover into an empty local Cellar directory. The old attempt must
   omit its artifact and reject its download with 404. The other ZIP and
   all log pages must match. Allow 120 seconds for physical deletion.
3. Repeat at the second deadline. Require both objects to be gone, both
   job histories and logs intact, and no new sandbox starts.

Keep the original bucket and peer address throughout. For accelerated
trials, use an isolated clock shared by the disposable VM and its store.
Advance only after the script prints `Awaiting artifact expiry` with the
attempt and deadline in Unix milliseconds. Never adjust a shared host.
The peer certificate covers four days. The short job approval expires
before either restart.

The [output worker](../../../crates/crab-server/src/cells/action_output.rs)
issues one storage operation per exact key. A provider can retry within
that operation. The [ActionRun alarm](../../../crates/crab-server/src/cells/application/action_recovery.rs)
waits up to ten seconds per acknowledgment and schedules another wake
in 60 seconds or sooner if other work is due. A missing reply can repeat
a deletion. The worker accepts an absent key and releases any storage
reservation before acknowledging the target.

To exercise recovery, put a recording proxy in front of the disposable
store. Track the exact two ZIP keys from successful PUTs. Match the key
inside a multi-object delete request as well as single-key DELETEs. Never
inject a fault into a mixed batch.

- For an outage, return HTTP 503 for the first ZIP's deletes for 18 seconds.
  Check that the download is already hidden while the object still exists.
  Require a later successful delete before the second deadline.
- For a lost reply, forward the first delete, verify store success and
  return 503 instead. Keep refusing retries until the second shutdown.
  Verify the object is absent before restart and require a new delete of
  that same key afterward. Both cases must preserve the second ZIP until
  its deadline.

The initial test on Linux ARM64 with Cellar 0.2.4, RustFS 1.0.3 and
test-signed media at `f6cee33d92c` missed the fault because the proxy
watched only DELETE. After matching batch POSTs, an 18-second outage
produced 43 failed requests. The first ZIP was deleted after 19 seconds,
past the acknowledgment window. The next restart deleted it again.
Removing the extra storage retry loop at `784d5a815f2` reduced failures
to 11 in the repeat. The next alarm deleted the ZIP after 60 seconds.
Total traffic increased during the longer wait, including 21 more HEAD
requests from the examiner.

With a lost acknowledgment, RustFS committed the first delete. A HEAD
returned 404 before shutdown. After cold recovery Crab repeated the same
key and also deleted the second ZIP. Each of the three final trials
recovered 16 log pages and both job histories. The four jobs per trial
used the [same sandbox limits](#retained-checkout-across-process-restart).
No job container or observed cgroup remained.

Each row includes repository setup, branch replacement, two attempts,
all restarts, polling and direct ZIP probes through a loopback proxy.
GET includes ranges. Batch deletes count HTTP requests including 503s.
Bytes are request and response bodies. Bucket setup is excluded. The
two deadlines used an accelerated guest clock.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial, missed fault | 130.8 | 3,073 (116) | 42 | 505 | 1,398 | 179 | 12 | 3,298,876 | 6,793,745 |
| Outage before fix | 148.6 | 3,129 (119) | 57 | 522 | 1,421 | 180 | 56 | 3,326,072 | 6,850,293 |
| Outage after fix | 191.1 | 3,214 (119) | 78 | 554 | 1,468 | 188 | 23 | 3,387,190 | 6,955,012 |
| Lost reply | 133.0 | 3,075 (114) | 42 | 508 | 1,403 | 180 | 23 | 3,301,568 | 6,788,210 |
| Control | 148.9 | 3,114 (114) | 42 | 514 | 1,451 | 184 | 12 | 3,336,557 | 6,842,076 |

Each earlier run recorded one blocked DNS packet. A RustFS-only startup
reproduced it. Using file-only hostname resolution for RustFS alone,
the final three runs recorded zero unexpected DNS, forwarding or other
drops. The first repository creation on **each** fresh VM still timed
out on the initial conditional PUT after a GET miss. Neither failure
started a job. The rows above use new buckets after those failures.
Cold fleet bootstrap remains a separate release gate.

#### Nested checkout and cold restart

The [rerun fixture](../../../crates/crab-server/tests/actions/artifact-rerun.yml)
at `ed3274d7a96` used the same Linux ARM64 profile, Cellar 0.2.4,
RustFS 1.0.3 and test-signed media. Both attempts checked out the
original commit in `project/src`. The shell started there, a later
step resolved `hashFiles` from the workspace root and a dependent job
opened the restored files in `out`.

For split trials add `--split late` to the expiry command. The API
held the first claim without access to Docker. After branch replacement
both roles restarted from empty local Cellar directories on the same
VM. Only the API started for completed-run replay and expiry. Removing
the executor configuration and keys before the first deadline left
collection to the server. Each trial restored both 300,208-byte ZIPs
and 16 log pages with exactly four gVisor starts.

These measurements use the [same accounting and accelerated guest clock](#artifact-expiry-after-restart).
Seconds end at the last job and replay check, before observer shutdown.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Split | 160.0 | 4,409 (131) | 45 | 558 | 1,537 | 192 | 12 | 3,456,298 | 7,522,309 |
| Split, 18-second outage | 218.4 | 4,672 (136) | 81 | 626 | 1,647 | 200 | 23 | 3,609,792 | 7,813,401 |
| Combined, lost reply | 136.2 | 3,076 (116) | 42 | 513 | 1,402 | 180 | 23 | 3,275,172 | 6,772,534 |

Each fault produced 11 HTTP 503 responses. In the combined trial
the first ZIP was already absent before the second restart. The server
retried that key and collected the second ZIP independently. During
the split trial the API hid the expired ZIP while 30 direct HEAD probes
still found it. The next alarm removed it 60 seconds after the first
failure. The outage trial used 496 more requests than the split control,
including the probes and another minute of background work.

No unexpected DNS, forwarding or other drops were recorded. No job
containers or observed cgroups remained. Clean shutdown leaves
[recovery after runner loss](#private-runner-qualification) open.

#### Shell command files and setup-node

The [artifact fixture](../../../crates/crab-server/tests/actions/artifact-context.yml)
installs a tool under `$HOME/.local/bin`, adds that directory through
`GITHUB_PATH` and writes multiline environment and output values. After a
tolerated upload failure and `actions/setup-node@v4`, a later shell step
checks both values, verifies the selected Node version and runs the tool
to create the uploaded note. The downstream job verifies the note and
checks that the environment and search paths were isolated.

On 2026-12-21 a Linux ARM64 VM used server `6ce1cccbbf8`, Cellar 0.2.4,
test-signed media, two CPUs, 8 GiB of RAM and a 6,400 MiB service limit.
The [collector tests](../../../crates/crab-server/tests/actions/workspace.test.cjs)
passed all 40 cases on Linux and macOS with Node 22.24.0. The offline
gVisor trial resolved Node before the shell-added path. Each successful
dispatch replayed nine sealed log pages and the same 300,206-byte ZIP.

Use `--cold-replay` to restore from an empty local Cellar directory.
In a fresh bucket repeat with `--split cancel` instead. The API held the
claim while the runner was offline. Cancellation released it at 49.1
seconds. A fresh dispatch completed both jobs. The observer verified
three sandbox starts including the cancelled job, two serving leases
and cleanup of the containers and job cgroups. Both processes ran on
one VM. These checks do not cover unexpected loss of the runner.

The meter counts the full RustFS trial including retries and polling.
GET includes ranges. Bytes exclude headers, bucket creation and media
installation. The command files are sandbox-local. The added step
publishes one more log page and uses the existing step delivery path.

| Test | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined, cold restart | 106.2 | 1,618 (43) | 22 | 266 | 780 | 84 | 6 | 1,568,150 | 2,850,874 |
| Split cancellation | 116.3 | 2,622 (60) | 30 | 312 | 1,052 | 121 | 9 | 2,117,230 | 2,690,742 |
| Previous fixture, cold restart | 76.9 | 1,530 (43) | 22 | 255 | 736 | 81 | 6 | 1,537,088 | 2,806,383 |

For comparison, the same server and VM ran the previous workflow and
probe at `0b4bac76319` against a fresh bucket. That trial restored
eight pages. The expanded cold trial used 2,776 requests versus 2,630.
It sent 31,062 more bytes and received 44,491 more. The first resident
capacity report took 39.3 versus 22.7 seconds, before any step ran.
The difference includes timing variation. The earlier single-VM
split cancellation trial used 3,814 requests versus 4,146 here.

Across installation, collector tests and all three trials, the
[offline firewall](#measure-offline-installation-and-execution)
recorded zero DNS, other outbound and forwarded packets outside the
separate clock and network control counters. No Cell ingress failures
were reported. These measurements use test keys and local RustFS.

#### Commit and workspace across attempts

The [rerun fixture](../../../crates/crab-server/tests/actions/artifact-rerun.yml)
at `1d39c32172c` checks the admitted commit against `git rev-parse HEAD`,
`github.sha` and `GITHUB_SHA` before and after replacing the branch.
Both attempts resolve `github.workspace` in an environment value, a
step directory, a job default and an upload path. The second job checks
its own job ID and restored files. The [planner](../../../crates/crab-server/src/actions/plan/runtime.rs)
adds a fixed list of job defaults to the first instruction, even if
the first step is skipped. This adds no storage lookup.

On 2026-12-21 two fresh Linux ARM64 VMs on one Mac used Cellar 0.2.4,
a 6,400 MiB service cgroup, local RustFS and test-signed media. Run the
[signed process trial](#signed-media-through-process-restart) with
`--rerun --cold-replay`. For separate processes add `--split late`.
Local Cellar directories started empty before the rerun and final
replay. Each trial verified four gVisor starts, both 300,208-byte ZIPs,
16 log pages and removal of every observed container and job cgroup.

| Trial | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Split | 150.0 | 3,999 (99) | 37 | 454 | 1,365 | 162 | 10 | 3,018,184 | 6,162,166 |
| Combined | 134.5 | 2,648 (81) | 37 | 401 | 1,251 | 155 | 10 | 2,861,272 | 5,455,918 |

Counts cover the RustFS tunnel from repository creation through replay,
including retries and background work. GET includes ranges. Bytes
exclude headers, bucket setup and transfers of test media.

The split VM installed gVisor helpers before isolation. The combined VM
started with Docker, Git, Python and OpenSSL. On a disposable VM only,
apply the [offline rules](#measure-offline-installation-and-execution)
before registering gVisor. Install the verified runtime, shim and matching `gvisor-bin/` together.
For `release-20261207.4`, register the runtime with downloads disabled.

```sh
sudo runsc install --download-sidecars=NEVER --require-sidecars=ALWAYS \
  -- --overlay2=root:self,size=134217728
sudo systemctl restart docker
```

The combined trial verified the installer signature, unpacked `media.tar`
and installed both images under the firewall. The image and manifest
digests matched the independent receipt. The DNS, other output and
forwarded counters stayed at zero. Clock service traffic was blocked
and counted separately. The split row covers execution only.

| Guest phase | SSH replies | Clock DNS | Clock sync | IPv4 membership | IPv6 control |
| --- | ---: | ---: | ---: | ---: | ---: |
| Split | 7,768 | 160 | 0 | 4 | 43 |
| Install | 75,835 | 20 | 0 | 0 | 1 |
| Stage binary and fixtures | 103,080 | 20 | 0 | 0 | 1 |
| Combined | 6,255 | 120 | 0 | 4 | 43 |

Provisioning the base VM, production signing, public distribution and
independent physical hosts remain outside these trials.

#### Runtime outage and worker loss

Use the same process test on a dedicated disposable VM. The runtime
trials require an operator with control of that VM's Docker daemon.
Keep the server, daemon and object store running during a runtime
trial. Changing the runtime registration affects every job on the VM.

1. Add one fault option from the table to the command above.
2. For a runtime trial, wait for `Withdraw runsc`. Remove only the
   `runsc` registration and reload Docker. The probe reads the daemon
   configuration and dispatches only after the registration disappears.
3. On `Restore runsc`, restore the approved registration and reload within
   30 seconds. Always restore it after an interrupted trial.
4. Expect the same ZIP and replay proof. The probe checks Docker start
   events on the dedicated daemon to catch duplicate launches that a
   final container count would miss.

| Option | Required observation |
| --- | --- |
| `--runtime-outage recover` | One claim stays queued across dispatch alarms. Restoration lets the same attempt complete. |
| `--runtime-outage cancel` | HTTP cancellation releases the claim during the outage. A fresh submission uses the slot after restoration. |
| `--runtime-outage expire` | The server does not renew the original 60-second lease. The job fails shortly before it ends, and its log says that there was no capacity. A fresh submission succeeds. |
| `--worker-loss` | The probe kills its own serving process during a persistent sandbox command. Its guard stops the child before restart. Replay returns the same interrupted run and a new submission completes. |

A job that loses its sandbox ends in one of two ways. A server that is
back before the lease of the job ends fails it. Otherwise the lease ends
first and the job is cancelled. In both cases the last line of the job's
log gives the reason. The probe accepts both and prints it. Results from
before 2026-12-23 show only cancelled runs.

The host uses three local Docker reads per start attempt for daemon
capacity and the two signed image IDs. These add no object-store requests
and no idle polling. A lost response after provider entry remains
ambiguous. Keep the reservation until the exact generation retires.

On 2026-12-20, withdrawing `runsc` after enrollment reproduced a stuck
launch on `3883e9987df`. Docker returned HTTP 400. Restoring the
registration during the lease left the original claim pending through
the six-minute deadline and 11 retirement retries. Docker recorded no
sandbox starts. The host could not prove that the create had no effect.

The same ARM64 VM ran `96b45d810a4` with a 6,400 MiB server cgroup,
27 resident slots, Cellar 0.2.4, gVisor release-20261207.4 and a local
RustFS instance. These are elapsed times from process test startup to
verified restart replay. Each outage produced two starts and two
removals across the successful jobs. None reached a failed provider
create. Expiry held the slot through 20 refusals without renewal.

| Trial | Pre-start refusals | Replay verified |
| --- | ---: | ---: |
| Restore during lease | 3 | 85.6 s |
| Cancel while unavailable | 3 | 91.3 s |
| Leave unavailable through expiry | 20 | 141.2 s |

The uninterrupted control took 78.2 seconds. The worker-loss trial
verified that the original container had stopped before restarting the
server. The replacement returned the original submission, observed the
cancelled run without artifacts and released its claim. The fresh run
completed and replayed the 300,206-byte ZIP at 143.3 seconds. Docker
recorded three distinct starts and three removals including the
interrupted job. This tests a surviving local guard.

#### Power loss and storage isolation

Use the [signed process test](#signed-media-through-process-restart)
with Python 3.11 or newer. Keep RustFS outside the disposable VM.
Give the VM a dedicated loopback tunnel to that store. Use a separate
connection for control. Each trial needs a fresh bucket. Check bucket
availability from outside the VM throughout the fault.

**Power loss can corrupt the guest disk.** Use an isolated VM with
disposable data and a private, persistent `TMPDIR`. Keep the VM clock
synchronized and the original Docker and server data disks attached.

1. Add `--host-loss`. Wait for `Power off disposable host TRIAL`.
   The probe records the live sandbox IDs and their submission. For
   two concurrent jobs, add `--parallel` on both boots and copy
   `parallel.yml` beside the probe if running without a checkout.
2. Within 15 seconds, cut power to that VM without a guest shutdown.
   Leave it off for at least 65 seconds. Boot it with the original disks.
3. Restore the storage tunnel and qualified runtime registration.
   Leave the exited sandbox and networks untouched. Before the 15-minute
   test approval expires, repeat the command with `--resume-host TRIAL`
   in place of `--host-loss`. Use the printed directory name.
4. Expect a different Linux boot ID and no running containers. The
   binary, catalog receipt, configuration, Docker daemon ID and Cellar
   bridges must be unchanged. Docker may recreate its default bridge.
   The probe checks the start history separately on each boot.

For **storage isolation**, leave the VM and daemon running.

1. Add `--storage-partition`. On `Disconnect storage`, close only the
   storage tunnel, including existing connections, within ten seconds.
2. Keep it down until `Restore storage`, then restore it within 30 seconds.
   Isolation lasts at least 65 seconds to exceed the job lease.
3. Expect no successful cancellation response during isolation. The probe
   requires the node lease watchdog event, server exit 75 and a stopped
   sandbox before recovery.

Repeat with `--storage-partition --supervise` and Linux `ps` installed.
Keep the same tunnel procedure. The probe starts the standalone
[supervisor](../../../crates/crab-server/deploy/operations.md#recover-a-standalone-unix-server-after-lease-fencing) before
dispatch. It checks that the serving child exits, samples the parent for
premature replacement during isolation and requires a different serving
PID under that same parent after reconnect. The probe never starts a
replacement itself during this recovery.

In all trials, expect the original submission to replay as the same
run, now ended without artifacts or a claim. A new run must launch
two jobs (three with `--parallel`) and replay the same ZIP after restart.
Destroy the VM and bucket after inspection. The reboot trial retains
private state even on success.

On 2026-12-20 the ARM64 debug server for `96b45d810a4` ran on a
2-CPU, 8 GiB VM with a 6,400 MiB server cgroup and 27 resident slots.
RustFS ran outside the VM. Timings include enrollment, interruption,
recovery, two new jobs and replay of the 300,206-byte ZIP.

| Fault | Observed recovery | Elapsed |
| --- | --- | ---: |
| VM power cut | Exited sandbox retired after boot. Original Cellar bridge IDs preserved. | 167.7 s, 170.2 s |
| Storage tunnel closed | Server fenced after 8.5 s and 8.9 s. Tunnel down for over 65 s each time. | 144.4 s, 142.2 s |

The first reboot attempt stopped at the inventory check because Docker
changed the default bridge ID. The probe now identifies that bridge by
name and requires unchanged IDs for all other networks. The storage
trial exercises a refused connection. For late lease writes, use the
[renewal trial](#delayed-renewal-and-lost-confirmation). The extra
storage and Docker probes run only during qualification.

A later reboot with the daemon identity check exceeded the controller's
180-second boot deadline during a guest package refresh. RustFS restarted
with the original bucket data and fresh test credentials. The interrupted
trial passed 61 seconds after reconnection. This excludes boot time.

On 2026-12-21, the ARM64 debug server for `ff519196a75` ran with
test-signed media on a 4-CPU, 14 GiB VM. With `--parallel --supervise`,
the node fenced after 8.9 s. Both sandboxes stopped. After 65.5 s offline,
the same supervisor served HTTP through a new child 11.2 s after the
restore prompt. The interrupted run replayed as cancelled. Three fresh
jobs completed and the 300,206-byte ZIP replayed after a clean restart.
The probe counted 27 Cell ingress failures over the full trial and zero
from recovery reads through replay. Docker retained only the two expected
Cellar bridges beyond its initial inventory.

The single-slot manual restart fenced after 10.1 s and exited with
status 75. After 65.6 s of isolation the probe recovered the claim,
completed both new jobs and verified the same ZIP after restart. It
counted 26 ingress failures overall and zero after restart. Neither
trial simulates delayed writes or loss of the entire Docker host.

#### Delayed renewal and lost confirmation

Run the [signed process test](#signed-media-through-process-restart)
with `--renewal-faults --parallel`, Linux `ps` and a fresh RustFS bucket.
Keep the loopback tunnel open throughout. On a host without a checkout,
include [qualify_renewal.py](../../../crates/crab-server/tests/actions/qualify_renewal.py)
and [parallel.yml](../../../crates/crab-server/tests/actions/parallel.yml)
beside the probe. Use disposable credentials. The local proxy holds a
signed request in memory until takeover.

1. After both commands start, the proxy delays a conditional node lease
   PUT and drops retries from that generation. Reads and unrelated
   writes continue. Expect the watchdog to fence the process and both
   sandboxes to stop.
2. The standalone supervisor starts another child. The proxy requires a
   different generation to acquire the same lease object with the same
   `If-Match` value. It then delivers the original request. Only HTTP 412
   proves that RustFS refused the old renewal.
3. The interrupted submission must replay as ended. During the next
   run the proxy drops one successful lease PUT response. Require a GET
   of the exact committed bytes, followed by a successful renewal using
   that version's ETag in the same generation. The child PID must stay
   unchanged. Verify completed jobs, logs, artifact replay and cleanup.

Add `--recovery-pressure` to keep the [bounded scratch writer](../../../crates/crab-server/tests/actions/qualify_pressure.py)
active from the first service start through the replacement's shutdown.
The clean replay runs after the writer stops. This option also supports
`--worker-loss` and `--storage-partition`. Choose `--startup-pressure`
instead for separate measurements ending at each pair of running jobs.

On 2026-12-21 the ARM64 debug server at `ff519196a75` used Cellar 0.3.0,
test-signed media, runsc and a 4-CPU, 14 GiB VM. RustFS ran outside
the VM. In each trial, both original sandboxes stopped. RustFS rejected
the stale renewal and the replacement recovered its lost reply. Three
new jobs completed. The 300,206-byte ZIP replayed after restart. No
containers, job cgroups or Docker volumes remained.

| Scratch writer | Time to fence from arming | Whole trial | Cell ingress failures |
| --- | ---: | ---: | ---: |
| Off | 9.6 s | 323.6 s | 0 |
| Both startups | 9.1 s | 353.5 s | 0 |
| Across recovery | 9.7 s | 363.3 s | 1 |

The continuous writer completed 6,316 syncs over 297.55 s with 15.5%
I/O stall time. The one Repository ingress failure carried a retry
hint. All three trials recorded zero ingress failures from recovery
reads through replay. This covers one local storage provider and one
runner host. See [replacement after disk loss](#replacement-after-disk-loss)
for the two-VM test. Other providers and delayed mutations outside the
node lease still need fault tests.

#### Replacement after disk loss

**Fence the original host before starting the replacement.** Loss of
SSH connectivity cannot prove a sandbox stopped. Two machines using
the same logical node identity could run work concurrently.

1. Prepare two disposable VMs with separate disks and Docker daemons.
   Install the same signed media and binary on both. Use identical
   absolute paths and a different private volume at each `TMPDIR`.
   Keep RustFS outside both VMs. Before the cut, verify the server
   user can open every ancestor of each scratch directory for reading
   and traversal. Cellar syncs these directories at startup. Keep
   the scratch directory and its trial subdirectory at mode 0700.
2. Start the [power loss trial](#power-loss-and-storage-isolation).
   On `Power off disposable host TRIAL`, collect only the files below
   over a private channel. Hold them in memory outside both VMs.
   Automate collection and cut power within 15 seconds of the prompt.
3. Destroy the first VM's disposable disks. Verify disposal externally.
   On the second VM, restore the storage tunnel and transfer the files
   to a new mode-0700 directory named `TRIAL` under `TMPDIR`.
4. Wait at least 65 seconds from the cut before starting Crab. Run the
   original command with `--replace-host TRIAL` in place of `--host-loss`.
   Keep `--parallel` if used on the first VM. The advertised address stays
   the same by default. Add `--new-peer` to test recovery
   under a different logical peer. Both modes require a new boot and
   daemon, disjoint network IDs, no containers or volumes and a previously
   absent Cellar directory.
5. Expect the original run to have ended without an artifact or a claim.
   Require zero sandbox starts before the fresh dispatch. A fresh
   submission must complete two jobs (three with `--parallel`) and replay
   the ZIP after restart. Dispose of both private trial directories and
   the bucket.

| Private trial files | Purpose |
| --- | --- |
| `server.toml`, `peer.crt`, `peer.key`, `ca.crt` | Peer identity and storage configuration |
| `approvals/`, `executor.der` | Signed approval and test executor key |
| `interrupted.json` | Pre-cut inventory, receipt and original replay request |

The [server](../../../crates/crab-server/src/server/mod.rs) derives
the Cellar node name from the advertised address. After verifying
the original configuration digest, `--new-peer` changes the management
port and advertised address together in a separate file. It preserves
public ingress, storage, TLS and the test executor approval. Observe
the serving lease PUTs under `.crab/cellar/nodes/`. With `--new-peer`, expect a
different `crab-<digest>.json` on the replacement. Compute the BLAKE3 digest
over the parsed URL including the trailing slash, without a newline.
Exclude the `crab-maintenance-` lease written by repository creation.

To test a pending lease write across disk loss, run the
[renewal proxy](../../../crates/crab-server/tests/actions/qualify_renewal.py)
on the external storage host. Use `--parallel` with the same advertised
address on both VMs. A different address writes a different lease key.
Keep a single Python `qualify_renewal.faults(endpoint)` context open
throughout. Its two values are the renewal controller and the loopback
URL to forward to each VM. The endpoint must target a disposable local
RustFS instance.

| Probe output | External controller action |
| --- | --- |
| `Power off disposable host TRIAL` | Collect the listed files in memory. Call `renewal.interrupt()`. Check that both recorded sandbox IDs still run. Force the power cut within 15 seconds of the prompt. |
| `Recovered and released the previous claim` | Call `renewal.deliver()`. Require HTTP 412 for the old conditional PUT. |
| `Two sandbox commands running concurrently` | Call `renewal.lose_reply()`. Require a readback and renewal by the replacement generation. |

Follow the same external fencing and waiting steps before starting Crab
on the replacement. Automate the callbacks and fail the trial if any signal
is missing. Never copy the signed lease request to either VM.

On 2026-12-21 the first two-slot replacement failed at startup. Its
Docker daemon had lost the runsc registration on reboot. Restoring
the registration let the server open the retained bucket. For the
repeat, the replacement passed the overlay check after a test reboot.

The repeat used two new Linux ARM64 VMs on one Mac, the same logical
peer, Cellar 0.3.0, test-signed media and the `ff519196a75` debug
server with an 11,520 MiB memory limit. Both sandboxes were live at
46.0 seconds. The source VM and disks were gone at 48.4 seconds.
The replacement started at 118.5 seconds and released the cancelled
claim at 137.5 seconds without starting either job. RustFS rejected
the delayed PUT with HTTP 412. The new generation read back and
renewed its lease after losing a successful reply. Three fresh jobs
finished. A restart restored eight log pages and the 300,206-byte ZIP.
At 293.3 seconds all 59 storage health samples had passed. No job
cgroups, containers or volumes remained on the replacement.

On 2026-12-20 two Linux ARM64 VMs on one Mac ran the same
`96b45d810a4` debug binary with Cellar 0.2.4, gVisor and the 6,400 MiB
server cgroup. The source VM and disks were gone at 38.3 seconds.
The replacement started at 102.1 seconds and released the claim at
115.2 seconds. Docker recorded exactly two new starts. The probe
verified the 300,206-byte ZIP after restart at 161.6 seconds. One
dispatch reported a Cell operation failure during recovery. This
trial used external fencing
and the same logical peer and executor.

On 2026-12-21 two externally fenced trials used distinct serving
peers on Linux ARM64 VMs on one Mac. Both ran the `ed3274d7a96` debug
binary with Cellar 0.2.4, test-signed media, gVisor and a 6,400 MiB
service cgroup. The API and executor ran together on each VM.

| Milestone in seconds from launch | First | Repeat |
| --- | ---: | ---: |
| Source VM and disks gone | 32.9 | 32.3 |
| Replacement peer startup | 104.6 | 109.3 |
| Original run cancelled and claim released | 109.9 | 113.8 |
| Eight log pages restored after restart | 158.2 | 162.8 |
| Two fresh jobs and 300,206-byte ZIP verified | 159.1 | 163.6 |

The replayed submission returned the original receipt. Neither
replacement restarted the lost job or published an artifact for it.
Each started exactly two fresh sandboxes. The first lease comparison
used raw addresses. Rechecking with normalized URLs matched both
serving keys. The repeat checked both keys during the trial.

A separate `--split cancel` trial on the second replacement VM
used an API process without the Docker socket. The private runner
joined after dispatch. HTTP cancellation released the claim at 44.7
seconds. A fresh run and restart passed at 100.2 seconds. An external
observer saw two serving lease names, three gVisor starts including
the cancelled job, and no remaining containers or job cgroups.

The table counts requests through the RustFS tunnel, including setup,
retries and replay. GET includes the range subset in parentheses. Bytes
exclude headers, SSH transfers, bucket creation and direct host probes.
Two setup failures lacked read access to the mount directory. An early
observer stopped before the cut because it included the maintenance
lease.

| Trial | GET (ranges) | HEAD | LIST | PUT | DELETE | Batch delete | Sent | Received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Source permissions | 1 (0) | 0 | 0 | 1 | 0 | 0 | 86 | 127 |
| Observer stopped | 622 (16) | 16 | 146 | 344 | 29 | 4 | 570,480 | 472,197 |
| New peer | 1,805 (64) | 32 | 293 | 940 | 114 | 9 | 1,866,749 | 2,671,884 |
| Replacement permissions | 622 (16) | 16 | 146 | 342 | 29 | 4 | 569,899 | 472,458 |
| New peer repeat | 1,851 (67) | 33 | 300 | 960 | 115 | 9 | 1,891,194 | 2,716,369 |
| Split cancellation | 2,357 (60) | 33 | 299 | 1,001 | 115 | 9 | 2,030,024 | 2,568,219 |

#### Runner disk loss with a surviving API

Use three disposable Linux VMs. Place the API without a Docker socket on
one VM. Use the other two as the original and replacement runners in
[replacement after disk loss](#replacement-after-disk-loss). Install the
[API helper](../../../crates/crab-server/tests/actions/qualify_api.py),
server binary and signed catalog as in [independent API and runner VMs](#independent-api-and-runner-vms).

Run the [process probe](../../../crates/crab-server/tests/actions/qualify_process.py)
with `--external-api --parallel` on both runners, first with `--host-loss`
and then with `--replace-host TRIAL`. The replacement uses the original
runner address and grant. Keep the API's lifecycle and storage tunnel
under an independent controller outside both runners. The usual
`--api-host` SSH connection would exit with the first runner.

Automate the following exchange over private pipes. Each start or
attach line ends with the trial name and the public, API peer and runner
peer ports, in that order. Keep all three ports on loopback. Forward
the first two from the runner to the API and the third in reverse.
Bound SSH keepalives on both runner connections. A virtual network
can retain open sockets after the guest has stopped. Always verify
power loss and disk disposal independently of SSH.

1. On `Start external API`, send the helper a fresh controller request
   over pinned SSH. Use the runner's `deployment(root)`, matching
   absolute paths and verified binary digest, and the API's independent
   storage endpoint. Set `initial` only for repository setup. Keep the
   helper's stdin open until shutdown. After readiness, send the probe
   one line with a lowercase SHA-256 digest. Hash the API boot ID and
   a newline, then the server PID, a space, the start time in clock
   ticks (field 22 of `/proc/PID/stat`) and a newline. Sample these
   directly on the API VM.
2. At the power-cut signal, follow the same fencing, file transfer and
   wait requirements as the combined trial. Keep the API running.
   Verify the process identity and read the original repository through
   HTTP while neither runner is available.
3. On `Attach external API`, reconnect the replacement to the **existing**
   API and send a newly measured digest. A changed identity fails the
   trial. Require the interrupted submission to release every claim before
   fresh work starts.
4. On each `Stop external API`, close the helper's stdin and confirm a
   clean exit before replying `stopped` on its own line. Expect this
   after initial setup, after fresh execution and after completed-run
   replay. On failure the external controller owns shutdown and cleanup.

On 2026-12-21 the first controller timed out waiting for SSH after
power loss. A direct repository read still returned HTTP 200. Repeat
testing used a fresh source VM and bucket, with two-second SSH
keepalives and three missed replies allowed on the runner connections.

Three Linux ARM64 VMs on one Mac ran the `ff519196a75` debug server
with Cellar 0.3.0 and test keys. The API had two CPUs, 8 GiB of RAM
and a 6,400 MiB service limit. Each runner had four CPUs, 14 GiB of RAM
and an 11,520 MiB service limit.

| Milestone | Seconds from launch |
| --- | ---: |
| Both gVisor sandbox IDs still active | 54.0 |
| Power cut returned | 55.2 |
| Source VM and disks absent | 64.5 |
| Replacement attached to the original API process | 163.3 |
| Private runner ready | 166.1 |
| Original cancellation replayed with no claims or artifacts | 177.7 |
| Two fresh commands running together | 202.0 |
| Three completed jobs and eight log pages restored after restart | 350.4 |
| 300,206-byte ZIP and bridge reuse verified | 351.7 |

The same API process served eight repository reads without a runner.
No sandbox started during recovery. Exactly three fresh sandboxes ran,
leaving no job cgroups, containers or volumes. All 71 RustFS health
samples passed through 353.1 seconds. The meter recorded one HTTP 502
on a PUT among 7,124 requests. Neither role logged a Cell ingress
failure. This covers external fencing with the same grant. Automatic
failover, grant replacement and independent physical hosts remain open.

#### Restore a completed run from object storage

Run the [signed process test](#signed-media-through-process-restart)
with `--cold-replay` in a separate trial. After both jobs finish and the
server shuts down cleanly, the probe moves its own Cellar directory
aside and creates an empty one at the original path. It keeps the
server configuration, credentials, media, Docker state and bucket.
Expect the same dispatch receipt, jobs, artifact metadata, ZIP bytes
and every sealed log page. No sandbox may start during replay.

The original six-page trial took 69 seconds. On 2026-12-20 the
object-backed log trial on ARM64 took 105 seconds with Cellar 0.2.4,
an 8 GiB Linux VM, gVisor and a separate RustFS process. It used the
Actions changes over `35d547762ef` and test-signed media pinned to
`981ae4f886a`. The expanded fixture replayed all eight pages and the
300,206-byte ZIP from an empty local Cellar directory. An independent
read of the disposable bucket found eight page objects totaling 3,236
bytes. Line arrays contained only redactions and approved indexes.

The worker-loss trial took 218.7 seconds. The guard stopped the first
sandbox before restart. The server recovered the cancelled submission,
released its claim and completed a fresh run. The same eight pages and
ZIP survived the next restart. See
[replacement after disk loss](#replacement-after-disk-loss) for the
separate trial with a running job.

With `--split late` the controller held the pending job without Docker.
The private runner joined after dispatch. Both jobs, all eight log
pages and the ZIP replayed after restart in a 226.7-second trial.
These were separate processes in one VM. The [runner loss
gate](#private-runner-qualification) remains open.

An earlier single-image qualification key verified the cached ARM64 base manifest
`sha256:07b2e8de9e0a6a879578d0103012b6cea1317f765d92d9e163ab72efc25d9da4`
and the matching action and Node archives. This checked media integrity
only. The release owner must still certify image contents, tool versions,
label compatibility and redistribution rights. [Executor enrollment](../../../crates/crab-server/CELLAR.md#actions-executor-enrollment)
requires the signed two-image catalog itself and a separately signed
deployment approval. Never install a qualification key as a trust root.

#### Workflow language qualification

The server reads a single bounded YAML event stream with `yaml-rust2`.
It retains mapping and sequence positions for diagnostics without guessing
a job line from matching text. The expression grammar and comparison rules
come from [github-actions-expressions](https://docs.rs/github-actions-expressions/1.33.1/github_actions_expressions/).
Crab controls context availability, work limits and deferred values. It
checks every operand, including the inactive side of a logical operation.
A planner must never read the workspace to implement `hashFiles`.

The [offline comparison](../../../crates/crab-server/src/actions/plan/language_tests.rs)
runs [GitHub's language services](https://github.com/actions/languageservices)
against the same fixture bytes and expressions. The Node dependencies
`@actions/workflow-parser` and `@actions/expressions` are pinned to 0.3.62.
Their JSON schema imports need explicit JSON attributes under Node. The
test loader supplies them for just the two package schemas. The Rust
workflow and action models (1.33.1) provide an independent test reader.
Those models omit unknown fields during deserialization. Crab must reject
unsupported keys before admission. Neither Node nor the model comparison
runs in the server.

Run from the repository root after building the UI, using Node 22.15+
or 24. The dependency installation needs the npm registry or a populated
cache. The comparison itself uses local inputs and no GitHub credentials.

```sh
npm ci --prefix crates/crab-server/tests/actions/language --ignore-scripts
cargo test -p crab-server --lib --locked compare_with_github_actions_language_services -- --ignored
```

Checks cover seven positive workflows, an invalid job, a composite action
and 15 expression results. The comparison checks declared dependencies,
action refs, matrix axis values and job IDs. In a separate read-only scan
at Crab `886b0437e14` and the three external revisions in the corpus table,
all three readers agreed on job IDs for all 25 of 27 files within 64 KiB.
Two Crab files exceeded the limit. This measured structure only. The
catalog, filters and expression subset still limit admission.

The scheduler reuses the existing plan and bounded job rows. Parsing,
catalog checks and rescheduling add no direct object-store requests or
idle polling. The 96 KiB serialized plan limit includes frozen conditions,
output expressions and matrix ranges. Larger definitions can hit it earlier.

Publication adds one native tracking query. Untracked repositories do no
additional Git reads. For an enrolled repository, budget one selected-ref
view for an unchanged tip. On a changed tip add one Git snapshot, one
directory page of up to 128 entries and one native update. The directory
reader requests no workflow blobs or per-file metadata. It adds no Git
object writes, deletes or bucket listings. The selected-ref and snapshot
paths can require multiple origin reads depending on the Capsule layout.
Measure cold and warm provider request counts before rollout.

#### HTTP dispatch through a Linux sandbox

Use the dedicated Linux host and the two preloaded images from the
[managed qualification](#phase-0-results-and-remaining-gates). The test
uses the local Docker socket and requires the runsc root overlay limit.
Run it serially with no other test using this Docker daemon. Build the
embedded UI first. For cross-compilation, copy the target test executable
to the guest and pass the same arguments following `--`.

```sh
cargo test --locked -p crab-server --lib -- \
  --ignored --exact cells::watchdog::tests::host_stops_sandbox_without_guest_or_parent_progress \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- \
  --ignored --exact api::actions::tests::signed_http_dispatch_checks_out_the_pushed_commit_and_runs_node \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- \
  --ignored --exact api::actions::tests::artifact_moves_between_isolated_jobs_and_downloads_as_an_authorized_zip \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- \
  --ignored --exact api::actions::tests::artifact_context_uses_the_admitted_attempt_and_fresh_runner_temp \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- \
  --ignored --exact api::actions::tests::signed_rerun_checks_out_retained_commit_and_keeps_attempt_artifacts_separate \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- \
  --ignored --exact api::actions::tests::signed_http_dispatch_streams_a_large_checkout \
  --test-threads=1 --nocapture
cargo test --locked -p crab-server --lib -- --ignored --exact \
  api::actions::tests::trusted_branch_runs_two_commits_but_refuses_workflow_changes \
  api::actions::tests::push_runs_without_dispatch_and_recovers_after_a_lost_notification \
  api::actions::tests::push_filters_use_net_changes_even_after_an_intermediate_edit \
  api::actions::tests::base_push_runs_its_own_plan_and_refreshes_the_open_pull_request \
  api::actions::tests::pull_open_runs_only_the_approved_two_parent_merge \
  api::actions::tests::merge_group_runs_exact_candidates_and_rebuilds_after_removal \
  api::actions::tests::priority_change_cancels_a_live_group_and_tests_the_promoted_commit \
  --test-threads=1 --nocapture
```

The first test launches a runsc sleep process without a collector.
It rejects a ticket for another scope, extends the deadline and
checks that the process survives the initial deadline, then exits
with status 137 after the worker signals the container. A second sandbox
loses its guard while the lease still has almost a minute left. The worker
must stop it before the deadline. A third loses the worker to SIGKILL.
The surviving guard must stop it before cleanup. Each case uses a distinct
container ID so a delayed stop cannot affect the next case. One earlier
attempt hit a conflict after restarting the same ID. Three fresh-ID trials
passed in 27.34, 16.57 and 17.90 seconds, with no remaining containers.

The [HTTP test runtime](../../../crates/crab-server/src/cells/runtime.rs)
owns a temporary state directory. After a complete shutdown it derives the
host label from the node ID and absolute state path, matching Cellar 0.3.0.
The standalone probe reads the same label from the observed container.
Both check for late containers for ten seconds, validate both empty bridges
and remove them by immutable ID. A missing bridge, wrong owner or attached
container fails the test. Production nodes retain their bridges for restart.

To exercise Git publication under disk pressure, stage the Linux
`crab-server` library test executable as `server-test` beside
[qualify_pressure.py](../../../crates/crab-server/tests/actions/qualify_pressure.py)
on the same dedicated host. Run from that directory with the offline
images already loaded and a fresh scratch directory on the data disk.

```sh
mkdir pressure
TMPDIR="$PWD/pressure" python3 qualify_pressure.py ./server-test --profile push-filter
TMPDIR="$PWD/pressure" python3 qualify_pressure.py ./server-test --profile rerun
TMPDIR="$PWD/pressure" python3 qualify_pressure.py ./server-test --profile cache
```

The `push-filter` profile runs `paths` and `paths-ignore` in fresh servers.
The `rerun` profile runs two attempts on one server, moves the branch
between them and checks both artifact downloads. The `cache` profile
transfers 1,024 files between jobs and reuses the original cache on rerun.
Each profile allows 300 seconds total. The 10-second serving lease stays
unchanged. Require a passing test, completed syncs, measured I/O stalls
and unchanged Docker container, network and volume inventories.
Preserve a failed trial before cleaning up or repeating it.

An ARM64 run without the pressure writer returned HTTP 503 after 82.12
seconds. Cellar 0.2.4 reported nine ambiguous renewals, fenced the node
and deferred Git publication acknowledgement. Guest I/O pressure was
elevated shortly after failure. That observation does not establish the
cause. The operator verified ownership and removed two empty bridges.
Two unchanged repeats passed in 151.66 and 151.09 seconds.

The pressure profile passed on the same binary in 150.49 seconds with
5,221 syncs (342,163,456 bytes) and 1.6% guest I/O stall time. All
three passes logged twelve missing wake-source warnings each and left
no containers or extra bridges. This trial did not reproduce the fence
or qualify recovery under sustained high pressure.

The HTTP fixture signs a test catalog and approval using disposable keys
and the actual image IDs. Its synthetic archive descriptors exercise
enrollment only. It pushes a Git repository, submits its workflow over
authenticated HTTP, advances the branch, replays the request and polls
the public run. It checks a redacted page during the long command,
reads two MiB of stderr through the collector, rechecks the final digest
and waits for the independent cleanup receipt. The test build uses a
12-second log lifetime.

An ARM64 trial on Cellar 0.2.3 under I/O pressure returned a successful
run and a redacted live page but the final page lacked the job ID. It
did not establish whether the short retention interval had elapsed.
A second trial cancelled when the guard exited. An isolated reproduction
showed parallel Rust test execution writing to the closed readiness pipe
at 60 seconds and exiting with code 101. The test helper now uses one
test thread. The deployed guard runs outside the test harness.

With that change the full signed HTTP trial passed in 146.37 seconds
with 25.86 seconds of guest I/O stalls and four missing wake-source
warnings. Live redaction, repeated final page reads, independent expiry
and retained history passed. Git recorded 417 GETs (64 ranges), 111 HEADs,
96 PUTs, 24 LISTs and no DELETEs. It read 2,160,428 bytes and wrote 86,954.
The observed cgroup disappeared and the original network IDs matched.

The 0.2.4 repeat passed in 121.44 seconds with four missing wake-source
warnings. The in-memory Git provider counted 379 GETs (60 ranges),
97 HEADs, 95 PUTs, 24 LISTs and no DELETEs. It read 2,169,789 bytes
and wrote 87,064. The guard and language comparison tests passed
separately on the same Linux ARM64 binary.

The v6 control with 324 files passed in 147.64 seconds on Linux ARM64
with Cellar 0.2.4 and gVisor. It recorded 28.77 seconds of guest I/O
stalls and four missing wake-source warnings. The in-memory Git provider
counted 413 GETs (60 ranges), 111 HEADs, 96 PUTs, 24 LISTs and no DELETEs.
It read 2,141,594 bytes and wrote 87,268.

The 2,500-file case adds 136 directories and uses 9 MiB of random data
and 13 MiB of zeros. Its first attempt returned HTTP 503 before a sandbox
started. Cellar fenced the node after missed lease renewals during
27.66 seconds of guest I/O stalls in 43.31 seconds. The second attempt
lasted 57.50 seconds and also returned 503 after a node fence. It left an
unstarted fence helper and two empty bridges. The operator verified
the image, ownership labels and immutable IDs before removing them.

On the same disk and binary, the next attempt passed in 183.60 seconds
with 26.34 seconds of guest I/O stalls. Git counted 554 GETs (164 ranges),
136 HEADs, 95 PUTs, 22 LISTs and no DELETEs. It read 23,566,570 bytes
and wrote 300,125. The run logged a deferred Git projection, memory
shedding and four missing wake-source warnings. The container, cgroup
and both test bridges were absent after cleanup.

The repeat passed in 194.64 seconds with 45.33 seconds of guest I/O
stalls. Git counted 575 GETs (177 ranges), 135 HEADs, 96 PUTs, 24 LISTs
and no DELETEs. It read 23,076,664 bytes and wrote 301,314. Cellar
logged two ambiguous node lease renewals, two rejections and four
missing wake-source warnings. Both successful runs restored the initial
Docker inventory. Both used a 2-CPU, 4 GiB, zero-swap, 1,024-PID cgroup
on a 3 GiB VM. This verifies the settings only.

After log pages moved to repository storage, both checkout cases timed
out waiting for purge with zero DELETEs. The HTTP harness held the
output queue without running the [serving worker](../../../crates/crab-server/src/server/management/action_sources.rs).
Starting that worker restored the deletion receipt within the original
45-second timeout. The page count matched the final cursor's `next`
value and both run histories retained success.

The Linux ARM64 repeats on Cellar 0.2.4 each logged four missing wake
sources. The larger case also deferred Git projection reconciliation.
Both removed their observed cgroup and restored the Docker inventory.
The 0.3.0 repeats used the managed guest process limit on a four-CPU,
14 GiB VM. Both passed checkout, lease renewal, redaction and log expiry
and restored inventory. The large run again deferred Git projection
reconciliation.

| Cellar | Files | Seconds | GET (ranges) | HEAD | LIST | PUT | DELETE | Bytes read | Bytes written |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0.2.4 | 324 | 131.99 | 379 (56) | 90 | 24 | 101 | 7 | 2,130,120 | 90,312 |
| 0.2.4 | 2,500 | 131.19 | 418 (100) | 103 | 18 | 91 | 7 | 23,662,159 | 250,529 |
| 0.3.0 | 324 | 163.31 | 374 (58) | 89 | 22 | 93 | 7 | 2,117,219 | 88,388 |
| 0.3.0 | 2,500 | 130.43 | 425 (105) | 103 | 18 | 92 | 7 | 24,013,928 | 250,661 |

After serializing source publication with Git, the 2,500-file case passed
again in 162.41 seconds. It used 512 GETs (155 ranges), 108 HEADs,
24 LISTs, 102 PUTs and 7 DELETEs. It read 23,034,887 bytes and wrote
304,187 bytes. The projection warning did not recur in that run.

The host of a sandbox has since built the commit of a job as one Git
pack. More files now add bytes but no requests:

| Commit | Files | GET (ranges) | HEAD | LIST | PUT | DELETE | Bytes read | Bytes written |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `0b72066cc3c` | 324 | 437 (90) | 106 | 36 | 114 | 7 | 1,604,308 | 127,541 |
| `0b72066cc3c` | 2,500 | 429 (104) | 108 | 32 | 107 | 7 | 12,162,482 | 464,091 |
| `2436c91f158` | 324 | 434 (89) | 104 | 36 | 114 | 7 | 1,599,688 | 127,641 |
| `2436c91f158` | 2,500 | 356 (79) | 104 | 24 | 89 | 7 | 11,359,662 | 315,215 |

The following ceilings include branch movement, replay and polling.
Ranges count toward GETs. These trials use local Cell buckets and
measure in-memory repository requests, including stored log pages.
They do not qualify cloud storage costs, the maximum checkout size
or unattended recovery after a node fence.

| Files | GET + HEAD | LIST | PUT | DELETE | Read | Written |
| --- | --- | --- | --- | --- | --- | --- |
| 324 | 768 | 64 | 192 | 32 | 4 MiB | 1 MiB |
| 2,500 | 768 | 64 | 192 | 32 | 24 MiB | 1 MiB |

For standalone node recovery, follow the
[Unix supervisor guide](../../../crates/crab-server/deploy/operations.md#recover-a-standalone-unix-server-after-lease-fencing).
The [RustFS process test](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
queues a workflow without an enrolled executor. It requires a confirmed
job reservation before denying storage, a failed lease check while the
public port is closed, and identical run details after the replacement
recovers. Replaying the submission must leave one run. Cancelling it
must release the reservation. The authenticated macOS ARM64 trial
passed in 84.09 seconds with loopback RustFS 1.0.0-rc.1, a proxy
returning HTTP 503 and Cellar 0.2.4. The architecture workflow also
selects this test in its Linux RustFS suite. This covers queue recovery.
Running sandbox recovery and cross-host retirement need separate proof.

Two macOS ARM64 trials used a local-mode server, a real Git push and a
separate loopback RustFS process. Pausing RustFS for 41.5 and 71.4
seconds fenced the serving child. The supervisor rejected one and two
lease checks respectively. In the longer trial, half-second probes
found the public port closed from the first restart wait until storage
resumed. A different child returned the original queued run and permit,
and accepted the identical submission without duplicating it, 7.3 and
8.7 seconds after storage resumed. Cancellation released the permit in
each case. Both supervisors exited cleanly. The longer trial logged a
deferred Git projection before storage stopped. These trials exercised
one host and a healthy local disk.

On 2026-12-19 the Linux ARM64 run at `5e7c25760f7` passed with Cellar
0.2.2 and gVisor in 117.56 seconds. The fixture added 320 nested files,
768 KiB of random data and 2 MiB of compressible data. An earlier attempt
with 512 KiB chunks expired before submission. Cellar limits a complete
sandbox request to 256 KiB. Seven 128 KiB or smaller chunks arrived on
the retry. The job read the captured revision, renewed its lease across
a 65-second step and evaluated `hashFiles('build.txt')`. History showed
success after the log pages expired. The in-memory Git provider counted
397 GETs (69 ranges), 97 HEADs, 95 PUTs, 26 LISTs and no DELETEs, with
2,178,826 bytes read and 87,126 written. Four Cellar alarm observations
reported no open Cell at shutdown. The container and cgroup were absent
before the operator removed the two empty test bridges.

On 2026-12-17 the ARM64 trial over `171ba4a7cb1` returned the first
256 redacted lines before completion, preserved the sealed digest across
repeated reads and returned the purge receipt with the run still successful.
Including branch movement, live log polling and cleanup, this took 169.63
seconds and used 475 GETs (67 ranges), 141 HEADs, 88 PUTs, 24 LISTs and
no DELETEs. It read 773,071 bytes and wrote 49,839 bytes against the
in-memory Git provider. The request caps were unchanged. The earlier
shutdown alarm warning remained. The separate guard probe confirmed
exit 137 after both deadline expiry and forced worker death.
The job must read the original file, select Node 22, carry a file, output
and environment update through a skipped step and pass the final shell
checks. The test requires an observed executor claim and a successful
terminal run with the claim released. Check for leftover containers,
cgroups and test bridges before discarding the guest. This environment
uses in-memory Git storage and local Cell buckets.

The earlier renewable profile added 24 files under a directory and a 144 KiB
random payload. It verifies the payload size and a nested file, then
sleeps for 65 seconds within one step. The server must renew the
60-second lease to complete. A first trial polling every 500 ms exceeded
the budget with 857 GET and 228 HEAD requests. The fixture now polls
at the normal three-second dispatcher interval with the same request caps.
On 2026-12-17 both long trials passed in 115.54 and 105.71 seconds on
the stack built against `4d6afabfa68`. The container and cgroup were
absent before removing the empty host-labelled bridges after each trial.
The shutdown alarm warning below remained present.

The separate `disconnected_collector_stops_the_command_group_without_parent_calls`
test withholds all parent operations for 12 seconds after managed submit.
The group created a start marker and never wrote the delayed marker.
The collector exited with code 1 and no output before any cancellation
or cleanup. This case, workspace replay and expiry retirement passed
together in 68.51 seconds on Linux ARM64 with Cellar 0.2.2. The fixture
simulates loss of parent calls without partitioning the fleet network.

The earlier short Linux ARM64 server test passed twice on Cellar 0.2.2
on 2026-12-17 in 40.32 and 49.95 seconds. Both runs selected Node 22
offline and completed on the original commit. The containers and their cgroups were
absent after shutdown. The test operator removed the two empty,
host-labelled bridges after each run. Cellar logged missing committed
wake sources at shutdown. These trials do not qualify restart or failover.
The guest's root volume had insufficient space for the initial Git receive
reservation. Both completed trials used `TMPDIR` on the guest data volume
with 12 GiB available and unchanged admission settings.

The measurement starts before dispatch and includes moving the branch,
replay, polling, checkout and shutdown. Counts are for the in-memory Git
provider. Range reads are a subset of GETs. Cell replication is separate.

| Trial | GET | Range | HEAD | PUT | LIST | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Renewable | 341 | 66 | 56 | 95 | 26 | 0 | 720,761 | 51,708 |
| Renewable repeat | 345 | 65 | 58 | 95 | 26 | 0 | 723,169 | 51,719 |
| Short | 444 | 60 | 92 | 88 | 24 | 0 | 273,464 | 46,051 |
| Short repeat | 460 | 63 | 97 | 95 | 26 | 0 | 286,659 | 48,153 |

The test caps combined GET and HEAD at 1,024, PUT at 256, LIST at 64,
DELETE at 96, reads at 16 MiB and writes at 4 MiB for this sequence.
Collect cold and warm provider measurements on larger repositories before rollout.

#### Manual admission evidence

The earlier focused server suite used the published Cellar 0.2.2 SDK. It covers
the manual admission exit scenario with a bounded planning subset.
The admission fixtures below use the default configuration with execution disabled.

- Run `node --test crates/crab-server/tests/actions/workspace.test.cjs` to
  check the collector without Cellar. It runs fixed shell commands in
  temporary directories.
- On 2026-12-17 the Linux ARM64 `managed_workspace_observations` fixture
  loaded the serving sandbox class, ran a fixed command and recovered a
  SHA-256 file digest, step output and environment entry. A repeated read
  returned the same observation. Retirement removed the container and
  cgroup. One repeat exceeded Cellar's ten-second handler budget during
  open and left a created container. After removing that test allocation
  and its bridges, the same test passed without a timeout change.
  A subsequent two-step test verified workspace replay. That test and
  `expired_lease_retires_running_child` passed together in 33.28 seconds.
  These fixtures exercise the managed command path separately from HTTP
  admission.

- On 2026-12-19, Cellar 0.2.4 on Linux ARM64 passed
  [lost start reply recovery](../../../crates/crab-server/tests/actions/runsc/main.rs)
  alongside normal workspace execution, collector disconnect, lease expiry
  and checkout message sizing in 66.61 seconds. The fixture returned
  `Unknown` after the provider started. The parent rejected a stale scope,
  recovered the same container, replayed the acknowledgement, completed two
  steps and removed the container and cgroup. In the separate owner-loss
  trial the restarted host found a stopped provider. The original reservation
  stayed unconfirmed until retirement. Neither trial qualifies a host
  partition during HTTP dispatch.

- The [HTTP tests](../../../crates/crab-server/src/api/actions_tests.rs)
  pushed real Git commits and previewed an unchanged Node workflow.
  A matrix preview resolved two Ubuntu labels and blocked its dependent.
  A second push changed the output to reference an unknown step. The
  preview returned HTTP 422 with the path, output line and remediation.
  A third push requested full history with `fetch-depth: 0`. The preview
  identified the input line, listed supported checkout inputs and left
  run history empty.
  The dispatch test submitted two matrix legs and a local dependent job.
  The job used `contains(fromJSON(...), github.event_name)` to check a
  list of events, `join` to match the runner input and `startsWith` in its
  concurrency policy. Its dependent workflow used
  `!contains(needs.*.result, 'failure')`. That workflow remained blocked
  because dependency results were unavailable.
  A second dispatch with a different workflow group displaced just the
  shared matrix job. The other leg stayed queued and its dependent stayed
  blocked. A later workflow cancellation preserved the job replacement ID.
  Two successive replacements cancelled older runs across case variants
  of one input-derived group while an unrelated group stayed queued.
  A writer cancelled the unrelated run, including its blocked job. The
  replacement run stayed queued. A dispatch in the same group with a
  disabled job, a dependent local call and a final dependent job kept
  all three jobs skipped. Two dispatches sharing only a build job group
  cancelled the first build and skipped its called workflow and dependent
  release. The first run released its queue charge while the replacement
  stayed queued. The API returned 404 for an unknown run,
  202 on cancellation and 204 after the terminal receipt. The original
  submission replayed after a branch move. Both hidden refs retained
  the original commit and matched the transaction recorded in the run.
  An overlapping request paused after its first lookup recovered exactly
  the same run after another copy published. A push while a different
  dispatch was creating its read claim caused a 409 and left the earlier
  run queued. Shutdown left no active dispatch claims. A stale new
  submission, changed duplicate and invalid choice were refused.
  Both replay and cancellation returned 403 after a write downgrade.
- The HTTP fixture uses the one-hour queue deadline. A 50-second delay
  before staging its third Git update reproduced early source cleanup
  when all idle tests shared a 45-second deadline. With that deadline
  confined to the restart test, the delayed Linux ARM64 run passed in
  64.02 seconds. Cleanup refused the queued run with HTTP 409 and
  removed the completed run's roots. Production deadlines are unchanged.
- The [native test](../../../crates/crab-server/src/cells/native_tests.rs)
  rejected confirmation for a different commit without consuming the
  reservation. It dropped both replies after the matching confirmation,
  restarted the node and
  recovered the same queued attempt. A different actor could not reuse it.
  With a 45-second test deadline the job timed out and the Repository
  recorded the terminal receipt in the transaction releasing its slot.
  The production queue deadline remains one hour. A separate restart
  recovered both reservations and ActionRun grants. A duplicate grant
  preserved the revision. Replacing a matrix leg returned its slot to
  the next waiter, and a delayed grant could not restore the old leg.
  In a second repository the report stayed blocked after the first
  replacement. Replacing the last leg queued the report and delivered
  its permit. The ActionRun refused a late grant for the cancelled leg.
- A native test supplied a fixture allocation and an ephemeral Ed25519
  signer. It advanced the reservation to ready, renewed the lease and
  rejected a modified payload and a repeated sequence. A signed failure
  cancelled the sibling and queued a `failure()` cleanup job. The failed
  leg remained charged until the test supplied the matching tombstone.
  A second test signed a two-second renewal. After expiration and revocation,
  the Cells refused further step preparation, a late heartbeat and completion.
  The original charge survived until the matching deletion receipt.
  This exercised the real Cell ledger with simulated child evidence.
- The [Linux child test](../../../crates/crab-server/tests/actions/runsc/main.rs)
  ran a fixed command in a dedicated Cellar 0.2.2 runsc allocation. The
  parent armed a two-second deadline before submit. After observing
  running state and output, the client only polled the allocation. The
  parent alarm used the server retirement code. Three runs confirmed the
  matching Deleted checkpoint, absent container and cgroup, and no success
  result. This probe supplies its own deadline and permit. It does not
  connect a production Repository to a Linux runner.
- The same Linux host passed the managed execution suite and nine abrupt
  owner exits. Retrying an already deleted generation after owner loss
  must bypass the initial crash hook and reconcile its original permit.
  Both the explicit cancel and deadline cases preserved their outcomes.
- The [workflow identity test](../../../crates/crab-server/src/server/peer_e2e_tests/fence_requests.rs)
  used a native catalog owner, three Git pushes and four HTTP dispatches.
  Deleting and restoring a workflow between dispatches gave it a new ID.
  Its unchanged neighbor kept its ID. This test runs independently of
  the [steady-state GC request check](../benchmarks/hosted-tiny-push.md)
  so a storage cost regression cannot mask an identity failure.
- The [issue-transfer test](../../../crates/crab-server/src/cells/repository/issues/transfer/tests.rs)
  verified publication and Actions delivery during the same restart.
  Planner tests rejected duplicate YAML keys, aliases, dependency and call
  cycles, oversized matrices and unsupported runners. Conditions were checked
  against the captured ref, direct dependencies and preceding step IDs.
  Invalid action inputs in one matrix leg rejected the whole plan. Registry
  tests covered removal, re-addition, transfer and stale generations.

Run the focused suite from a checkout with the UI built.

```sh
cargo nextest run --locked -p crab-server --lib -j 2 -E \
  'test(git::tests::) | test(candidate_refs_bind_the_comparison) | test(actions::plan::) | test(cells::repository::actions::) | test(api::actions::tests::) | test(issue_transfer_alarm_publishes) | test(cells::native_tests::) | test(api::integrations::pipelines::github::tests::) | test(buildkite_runs_the_crab_head_and_reports_an_advisory_review) | test(peer_e2e_tests::git_publication::) | test(peer_e2e_tests::fence_requests::)'
```

### Phase 2 — one isolated job through the selected engine

**Dependencies:** Phases 0–1. **Owners:** native driver, CLI/runtime and deployment.

- Add the `runner` process role, explicit engine/profile wiring and health proof.
- Register ActionRun and ActionSandbox/executor on the necessary hosts and route
  execution using Cellar capacity. No separate registration/heartbeat store.
- Exercise shell and bundled JavaScript/composite steps in a source-free
  fixture. Prove pre/post hooks, output files, trusted observation, cancellation,
  deadlines, bounded logs and confirmed destruction.
- Keep step code in the sandbox and provider/check authority on trusted hosts.

The [disposable Linux fixture](../../../crates/crab-server/tests/actions/runsc/main.rs)
now checkpoints outcomes in the trusted parent Cell. It reads the managed
execution directly. A success requires a recorded zero exit and an
acknowledged cursor at the observed output position. Only an infrastructure
failure can close a gap after confirmed provider loss. Results remain
hidden until the same allocation generation has a confirmed deletion
record. After a node restart the fixture read back
identical receipts for the bundled workflow, a shell command exiting 23,
a cancelled child process and a silent command that timed out. Each
receipt includes the original target, cursor and log completeness flag.

The parent arms a two-second Cellar alarm for the silent fixture before
submitting it. A duplicate submit cannot extend the deadline. The alarm
checks the allocation scope and managed state, persists the expiry reason
and cancels the same execution. The test observes Docker stop the workload
before making another Cell request. No output frames are needed. The
fixture has one timed job, synthetic logs and a fixed command list.
The parent saves a permit against the registered executor digest before
opening a child. It binds the original parent incarnation, allocation
generation and execution scope, then fixes the command digest at submission.
An ambiguous open keeps its charge. A capacity refusal also retains
the charge across retries. A permanent pre-submission refusal or a
matching deletion record releases it. A lost retirement
reply can be reconciled from that record before returning the saved result.
The two fixture slots remain local to the trusted parent. The Repository
has a separate durable executor claim. The
[retirement driver](../../../crates/crab-server/src/cells/executor.rs)
runs in the ActionRun alarm and in the live cross-host probe. Partial
cancellation targets only revoked job indexes. Terminal processing checks
all active assignments before releasing the attempt. A missing or newer
generation cannot stand in for the original target. A failed cleanup
retains a retry. The [enrolled server](#signed-media-through-process-restart)
opens children from signed assignments and stores bounded redacted
[job logs](../../../crates/crab-server/docs/checks.md#execution-logs).
The [private runner](#private-runner-qualification) can join after
dispatch. Recovery after runner loss, production release trust and
qualification at the full log budget remain open.

With the shared driver, both planned handoff and abrupt API VM loss
passed in 16.05 and 38.11 seconds on the surviving runner. Both rejected
a stale generation and replayed retirement without changing the deletion
record. An earlier repeat failed at the 10-second open deadline although
the child reached Ready. The surviving host recovered that allocation
and retired it without repeating open. Keep cold placement under pressure
as an open gate.

Keep this phase's source-free fixture isolated. Public project execution remains
closed until Phase 3 installs its machine-grant and checkout boundaries.

**Exit gate:** manual API request produces real streamed output and a durable
success/failure; cancel kills the full workload, reaches confirmed cleanup and
survives an unread reply. No green check is published in this phase.

### Phase 3 — native checkout, job services and retention

**Dependencies:** Phase 2. **Owners:** auth, receive/publication, storage and read.

The [offline checkout probe](#unchanged-node-workflow) exercises the
pinned v4 action's workspace path and credential persistence options.
The planner checks the path after input and matrix expansion and rejects
source and token overrides. The [enrolled profile](../../../crates/crab-server/CELLAR.md#actions-executor-enrollment)
supports a leading checkout at the workspace root or a validated
[relative path](../../../crates/crab-server/docs/checks.md#run-directories).
The Repository authorizes an exact commit in the current ownership
epoch. The server holds transfer admission while producing one pack,
then rechecks authority before launch. By default only the approved tree
reaches the sandbox. No repository credential crosses that boundary.
Larger trees, multiple checkouts, machine grants and their revocation
remain open.

A commit can have 100,000 entries, 64 MiB per file and a 256 MiB pack.
The selection reads the folders of one level together, so neighbouring
folders share a storage request. An earlier version read one folder per
request and refused commits with more than about 500 folders.

With another `fetch-depth` the server plans the pack like a fetch of the same
depth. For the whole history the visibility index already lists every object,
so the selection reads none. A depth of zero also wants the tips of all branches
and tags, never a private root. The runner gets the names, the shallow boundary
and `HEAD` with the pack, because it can ask nobody for them. A history can have
400,000 objects within the same sizes.

The host of the sandbox builds the pack from storage and writes it to the
disk of the job over one container exec. The parent only sends a signed
ticket that names the sandbox, repository, ownership epoch and commit, and
asks again until the pack is there. Sending the pack in chunks through
Cellar took about three GETs and 0.13 seconds per 128 KiB. At most four
signed renewals can cover the wait. A lost reply cannot reset the Repository
sequence. The runner moves the pack into its new repository and asks Git to
index it in place, which verifies every object. The disk must also hold the
worktree, block rounding, index and job outputs. After recording submit
intent, later observations do no Git work.

Local composite actions run without a nested runner. The planner reads their
files from the commit, checks their steps with the inputs of each call and keeps
the files in the plan, so its digest covers them. Their steps then run in place
of the step that uses them. The parent evaluates the inputs before the first of
these steps and the outputs after the last one. In between, the runner keeps the
inputs, step results and status of each open action beside those of the job, in
the same 16 KiB. The [evaluator](../../../crates/crab-server/src/actions/plan/composite.rs)
compares the file in the workspace with the plan before an action starts.

A JavaScript action is one step for its `main` program and one at the end of the
job for its `post` program. Its inputs reach the program as `INPUT_*` variables.
The runner keeps them, the variables of the step and the saved state in memory
for the `post` program, so no later step can change them. An action that never
started has no such record, and its `post` step is skipped. Planning refuses a
`pre` program, because Crab would have to run it before the checkout. None of
the 68 most used actions of a public sample has one.

The planner follows GitHub where a stricter rule refused common workflows. It
accepts YAML aliases, a closing bracket at the indentation of its key, every
filter pattern, `permissions` of a job that replace those of its workflow, and
inputs that only another trigger declares. Secrets, variables and the token are
empty, like names that nobody has set. The preview lists them, so that a
reviewer sees what a workflow expects. Write permissions stay refused.

A `strategy` and `runs-on` can contain any expression over values that are known
before the run. `actions/setup-node` starts the original program in the image
like any JavaScript action, so it takes all inputs. Without a network it finds
only Node 22. Labels other than `ubuntu-latest` and `ubuntu-24.04` need an
approval that names them, because no release promises them for its image.

A survey on 2026-12-24 planned the 312 workflow files of 61 public projects for
a push, a pull request and a manual run with the inputs that it requires. It
treated the definitions of those 68 actions as imported:

| Planner | Files with a supported trigger | Planned for the executor |
| --- | --- | --- |
| Native and local actions | 276 | 0 |
| With composite actions of other repositories | 276 | 5 |
| With JavaScript actions | 276 | 27 |
| With the rules of GitHub above | 265 | 39 |
| With all of setup-node and these expressions | 265 | 44 |
| With approved runner labels | 265 | 49 |

Workflows for pushed tags alone no longer count. The most frequent first reasons
for a refusal are now commits of native actions (96 files) and write permissions
(48). A planned workflow can still fail in a job, for example without a server
that it downloads from.

An action of another repository on the server runs the same way. While
[planning](../../../crates/crab-server/src/actions/imports.rs) an event, the
server resolves its revision to a commit and keeps this commit and the
definition in the plan. A preview reads what its reader can read. Everything else
reads public repositories and the private ones that an approval of the repository
names, and reports any other like a missing one. Before the job starts, the host
of its sandbox checks access again, now with the approval of this run, and writes
the files of the commit beside those of the checkout. The runner unpacks them
outside the workspace. Planning takes 64 of these actions at most. For each
repository it verifies the current refs once, so it sees a tag that has just moved.

The [Git push test](../../../crates/crab-server/src/api/pulls/tests/candidate.rs)
verified that writers cannot create a source ref in the reserved event tree
or block it by creating an ancestor. A neighboring ref succeeded. This
covers the shared server write path. A [protocol test](../../../crates/crab-server/src/git/mod.rs)
checks the listing and fetch roots, including an explicit prefix and a
symbolic HEAD pointing into the reserved tree.

Manual dispatch observes the repository and global GC barriers before
opening the Git view. A temporary read claim retains that view during
planning. Under the plan lease, sorted branch and destination leases,
GC writers, local publication lock and policy lease, the server rechecks
placement, ownership, write access, default branch and both tips. The Repository freezes the
intent and charges quota before publication. This cannot displace a
group or send a start.

Source capture and cleanup take the same repository publication lock
as native Git pushes before acquiring the policy lease. Recovery waits
for the local publisher to finish before inspecting a pending decision.
This avoids competing for an active writer's plan. Storage leases and
the Repository epoch still fence other processes.

The [server publisher](../../../crates/crab-server/src/git/receive/publish.rs)
creates `refs/crab/actions/events/<submission>/source` in one Capsule
transaction. It points to the selected commit, where manual dispatch also
reads the workflow and its local calls. The default branch
only establishes eligibility. The server verifies the create against
the plan receipt and records its transaction ID with the run. A retry
can finish confirmation without resolving a moved branch. A tracked task
drains leases even if the client disconnects. An uncertain capture stays
charged until a Repository alarm settles it. The worker first recovers any
accepted publication. A committed receipt admits the run with its original
request time. Without one, the plan lease proves that no publisher is left,
and the reservation is released unless another decision is pending. The Git
refs survive cancellation and terminal
delivery. Terminal acceptance schedules one durable Repository alarm entry
for 30 days after admission. That alarm ends the hold of the finished run on
its commits. Every run of an event holds the same
[root](../../../crates/crab-server/src/cells/repository/actions/lines.rs), and
the last one to give it up schedules its removal. A bounded worker verifies
the original publication and removes the ref in one fenced transaction.
Retries recover the deletion receipt. The submission identity stays
permanent. A rerun takes over the hold of the previous attempt in the
admission transaction. When that attempt finishes, it schedules the end of
the hold at the original deadline. The worker records a retry before handing
off deletion, so a dropped delivery can retry after one hour.

A transfer moves the workflow registry to the new ownership epoch. Work of the
former owner can no longer start a job, renew its lease or report a result.
Its enrolled runs end as `cancelled` once the jobs in their way have stopped.
A replaced approval ends the runs of the previous one in the same way.
Events without a run give back their refs and queue slots. The worker removes
expired sources, caches and outputs with the current owner's authority,
because the transfer moved their storage claims as well.

A deletion gives the repository a new epoch that nobody owns. Each executor
host stops driving its jobs once its catalog lists the deletion, so their
leases end. A deleted repository refuses Git publications, so its pending
events, requests and source removals cannot finish. The worker reports the
deletion, and the Repository Cell stops waking for this work. A restore keeps
the epoch and resumes the work as after a transfer. If that report is lost, the
next Git publication or approved pull request event repeats it. Logs, artifacts
and caches need no publication and expire on schedule.

A [storage fixture](../../../crates/crab-server/src/git/receive/tests/faults.rs)
publishes independent orphan histories for source and definition in one
Capsule transaction with no user branch. It checks the exact ref edits
in the plan receipt, forces a logical checkpoint, previews GC beyond
the grace period and reads both files through the storage handle.
Current and cached server readers must reject both hidden names and SHAs.
This covers Git only. Xet and LFS data, physical repack, destructive GC
and release after the last reference remain open.

The [cache workflow](../../../crates/crab-server/tests/actions/cache.yml)
uses the [v4 restore contract](https://raw.githubusercontent.com/actions/cache/v4/src/restoreImpl.ts)
and [success-only post step](https://raw.githubusercontent.com/actions/cache/v4/action.yml).
The [standalone restore](https://raw.githubusercontent.com/actions/cache/v4/restore/action.yml)
also returns the requested key and, on a hit, the actual matched key.
It never schedules a post step. The [standalone save](https://raw.githubusercontent.com/actions/cache/v4/save/action.yml)
captures bytes at the selected step. Crab waits for signed job success
before publishing even an explicit save. A failed job cannot populate
a subsequent job's cache.

Pull requests and merge groups read what pushes to their base branch saved, in
GitHub's order of matches. They cannot write there. GitHub lets a pull request
save for its own later commits. Crab does not, because an earlier commit could
then influence the required check of a clean one.

The parent freezes the hit or miss in ActionRun storage before delivery.
The [repository index](../../../crates/crab-server/src/cells/repository/actions/cache.rs)
charges concurrent reservations before PUT. Only the signed successful
job transaction can publish a cache ID. The repository records recency
and protects each selected object through the reader's dispatch deadline.
The attempt releases its local quota records after retirement delivery.
Only the repository can collect caches across attempts.

The first reservation creates a bounded SQLite index. The shared alarm
selects expired, abandoned or least recently used eligible entries and
commits a retry before crossing the storage boundary. The
[output worker](../../../crates/crab-server/src/server/management/action_sources.rs)
rechecks the repository and owner epoch, deletes the exact key and releases
billing before acknowledging collection. An uncertain reply retains quota
and reschedules the same key after 60 seconds. Pending deletes count against
hard limits, but do not trigger extra evictions.

The parent reads metadata in batches of 128 files, sharing the entry byte
budget. For more than 128 files it stages an offset table in the sandbox
and includes the table's SHA-256 in the step instruction. This keeps the
resume frame bounded and lets the runner verify paths before extraction.
The private home for `~/` cache paths is a sibling of the workspace and
temporary directory, separate from the lease and step files.

The private cache format includes the low nine permission bits in the ZIP
and verified offset table. The collector applies these bits to the open
file before renaming it into place. Artifact uploads always use `0644`.
The cache version changes with this format, so old entries miss and expire
under their original collection schedule.

Cache payload budget per step, excluding Cellar metadata and retries:
a miss or lookup needs no object requests. A restore reads one verified
ZIP with one GET. A save uses one conditional PUT plus up to two GET or
HEAD requests for storage accounting. Cleanup targets one exact key per
reservation. No object LIST or idle polling. See the
[cache limits](../../../crates/crab-server/docs/checks.md#dependency-caches).
The shared storage test measured one PUT and one GET for a 105-byte ZIP
and one GET to restore it. Both paths issued zero LIST and HEAD requests.

Before standalone saves and mode preservation, the ignored Linux test
`api::actions::tests::cache_saves_after_success_and_restores_across_jobs_and_attempts`
passed in 154.29 seconds on ARM64 with Cellar 0.3.0 and gVisor
`release-20261207.4`. A signed HTTP dispatch and retained rerun each ran
two isolated jobs. The consumer verified 1,024 files in `~/.npm`, including
a hidden marker and 300,000 binary bytes. It checked an exact lookup
without extraction, a required miss for a different path, prefix restore
and immutable reuse on rerun. Only the named artifact appeared in each
attempt. Three [disk pressure trials](#http-dispatch-through-a-linux-sandbox)
passed. Container, network and volume inventories returned to baseline
after every run.

| Test seconds | Completed syncs | I/O PSI some |
| --- | --- | --- |
| 162.22 | 4,553 | 13.0% |
| 162.99 | 3,229 | 25.9% |
| 172.03 | 3,618 | 27.3% |

The expanded fixture saves a tool with mode `0751`, overwrites the
original and executes the saved version in a second job. A restore-only
miss must still miss on rerun. The companion artifact test gave an
executable input to the public upload and verified a non-executable
download in 68.62 seconds.

The first expanded trial returned HTTP 503 at 39.51 seconds. Cellar
0.3.0 fenced its test node after eight ambiguous lease renewals. Guest
I/O stalls covered 32.32 seconds. The failed harness left a stopped
sandbox and two empty bridges. The operator checked the immutable IDs
against the trial inventory and removed those three resources. This
does not establish automatic cleanup after fencing.

The unchanged ARM64 binary passed in 203.34 seconds. Three more runs
with the pressure writer passed with unchanged Docker inventories.

| Test seconds | Completed syncs | I/O PSI some |
| --- | --- | --- |
| 202.10 | 7,028 | 5.2% |
| 215.07 | 5,690 | 19.0% |
| 240.44 | 5,444 | 23.1% |

The [repository tests](../../../crates/crab-server/src/cells/repository/actions/cache_tests.rs)
fill both quota limits using metadata. The lost-reply test issues two
DELETEs and zero LISTs, preserves the same ID in a different attempt and
keeps the reservation charged until the second response. Its retry delay
is five seconds. Larger payloads and sustained production-scale eviction
remain open.

The [native artifact fixture](../../../crates/crab-server/tests/actions/artifacts.yml)
uses v4 upload and download tags across two isolated jobs. The
[parent](../../../crates/crab-server/src/cells/application/artifact_transfer.rs)
checks the permit and lease, builds a deterministic stored ZIP and
verifies its digest on read. The [ActionRun ledger](../../../crates/crab-server/src/cells/action_artifacts.rs)
reserves a name and bytes before PUT. Only sealed, unexpired records
appear in the [run view](../../../crates/crab-server/docs/checks.md#workflow-artifacts).

On a disposable ARM64 Linux host running Cellar 0.2.4 and gVisor, two
signed HTTP runs finished in 61 and 57 seconds. Both restored a nested
file and 300,000 bytes in a fresh job, excluded a hidden file, rejected
a duplicate upload and served a digest-verified ZIP only to the authorized
client. The initial 128 KiB read request was refused before guest execution.
Keep upload reads within Cellar's 64 KiB output limit.

The [alarm tests](../../../crates/crab-server/src/cells/application/action_output_tests.rs)
advance the transaction clock to check retries and independent deadlines.
The [storage tests](../../../crates/crab-server/src/cells/application/artifact_transfer_tests.rs)
verify exact-key deletion and owner fencing. Cellar reported missing
wake sources during shutdown. Exercise billing and ownership transfer
before widening the limits or enabling this for untrusted jobs.

The [rerun fixture](../../../crates/crab-server/tests/actions/artifact-rerun.yml)
checks out the original commit under `project/src` after branch movement.
The build inherits that directory, then a step returns to the workspace
root and checks `hashFiles`. Each attempt produces a ZIP named `bundle`
with an attempt-specific note. The second job uses its own default
directory to check the restored note. The upload step returns a link
pinned to the producing attempt. Download both ZIPs and check that
swapping their attempt numbers returns 404 before reading either object.

Set `retention-days` from the attempt number. Check the one-day and
two-day upload deadlines against the actual trial window. See
[artifact expiry after restart](#artifact-expiry-after-restart) for
the installed process test.

The HTTP harness starts the serving node's output worker. Before either
download, the test requires a log purge receipt for every job on both
attempts. With the 12-second test log lifetime, those receipts must
coexist with the longer-lived artifacts and the retained run history.

On Linux ARM64 with Cellar 0.2.4 and gVisor, the signed rerun passed
in 123.94 seconds. The pressure trial took 101.67 seconds with 3,543
syncs (232,194,048 bytes) and 1.4% guest I/O stall time. Each trial
used four fresh sandboxes and logged eight missing wake-source warnings.
Cellar reported two unsuccessful node lease attempts in the first trial.
Each authorized ZIP download measured four or five GETs, three HEADs
and two or three PUTs including concurrent metadata, with 301,403–301,492
bytes read and 189–289 written. No range reads, LISTs or DELETEs were
recorded during the downloads.

The original and run identity fixtures passed on the same binary in
68.50 and 68.40 seconds. All 12 observed sandboxes ran as 65534:65534
on internal networks with two CPUs, 4 GiB memory, zero swap and 1,024
PIDs. Each trial restored the original container and network inventory
and removed the observed cgroups. See [artifact expiry after
restart](#artifact-expiry-after-restart) for the separate storage trial.
Catalog rotation and sustained heavy pressure remain open.

The [run identity fixture](../../../crates/crab-server/tests/actions/artifact-context.yml)
combines the common corpus inputs. The ActionRun binds decimal run and
attempt IDs to a copy of the approved plan for step and output evaluation.
The executor passes the same strings to the shell. Each job gets a fresh
temporary directory. The parent [selects paths](../../../crates/crab-server/src/actions/plan/artifact.rs)
from a bounded inventory before requesting file data. The signed Linux
ARM64 trial passed in 66.09 seconds on Cellar 0.2.4 and gVisor. The
producer rejected a path derived from a step output that targeted the
lease file. The consumer restored two files and excluded the hidden file,
an unrelated file and a sibling matched by an exclusion.

The authorized HTTP download measured five GETs, three HEADs and three
PUTs with 301,495 bytes read and 286 written. The original fixture on
the same binary measured four GETs, three HEADs and two PUTs with
301,394 bytes read and 187 written. Both counts include concurrent
metadata work. Neither recorded a range read, LIST or DELETE. Selection
uses a sandbox inventory and a digest request before 64 KiB reads.
It adds no per-file object requests.

- Extend capture to pull requests and reconcile pending publications.
  Account for each remaining reference before expiry. Cover hosted
  Git/browser/S3/SDK namespace paths and document direct-storage exclusions.
- Add attempt-scoped read-only checkout and private host output authority. Keep existing tokens
  unchanged; revoke on cancellation, ownership/policy change and expiry.
- Run checkout at the declared step. Bind the exact SHA and PR merge parents,
  verify HEAD and qualify post-job credential retirement.
- Deliver the independently installable catalog, Ubuntu images, Node tools,
  job contexts, read-only identity, broader artifact support and
  production-scale cache services. Qualify the section 4 action set with all
  GitHub access denied, including a cold setup and an upgrade.
- Release retention and admission only through the recorded cleanup ordering.

**Exit gate:** manual dispatch of an unchanged private workflow checks out
the selected revision, runs tests, restores a cache and transfers an artifact
between jobs. Unrelated fetch/push fails. Branch changes, catalog updates,
GC and compaction cannot change retained inputs. Revocation and log probes pass.

### Phase 4 — native checks, push/PR triggers and browser runs

**Dependencies:** Phase 3. **Owners:** publication/PR writers, native checks,
API/UI, settings and schema preparation.

The [Actions tab](../../../packages/ui/src/features/actions/index.tsx)
supports default-branch submissions, trigger history, dependency lists,
writer log pages and cancellation. Writers can preview a manual dispatch,
push, pull request or merge group against the displayed default-branch definition.
Changing the event or its inputs invalidates the preview. Only manual
dispatch creates a submission from the browser.

The [input controls](../../../packages/ui/src/features/actions/inputs.tsx)
use the [planner's declarations](../../../crates/crab-server/src/actions/plan/inputs.rs)
for strings, numbers, booleans and choices. Discovery parses the writer's
existing snapshot off the async worker. It reads at most 32 files and
1 MiB of source with no extra object-store requests. Unedited defaults
resolve on the server. A manual input with no type defaults to a string.
Reusable workflows still require explicit types.

The [embedded server](../../../crates/crab-server/src/assets.rs) serves
both the Actions overview and individual run links on reload. To verify,
build the UI, install `agent-browser` with Chromium and run this from
the repository root.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored only \
  -E 'test(embedded_browser_dispatches_typed_inputs_at_the_previewed_commit)'
```

The [browser test](../../../crates/crab-server/src/api/actions_tests.rs)
pushes a private workflow, signs in and previews all four input types.
Preview must leave history empty. The browser drops the accepted response,
clears session storage and reloads. Checking the saved ID must open the
one queued run at the pushed commit. Follow **Needed by** to the blocked
job and **Needs** back to its prerequisite. Cancel and rerun must show a
second attempt at that commit and preserve the first result. Execution remains disabled in
this test.

[Reruns](../../../crates/crab-server/docs/checks.md#rerun-or-cancel-a-workflow)
require the delivering ActionRun to acknowledge the terminal receipt.
The [Repository mutation](../../../crates/crab-server/src/cells/repository/actions/rerun.rs)
checks retirement, retained source, authority and the expected attempt
before archiving the terminal row and queuing the original plan together.
The new attempt uses its own ActionRun, executor receipts, logs and artifacts.
Expiry stays with the latest attempt and covers the shared source.
The browser saves the rerun UUID per account, repository, run and attempt
in tab session storage. It clears the ID only after matching the returned
repository, run and next attempt. A reload never sends a request on its own.

Each fresh rerun reads the submission, the attempt and its immutable plan,
then submits one Repository command under the usual policy lease. It adds
one archive row and one submission receipt per accepted attempt. Reading
a previous attempt adds one keyed row lookup. Neither path scans Git files
or adds idle polls. Execution and output storage are charged per attempt.

A push, pull request or queue candidate run can repeat while it still owns
its check. The command rereads the check slot and, for a pull request or
candidate, the open pull and its selected event. It moves the event's receipt
to the new attempt and keeps the original binding, so the merge gate and queue
cancellation follow the new result. These are keyed Cell reads with no object
requests. The [Cell tests](../../../crates/crab-server/src/cells/repository/actions/tests.rs)
repeat all three kinds on a native Cell and check each refusal. They start no
sandbox, so repeated automatic attempts still need a signed Linux trial.

The [dispatch journal](../../../packages/ui/src/features/actions/dispatch.ts)
keeps one unresolved request per account, repository ID and workflow path
in tab session storage. It stores the original request body (up to 16 KiB)
before dispatch. A reload restores the form even when discovery no longer
lists the file. Recovery adds no polling or object-store requests. Each
explicit retry sends one dispatch with current credentials and the original
submission ID. The browser checks repository, event, path, commit and run
ID before accepting a receipt. A refusal on retry leaves the request intact.

Cross-tab recovery persists only the submission UUID under a hash of the
account and repository. Separate keys keep simultaneous submissions from
overwriting one another. **Check submission** makes one authenticated
[receipt lookup](../../../crates/crab-server/src/api/actions.rs) for the
original writer. It reads one keyed Repository document at any repository
size. It adds no Git reads, scans, writes or idle requests. A reservation
has no receipt until admission commits. A missing or mismatched response
leaves the ID in place. Only the original tab can resend the body.

On 2026-12-21 the embedded browser passed the lost-response trial on
macOS with local OIDC and native Cells. The HTTP test read the original
dispatch and rerun receipts after a branch move. Together the two lookups
cost six GETs, four HEADs and 2,392 bytes read, including authorization.
There were no ranges, LISTs, PUTs or DELETEs. This is a warm local
measurement. Repeat it against fleet storage before sizing production.

History reads up to 21 ledger records
in one Repository operation. Terminal status travels with the existing
retirement receipt. No new object-store requests or per-run lookups are
needed to list history. The browser refreshes active history every ten
seconds and active detail or an empty live log page every three seconds.
Before the first flush, repeated 404 responses use the same polling
interval. Discovery is independent of polling. Run IDs and pagination use the
existing UUIDv7 admission index. See the [API](../../../crates/crab-server/docs/checks.md#browse-native-runs).

The job details let users follow the dependency graph in either direction.
The browser derives the direct edges from the displayed attempt’s job list.
Changing jobs resets the log cursor and focuses the selected job heading.
There is no separate graph request.

The [log viewer](../../../packages/ui/src/features/actions/logs.tsx)
lets a writer follow the selected job. It reads each next cursor in order,
retaining only the preceding page while waiting. At most 64 populated
pages exist per job. Waiting adds up to 20 reads per visible minute.
Pausing reads the displayed page again. Losing the active claim triggers
a final refresh. The browser stops polling at expiry, completion or
retirement. Each request uses the existing authorized Repository and
ActionRun reads. It adds no Git object lookups or background scans.

[Trusted branch pushes](../../../crates/crab-server/docs/checks.md#trusted-branch-pushes)
opt in through an expiring signed approval. Every publication that moves
the branch is captured, including a merge by hand, auto-merge or the
queue. Only imports and mirror syncs are not. The publication decision
reserves one queue slot for each approved workflow. The immutable Git plan and
full ref determine the event ID. After workflow identity tracking, deleting the
publication decision records the planning task under the same Repository
transaction. Concurrent pushes to several branches can share a decision. Each
event then follows the transaction of its own branch. If the queue is full, a
shared decision completes and only the run is lost, because a refusal would
reject the other pushes too.

A lost wake retries after 30 seconds. Each planning attempt checks the
receipt, reads the pushed commit and discovers workflows within the normal
Git read budgets. All workflows of an event share these
reads and one admission transaction, which gives each its own run or reason.
Idle repositories incur no additional object-store polling. A rejected plan
releases its slot at once. Admitted runs use ordinary source expiry.

A push event needs no private root while its branch reaches its commit.
The Repository Cell counts the pending events and retained runs of each
branch as one [line](../../../crates/crab-server/src/cells/repository/actions/lines.rs).
A publication that rewrites or deletes a branch with a line creates one
root at the previous tip in its own Capsule transaction. That closes the
line, and the next event starts another. A worker removes the root after the
last event of its line has ended and the retention of its runs is over.

A publisher reads the list of these branches before it takes its leases. Of all
servers, only the owner of the Repository Cell can publish. Until it does, no
event can join another branch than the approved one, so that branch always
counts as listed. The planner creates the root only if the new commits do not
reach the previous tip, and does not validate that published tip again. A root
that no event needs is removed again. If that fails, the Cell retries hourly,
as for the source of a run. A [direct writer](#trigger-transport-boundary)
bypasses all of this and creates no root.

A full queue refuses a Git push or file edit before Crab stores its pack,
and its author sees the reason. The decision checks the queue again. A
refusal there releases the garbage collection pins of the publication. Its
author only learns that the push could not finish and sees the reason on a
retry. Other commands store their result before they publish, so a refusal
would leave a merge that nobody can finish. Neither check stops them. If the
queue is full, the event records `queue_full` and gives its slot back. A
missing approval refuses no push, because only its plan can show that.

A repository from before native Actions needs its state prepared by an
operator. Until then, updates of the approved branch complete without an
event and the server logs a warning. No writer could repair a refusal.

On 2026-12-22 a local test merged four one-file pull requests through HTTP
into an in-memory store. Two went into the approved branch and two into
another one. The averages count from the merge request until four seconds
after the merge or, for the approved branch, after the end of its run. That
includes the test's polling, at three GETs and two HEADs per poll. The run
had one skipped job. Four idle seconds made no requests.

| Merged into | GET (range subset) | HEAD | PUT | LIST | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Another branch | 316 (145) | 19 | 58 | 20 | 2 | 374,701 | 37,299 |
| The approved branch | 514 (271) | 25 | 58 | 24 | 2 | 656,468 | 39,696 |

Each merge into the approved branch may use at most 2,048 combined GETs and
HEADs, 160 PUTs, 64 LISTs and 16 DELETEs until its run has ended.

Creating a ref stores the complete object list of its commit, about 24 bytes
per object. A push event creates none. One commit pushed to the approved
branch, onto a local history of 9,005 objects, wrote a capsule of 8,960
bytes. With a private root per event it took 229,296 bytes. Pull request
events, queue candidates and manual runs still create a root each. At ten
million objects every one of them would write about 240 MB. Repositories of
that size need a different design for them first.

A rewrite can retain the old history until the last run of the old line
expires. New branch creation reuses the verified graph to record the first
previously visible parent or an empty tree for a root. No additional object
reads are needed to identify the boundary.

Only matching branches with `paths` or `paths-ignore` spend a comparison
budget. Per planning attempt the limits are 512 storage requests, 64 MiB
fetched, 128 MiB inflated, 2 MiB response and 2,048 entries. The worker
compares the immutable endpoints, including both sides of a file/directory
replacement. It requires a complete set of at most 300 UTF-8 file names.
An unknown base or an incomplete comparison cannot authorize a run.
Storage failures retry through the planning queue.

An offline sample of Crab's 500 first-parent transitions ending at
`597ebd5f1b15f91fd0ae3013d90e4efc93770661` had a median of 11 changed
paths, a 95th percentile of 152 and a maximum of 2,421. Fifteen exceeded
the 300-path limit. Count NUL-separated names for each adjacent pair
using `git diff-tree --no-commit-id -r --name-only -z --no-renames`.
These are commit transitions. A push can span several commits, and this
count does not measure storage requests or workflow eligibility.

At that revision, nine workflows within the 64 KiB file limit used push
path filters. The largest, `pb-provider-qualification.yml`, listed 107
patterns with seven wildcards. Each filter now allows 256 ordered
patterns, including up to 64 wildcard patterns. Exact names use string
comparisons. Passing this filter does not qualify the workflow's actions,
runner labels or credentials.

#### Testing on PR creation and updates

[PR opening approvals](../../../crates/crab-server/docs/checks.md#pull-request-openings)
can share a signed branch policy with pushes. Each event requires
explicit opt-in and a separate plan digest. Manual execution remains
separate. With updates enabled, a matching base push can reserve a push
run and refresh each eligible PR. Charge one push capture plus the
existing PR refresh and per-comparison costs. The policy check uses
the loaded approval and adds no storage requests or idle polling.

On 2026-12-21 three Linux ARM64 trials of the
[combined workflow](../../../crates/crab-server/src/api/actions_tests.rs)
each ran four gVisor jobs through HTTP and Git, including one trial
after a VM restart. From token setup completion through shutdown, the
in-memory store saw 1,750–1,853 GETs (551–596 range reads), 116–120
HEADs, 417 PUTs, 121–129 LISTs and 20 DELETEs per trial. Reads stayed
below 2.1 MiB and writes below 201 KiB. An earlier attempt failed
during account audit reconciliation before execution.

The Repository transaction reserves one queue slot for each approved workflow
and records the same-repository comparison on creation, including drafts.
All of these workflows test the same private merge. A duplicate create receipt
returns before reservation. No browser, external webhook or GitHub request
drives planning. One alarm per repository retries a lost hint after 30 seconds.

A signed `include_updates` opt-in extends the PR approval. Reopening
captures the current comparison under the Git leases used by single,
comment and bulk state changes. Branch switches and retargets use the
comparison from the same PR transaction. The public Git decision
[records the affected PRs](../../../crates/crab-server/src/cells/repository/actions/refresh.rs)
before ref visibility. The retirement transaction hands off work after
materialization, including on repair. Private test merges never feed
back into this trigger.

A head push uses an open-PR index per changed branch, considering at
most 100 matches per name and reserving at most 100 local PRs per push.
A base push records the highest open PR number in the same decision.
Its worker visits at most 16 open PRs per page, reading the base and
selected heads from one Git view. No per-PR object lookup is needed
to discover candidates. The normal merge and path checks follow for
each candidate. A newer base replaces the sweep. Later head and reopen
reservations mark their PR as covered. Replaying an old page cannot
advance a newer cursor. An atomic push changing both sides uses only
the base sweep. Crab maps base changes to `synchronize` for workflows
that opt in, with path filters still relative to the merge base.

The [worker](../../../crates/crab-server/src/server/management/action_pulls.rs)
calls the ordinary merge builder with two parents and a deterministic
message, identity and timestamp. Under the plan and ref leases it rechecks
both tips and the default branch. The [Repository owner](../../../crates/crab-server/src/cells/repository/actions/pull.rs)
freezes the generated SHA before the internal Git publication. Recovery
can resolve the matching receipt after either branch moves. Publication
retains the merge under a private source ref. Discovery reads both the
merge and the target. Every workflow used by the plan must have identical
bytes on the target and match the signed plan. A path filter adds a
bounded three-dot comparison. Admission rechecks that the PR is open with
the same branches and no newer event, the owner approval and the default
workflow identity. It does not compare the PR version. Title and review
edits advance that version without reserving another event. If a tip moved
before the merge SHA was frozen, the newest event takes the tips its worker
finds and retries at once. A head push can otherwise record a base that an
overlapping push replaces. A refresh that finds a pending merge drops the
old event, and abandoning that merge reserves a new one. Refusal after
capture records deletion intent before releasing the reservation through a
confirmed Git removal. Admitted runs follow ordinary source expiry.

This policy trusts every same-repository branch writer. A check on the
proposed head identifies the tested merge and both parents. Its display
name has no merge authority. Required workflow policy uses the UUID and
the current comparison as described below.
A full queue skips direct PR events. The skipped event still replaces the
old result. A base sweep retries the page after 30 seconds and skips
candidates it already reserved. It covers events that a full queue skipped.
The command that refuses an event also [stores its reason](../../../crates/crab-server/src/cells/repository/actions/skips.rs)
in the Repository Cell. The merge panel shows that reason for a required
workflow. The log keeps 50 pushes and the latest reason for each of 50 PRs,
so a base sweep that refuses many PRs cannot displace a push. A refusal adds
a bounded local page read and one write, with no object request.

The Linux ARM64 trial on Cellar 0.2.3 used disposable signing keys,
offline gVisor images, real HTTP Git and an in-memory Git provider.
Five PRs were submitted twice each. A conflict, edited workflow, path
mismatch and moved head left no runs, pending reservations or private
refs. The matching PR had diverged from the base. The trial interrupted
the worker immediately after publishing the private refs and confirmed
that history was still empty. The alarm recovered the original merge SHA
and the worker accepted a late replay without duplicating the run.

Six sandboxes verified both parents in each shallow commit, the
base-only file, the proposal, event activity, logical PR ref and checkout
SHA. After observing the opening check, redacted logs and source expiry,
the test advanced the head, closed the PR, pushed again while closed,
reopened and advanced the base. The reopened run used the latest head.
The base refresh updated that head's check, keeping four runs in history.
Adding a required workflow blocked the old result and scheduled a
fifth run on the same tips. Its check reached version 9. Changing the
workflow and posting a successful status with the same name left the
base unchanged after a rejected merge. Restoring the approved file
produced a sixth run. The merge succeeded and the Git tip matched the
published PR record. The complete trial took 115.11 seconds.

| Portion | GET (range subset) | HEAD | PUT | LIST | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Five openings and rejection recovery | 4,362 (1,739) | 308 | 834 | 230 | 30 | 5,475,544 | 395,745 |
| Updates, close and reopen | 4,937 (2,690) | 147 | 410 | 126 | 18 | 7,238,757 | 201,394 |
| Policy change, blocked and accepted merges, shutdown | 6,689 (3,490) | 156 | 453 | 139 | 18 | 11,465,516 | 391,000 |

The first two portions each allow 6,144 combined GETs and HEADs and
384 LISTs. The third allows 8,192 combined GETs and HEADs and 512 LISTs.
Each portion allows 1,536 PUTs, 576 DELETEs, 64 MiB read and 16 MiB written.
All six cgroups reported two CPUs, 4 GiB RAM, zero swap and 1,024 PIDs.
Cellar emitted 14 wake-source warnings. Git projection reconciliation
was deferred once on cancellation. The operator confirmed container
and cgroup removal and removed two empty bridges. This trial did not
cover host or storage loss. A separate Repository Cell test prepared
the indexes with an existing queue, paged 17 open records, skipped a
fork and a superseding reservation, and rejected a stale page response.

#### Required PR workflows

Exact branch protection and repository branch rulesets merge distinct
workflow UUIDs. Organization rules cannot bind a repository-local ID.
A native requirement edit rotates a Repository revision and starts the
bounded PR refresh for the signed branch. The previous result loses
eligibility in that transaction. Reopen and route changes invalidate the
last event even when no new event can be admitted.
Each server reports one digest of its current approvals for pull request updates
when it starts and when the digest changes, also because one expires. The
Repository starts the same refresh unless its last one used that digest. A new
approval of one workflow therefore tests the others again too. A renewed one
does not, because the digest leaves out the expiry. While the owner of the Cell
still has the former approvals, the server logs a warning and repeats the report
every 30 seconds. It compares digests in memory, so an unchanged one costs no
request.

The same report carries a digest of the current approvals for pushes. The
Repository keeps the last push that it skipped as `unapproved`, with the digest
of that time. Another digest plans it again under its own event ID, so it still
gets one run per workflow at most. It has to be the head of the trusted branch
in the same ownership epoch, because publishers keep the replaced commits of
that branch only. A push that rewrote the branch is not kept, because nothing
retains the commit that it would be compared with.

The [selection owner](../../../crates/crab-server/src/cells/repository/actions/gate.rs)
resolves the latest reservation, immutable submission and matching run,
current registry identity, active signed plan and native check owner.
The signed plan covers definition bytes, local calls and catalog pins.
The Repository snapshot also covers named and provider checks. Each
native evaluation adds a single selected-ref Git view across all UUIDs,
independent of unrelated PRs and commits. It compares both Git publication
transactions with the worker's leased observation. The merge reservation
itself advances the PR version, so the snapshot verifies the caller's
current PR record and the event comparison separately. Ordinary merge
publication repeats the evaluation under the existing leases.

The native PR result has no authority for an exact candidate. Phase 5
requires a distinct signed plan for the same workflow. Additional workflow
IDs and manually prepared candidates fail closed.

#### Advisory checks on branch pushes

The [native check owner](../../../crates/crab-server/src/cells/repository/checks/native.rs)
reserves the canonical check in the same Repository transaction as the
approved push run and start outbox. The first executor claim marks the
check in progress. The Repository retirement receipt publishes the
terminal version only after all executor claims are gone. Success also
requires a live approval, a continuous workflow identity and no cancellation.
The check links to the run. Job details and logs remain in Actions.

One slot binds the repository, owner epoch, workflow UUID, ref, tested
commit, plan digest and signed enrollment. A fresh admission for the
same target resets that slot and changes its owning run UUID. Late
executor and terminal receipts cannot overwrite a newer attempt. The
100-check limit is shared with ordinary reporters. If no slot remains,
the Repository records `check_limit`, releases the queue charge and
schedules source expiry without creating a start outbox.

Each new target adds one lookup key in the Repository and typically three
check versions. Existing rollups and check webhooks update with those
versions. No additional Git snapshot or object-store poll is needed.
The Checks tab links to the owner through `actions_run_id`. A matching
head SHA can display the result on a pull request. The native issuer
remains outside name-only and external-provider requirements.

#### Complete change on a minimum-size server

On 2026-12-23 an ARM64 release build ran complete changes with stock Git
on an Ubuntu 24.04 VM with 6 CPUs and 14 GiB. The server had the
documented minimum of one job slot, a 6,400 MiB cgroup and 27 resident
Cells. It used Cellar 0.3.0, test-signed media, gVisor
release-20261207.4 and a RustFS instance outside the VM. The build has
the product code of `958124a908b`.

Two small Node projects used the unchanged
[section 4 workflow](../../../crates/crab-server/tests/actions/node.yml),
one of them with a local dependency.

1. The first push started a run, which passed and published its check.
2. A pull request with a failing test got its own run. The required
   workflow then refused the merge with HTTP 409.
3. The fix got a run of its new test merge, which passed.
4. The merge commit had both parents, and its push run passed.
5. After a server restart, all five runs, their logs and the merge were
   still there. The jobs had added no public ref, and all five sandboxes
   were gone.

| Trial | Push run ended after | Pull request run listed after |
| --- | ---: | ---: |
| Project with a local dependency | 9.6 s | 0.5 s |
| Project without dependencies | 13.1 s | 1.2 s |
| Counted push without a pull request | 12.8 s | |

The counted trial includes the polling of the test client. Cell ownership
reads caused 236 of the GETs.

| Period | GET | HEAD | PUT | LIST | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| One push and its run, 15.8 s | 450 | 6 | 206 | 48 | 30 | 504,464 | 781,609 |
| No requests, but indexing of the first push, 31.3 s | 99 | 6 | 48 | 35 | 0 | 164,287 | 150,003 |

Thirteen more workflows covered one kind of behavior each. The first
build failed several of them, because a full server unloaded the Cell of
a running sandbox and so destroyed the sandbox. Keeping that Cell loaded
fixed this. Then twelve cases passed. The log case failed one check. Its job
reached the time limit and ended `cancelled` as expected. Its log lacked
the reason, because the server had unloaded the run just before.

| Area | Passed |
| --- | --- |
| Steps and language | Conditions, outputs, matrices, reusable workflows, path filters, inputs, links in a checkout |
| Merge gate | Failed, cancelled, skipped and expired checks refuse the merge. A successful rerun allows it. |
| Concurrency | A newer push replaces the older runs of its group. One sandbox runs at a time. |
| Files | Cache miss and hit across attempts, artifacts between jobs |
| Lost jobs | Memory, disk, process and time limits and a killed runner. The log names the cause or shows the cleanup step. |
| Operation | A restart during a job, a replaced approval and a job of 330 seconds |
| Boundaries | No network, cloud metadata, Docker socket or server secrets in a job |

The [process test](#signed-media-through-process-restart) ran on the same
build with one fault per trial. Each trial replayed the logs and artifact
of its completed run after a restart and left no container.

| Fault | Observed result | Elapsed |
| --- | --- | ---: |
| None | Both jobs replayed | 87 s |
| Rerun, then a restart without local data | All four jobs replayed | 84 s |
| Server killed during a job | The job failed and named the lost sandbox. A new run passed. | 102 s |
| `runsc` missing for 11 s | The same attempt completed | 107 s |
| Cancellation while `runsc` was missing | The claim was released. A new run passed. | 91 s |
| `runsc` missing for longer than the lease | The job failed and named the missing capacity. A new run passed. | 131 s |
| Storage offline for 65 s | The node fenced itself and stopped the sandbox. After the restart by its supervisor a new run passed. | 188 s, 195 s |
| Separate runner joined 8 s after the claim | The same claim waited. Both jobs passed. | 66 s |
| Cancellation through a separate API | The claim was released. A new run passed. | 66 s |
| Separate runner killed during a job | The job failed and named the lost sandbox. A new run passed on the restarted runner. | 90 s |
| Two jobs at once, 11,520 MiB | Both commands overlapped | 139 s |
| Heavy disk writes while two jobs start, 11,520 MiB | Both sandboxes started after 23.4 s, and their commands overlapped | 180 s |
| Server killed with two jobs running, 11,520 MiB | Both jobs failed and named the lost sandbox. A new run passed. | 169 s |

In the storage trial the node fenced itself 9.4 s after the cut, but the
process exited only after 17.4 s and 31.0 s in two runs. The shutdown waits
for storage requests of the server, and these retry up to ten times. The
supervisor cannot start a replacement before that.

These trials cover one host, one storage provider and test-signed media.

#### Signed branch qualification

On Linux ARM64 with Cellar 0.2.3, signed branch approvals were exercised
with a real Git client, HTTP server, in-memory Git storage and offline
gVisor images. The push trial discarded the first worker notification
and rejected an attempt to reuse the pending event ID for manual dispatch.
The alarm recovered the event without another push. Two eligible commits
printed distinct file contents from their respective checkouts. Changing
the workflow produced no run and all three private refs were removed.
Each filtered trial also pushed two commits together. The second reverted
the first commit's edit to `message` and added `docs/readme`. Both
`paths: [message]` and `paths-ignore: ['docs/**']` skipped that push.
The manual trial used a separate signed scope. Two commits ran and the
changed plan stayed ineligible until cancelled.

For each eligible push the check API reported the tested commit,
`crab_actions` provider and owning run. Terminal success was version 3.
The named requirement lookup returned no matching manual check. Neither
manual runs nor rejected pushes published a check.

The automatic test then attempted to rewind the branch. Git rejected
the rewrite until the test installed an explicit allow rule in the
disposable repository. Republishing the old commit produced version 6
under the same check number with a different run ID. On another commit,
100 same-name reports submitted by a writer exhausted the slots. The
Actions API returned `check_limit` with no jobs and the first check page
stayed unchanged. Removing an input produced `failure`. During a slow job
after checkout, the writer's attempt to publish success returned HTTP 403.
Cancellation returned HTTP 202. Both completed runs reported no executor
claims and the latter check concluded `cancelled`.

The automatic test including the extra cases took 105.93 s, the manual
test 31.05 s and the two filtered trials together 131.04 s.
The first four rows include two executions each, polling and any
rejected-event cleanup. The last row includes the rewrite, 100 public
reports, saturation and the two unsuccessful executions. The automatic
row includes teardown.

| Trial | GET (range subset) | HEAD | PUT | LIST | DELETE | Read bytes | Written bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Automatic, 3 pushes | 1,182 (265) | 118 | 344 | 97 | 12 | 1,444,406 | 172,190 |
| Manual, 3 pushes | 828 (251) | 82 | 258 | 71 | 0 | 772,032 | 138,482 |
| `paths`, 4 pushes | 1,624 (395) | 141 | 443 | 122 | 16 | 2,672,684 | 294,990 |
| `paths-ignore`, 4 pushes | 1,591 (361) | 141 | 444 | 122 | 16 | 2,639,923 | 295,001 |
| Additional check lifecycle trial | 8,764 (3,779) | 264 | 525 | 361 | 18 | 18,577,734 | 329,531 |

Across the branch trials and the PR trial, all 17 sandboxes reported `cpu.max = 200000 100000`, `memory.max = 4294967296`,
`memory.swap.max = 0` and `pids.max = 1024`. Containers and cgroups
disappeared. Cellar reported missing open Cells during wake observations.
The operator removed both empty, host-labelled bridges after each trial
because these disposable hosts will never reopen. Cellar reuses those
bridges on a normal restart. Full disk pressure and overlapping retained
output readers on this profile still need qualification.

- Qualify publication across the hosted writers. Cover
  stock HTTP Git, browser, S3, merge and hosted SDK publication through their
  shared owner. Exercise multi-page PR refresh under repeated owner loss.
- Exercise native workflow revocation, policy sweeps and ambiguous
  publication across host loss. Preserve the separate candidate proof
  through final Git publication and qualify concurrent required workflows.
- Qualify reruns of queue candidates in signed Linux runs. Qualify downloads
  from the live browser through expiration and access revocation.
- Update generated UI contracts from their Rust owners and operational/docs
  surfaces. Do not modify unrelated navigation or marketing design.
- Stop storing a complete object list per PR event, queue candidate and
  manual run. Push events rely on their branch instead. A created ref cannot
  store a delta to its branch, because readers use the first ref by name whose
  list contains the tip as its base.
- Remove the head objects of deleted refs. Each stays in storage, and every
  ref capture lists it. The checkpoint caches at most 16,384 heads and 8 MiB.
  This changes a released storage protocol.
- Add settings mutation and expiration/collection.
- Show why a run ended when its approval was replaced or its repository was
  transferred. It reads `cancelled` like a request by a writer.

**First release gate:** pass every first-release case in section 10 on a fresh
installation. Push the unchanged workflow, open a PR, watch logs and merge
only after the correct native check passes. A same-name manual check, stale
comparison, expired grant, missing workflow or cancelled run cannot authorize
publication. Publish the compatibility matrix and evidence with the release.

### Phase 5 — exact merge-queue candidates

**Dependencies:** Phase 4. **Owners:** existing candidate/queue and Actions owners.

The [queue worker](../../../crates/crab-server/src/api/pulls/auto_merge/queue.rs)
uses the existing bounded window, verifies the published comparison and
only dispatches for a required workflow with a signed merge group plan.
The [Repository](../../../crates/crab-server/src/cells/repository/actions/queue.rs)
binds the head event, ordered queue identity, test request, settings version,
prefix, exact commit and candidate ref transaction to one reservation per PR.
A retry reads the same reservation. The source worker leases the candidate
and both branches and records private retention roots without rebuilding
the commit. It checks the workflow and local calls against the real target.
Candidate runs have independent check ownership and never replace PR checks.
Removing or replacing an attempt requests cancellation. Launch, renewal and
terminal checks consult the active attempt. The final merge snapshot checks
the current ref transactions as well as the existing queue publication proof.

A priority move reads the old build window, bounded by the branch's build
limit. It invalidates those native reservations and records stop requests
in the same transaction as the new order. Looking at the new window instead
would skip any displaced job. Replaying the same request reads its receipt
before touching the window. Lease and result checks still compare the order
revision even if the worker has yet to deliver cancellation.

The selected-ref read adds the candidate to the two branch names. The
Repository looks up a single active job and its settings and order revision.
It does not load the other queue entries on each runner heartbeat.
If a predecessor lands, an already testing entry can wait for the fresh
PR workflow up to its original deadline. Review, method and unrelated
check requirements still apply.

The first two-PR trial admitted both queue runs but cancelled the second
before sandbox creation. The Repository offered two planning permits while
the enrolled host had one `compute-2` slot. The scheduler now shares the
host's declared slot limit. Only enrolled jobs consume a physical slot.
Planning jobs still count toward the repository limit. When the host
fills, the next enrolled job waits until the previous job has released
its permit and the executor has confirmed that its child retired.

The [HTTP and Git test](../../../crates/crab-server/src/api/actions_tests.rs)
`merge_group_runs_exact_candidates_and_rebuilds_after_removal` passed
twice on Linux ARM64 with Cellar 0.2.3 and offline gVisor, in 109.13 and
108.13 seconds. Each trial ran three PR jobs and three queue jobs. A
separate status held the first merge so the second candidate included
its predecessor. Removing the first PR from the queue forced a third
candidate. The obsolete success could not publish the replacement.
After its own checks passed, stock Git fetched the exact replacement
commit and verified that the removed PR's file was absent.

| In-memory Git provider | GET (range subset) | HEAD | PUT | LIST | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PRs and enrollment, first trial | 2,271 (776) | 202 | 475 | 153 | 18 | 2,409,358 | 214,469 |
| Candidates and publication, first trial | 8,176 (3,890) | 257 | 655 | 245 | 22 | 10,969,422 | 262,563 |
| PRs and enrollment, repeat | 2,298 (791) | 203 | 472 | 155 | 18 | 2,448,652 | 214,252 |
| Candidates and publication, repeat | 8,096 (3,852) | 256 | 649 | 242 | 22 | 10,861,532 | 262,003 |
| PRs and enrollment, separate slot counts | 2,226 (753) | 201 | 473 | 147 | 18 | 2,357,649 | 214,412 |
| Candidates and publication, separate slot counts | 8,845 (4,178) | 284 | 669 | 260 | 22 | 11,827,349 | 263,811 |
| PRs and enrollment, priority move | 2,589 (896) | 237 | 487 | 171 | 18 | 2,760,806 | 215,115 |
| Candidates and publication, priority move | 7,954 (3,735) | 289 | 652 | 236 | 22 | 10,577,281 | 262,209 |
| PRs and enrollment, removal with guard monitoring | 2,753 (968) | 248 | 478 | 179 | 16 | 2,972,564 | 212,824 |
| Candidates and publication, removal with guard monitoring | 9,906 (4,672) | 312 | 702 | 288 | 24 | 13,203,839 | 268,297 |
| PRs and enrollment, 0.2.4 promotion | 2,735 (957) | 252 | 488 | 175 | 16 | 2,965,951 | 213,563 |
| Candidates and publication, 0.2.4 promotion | 8,301 (3,873) | 299 | 670 | 244 | 24 | 10,976,697 | 265,202 |
| PRs and enrollment, 0.2.4 removal | 2,473 (847) | 223 | 472 | 163 | 18 | 2,638,409 | 214,214 |
| Candidates and publication, 0.2.4 removal | 7,650 (3,618) | 249 | 646 | 228 | 22 | 10,224,235 | 261,747 |

Each portion limits combined GETs and HEADs to 32,768, PUTs to 3,072,
LISTs and DELETEs to 1,024 each, reads to 128 MiB and writes to 16 MiB.
The first two trials each reported 16 missing wake-source warnings.

A mixed planning and execution test then exposed a blocked approved job.
With separate slot counts, the [enrollment test](../../../crates/crab-server/src/cells/native_tests.rs)
observed both permits and an open intent for only the approved run.
The live queue scenario passed again in 119.61 seconds with 15 missing
wake-source warnings. Across all three trials, the 18 observed cgroups
showed two CPUs, 4 GiB RAM, zero swap and 1,024 PIDs. Containers and
observed cgroups disappeared. The operator removed empty test bridges.

The priority trial promoted the second PR after observing its first 256
redacted lines during a 90-second command. Replaying the promotion with
the same request ID produced one replacement. The previous run cancelled
and released its slot within 45 seconds. Stock Git fetched the tested
replacement without the predecessor's file. This took 155.69 seconds,
with 15 missing wake-source warnings. The six observed cgroups had the
same limits. Automatic cleanup restored the original network IDs.

With guard monitoring the removal trial passed in 198.66 seconds with
15 missing wake-source warnings. A second promotion trial confirmed
cancellation but hit HTTP 429 removing the other PR. The queue worker
and removal endpoint take the same PR lease. The fixture now retries
that DELETE up to five times only on HTTP 429 with code `busy`, keeping
the same request ID and counting those reads in the execution budget.

On Cellar 0.2.4 both trials fetched the exact tested replacement. Every
observed cgroup enforced two CPUs, 4 GiB RAM, zero swap and 1,024 PIDs.
All disappeared and Docker returned to its initial inventory.

| Trial | Elapsed | Sandboxes | Missing wake sources | Open observation |
| --- | ---: | ---: | ---: | --- |
| Promotion and replay | 195.81 s | 6 | 15 | Ambiguous node renewal followed by rejection |
| Removal | 129.57 s | 7 | 16 | One more allocation than earlier trials, cause unverified |

Still qualify base advances during execution, displacement beyond a full
build window, lost admission replies, host loss, queue-only workflows
and concurrent runner capacity. The trials used one trusted
repository, one workflow and a single local executor.

**Exit gate:** two queued PRs execute real candidate tests; moving the base,
reordering or replacing a candidate cannot merge an untested commit. Stock Git
fetch of the eventual merge tip equals the tested/published candidate contract.

### Phase 6 — expand compatibility

Qualify additional actions and inputs against the same catalog, engine and
service contracts. Prioritize gaps measured from real imported repositories.
Add cross-repository workflows, secrets, approvals, OIDC, schedules, hydration,
other OS profiles and service workloads only with their own authority,
isolation and end-to-end tests. Keep a versioned record of supported behavior
and known differences. Full GitHub Actions parity remains unproven.

## 10. Verification and production acceptance

### Unchanged workflow release tests

Include the section 4 example and real, redistributable Linux CI workflows
from independently maintained projects. Record the source revision and the
supported features each exercises. Keep failed imports in the compatibility
report so that reducing the test set cannot hide a regression.

Freeze each fixture at a Git commit. Compare workflow path and blob IDs before
import, at planning and after execution. Retain the plan and observed job graph,
commands, action digests, contexts, outputs, checks and failure reasons. Use
recorded reference results with documented provenance. The suite itself must
run without GitHub. Never patch a fixture to make a release pass.

1. **Clean installation.** Start with no GitHub account, integration, credentials
   or mutable caches. Install only the published Crab distribution. Allow the
   test repository, Crab services and a local npm registry. Deny other egress
   for the installer, server, runner, jobs and mirrors. Record DNS and connection
   attempts. Passing cases must make zero requests to GitHub, including its API,
   action archives, release downloads, container registry and cache services.
2. **First push and PR.** Push the exact section 4 example with a locked Node
   project. Observe Node 22, a real test side effect, incremental logs and the
   protected check. Break a test and see the merge blocked. Fix it and verify
   the new merge SHA, both parents, checkout and final decision. Test a conflict,
   a moved base, changed workflow, disabled workflow and stale result.
3. **Compatibility.** Run unchanged fixtures using both YAML extensions, tag
   and SHA pins, local composite actions, a local reusable workflow, a filtered
   push, manual inputs, matrix jobs, conditional cleanup, concurrency and job
   outputs. Check cache miss then hit, byte-identical artifact transfer and
   successful execution without checkout in a source-free job. Compare actual
   step order and side effects, including pre/post hooks, to expected results.
4. **Upgrade and recovery.** Upgrade from independent media with a moved
   catalog tag. A new run resolves the new revision, a rerun uses retained
   bytes, and revoked or corrupted content blocks execution. Restart during
   delivery and verify one run, one check and no duplicate job effects.
5. **Honest boundaries.** Exercise a missing action, unsupported input, denied
   permission, unavailable tool and a script calling a hardcoded GitHub URL.
   Require actionable failures with no provider switch or green gate. Use
   `.github/workflows/workflow-native.yml` as a mixed-OS negative fixture until
   every leg qualifies. Inventory all repository workflows and publish gaps,
   including project commands that themselves download from GitHub.

### Execution and recovery proof

Tests prove behavior at owner boundaries, not every internal branch. Use existing
native HTTP/Cell fixtures and dedicated Linux container environments. Do not
substitute a fake provider's lifecycle success for real process termination.

| Proof | Required observed outcome |
| --- | --- |
| Parser/planner | Duplicate keys/IDs, cycles, traversal, invalid expressions, excessive expansion and unsupported fields fail before execution |
| Durable admission | Duplicate events/commands and lost initialization replies yield one run; no transaction gap loses the trigger |
| Real execution | Push/dispatch causes private checkout, test side effect, visible incremental output and a verified final result |
| Long job | Work outlives normal control budgets; reads/cancel remain available with bounded host memory |
| Cancellation | Queued, starting and running jobs retire; raced completion never overwrites cancellation or returns a false green |
| Ownership/faults | Kill API/runner owners, lose create/exit/delete replies and partition storage; reconcile or fail explicitly without blind replay |
| Resource/isolation | Enforce runtime absence refusal, memory/PID/disk pressure and hostile egress; unrelated repository/API traffic stays responsive |
| Source integrity | Exact SHA/definition survives branch movement/deletion, compaction and qualified repository GC while retained |
| Authority | Forged/expired/cross-job capabilities, old generations, revoked grants and transferred/deleted repositories cannot act or disclose output |
| Check provenance | Same-name manual/GitHub results cannot satisfy a native requirement; stale definition/head/candidate never authorizes merge |
| Output | Slow/disconnected clients, cross-chunk redaction, quota/storage failures and corrupted/missing chunks preserve bounds and truthful completeness |
| Cleanup | Lost DELETE response and acknowledged-but-still-present resource retain charges/work; cleanup succeeds without business callbacks |
| Upgrade/rollback | Missing feature preparation refuses clearly; rolling version assumptions and retained executor/image cleanup are qualified |
| Queue | Exact candidate/version/order is tested and only the eligible commit publishes |

Regression coverage must preserve existing external CI dispatch and reporting,
required-check snapshots, all publication transports, issue-transfer alarm
recovery, checkout authorization, GC roots and ordered shutdown. Starting points:

- On the original baseline, `crates/crab-server/src/api/integrations/tests.rs`
  and `crates/crab-server/src/api/integrations/tests/dispatch.rs`. On
  `main` at `ec94a4feb8a`, exercise the connected pipeline tests in
  `crates/crab-server/src/api/integrations/pipelines/tests/mod.rs` and
  `crates/crab-server/src/api/integrations/pipelines/github_tests.rs`.
  Run native qualification with those connections absent as well.
- `crates/crab-server/src/api/integrations/outbound_tests/mod.rs` and `outbound_tests/`.
- `crates/crab-server/src/git/receive/tests/`.
- `crates/crab-server/src/server/peer_e2e_tests/`.
- `crates/crab-server/tests/qualify_cellar_process.py` and Kubernetes qualification.
- Pinned Cellar [child execution tests](https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar-container/tests/child_execution.rs)
  and native engine tests; distinguish protocol peers from real Linux sandbox
  evidence.

Run focused tests, formatting and type probes locally. Build `packages/ui` before
compiling `crab-server`. Every compiling Cargo invocation uses this checkout's
own writable target beneath the mounted Workspace volume. Use CI or dedicated
environments for broad suites, real-engine E2E, pressure/fault and fleet proof.
Do not run bucket-wide GC to qualify these roots.

Retain exact Crab/Cellar/engine versions, host/image/runtime/network identities,
commands, test counts, traceable receipts and logs with acceptance evidence.
Measure queued/start latency, output delay, cancellation-to-absence, cleanup age,
provider operations, resident memory and foreground repository latency under
concurrent CI. Set release commitments from those results, not the proposed
budgets alone.

Operational readiness requires bounded run/cleanup inventory, exact-attempt
inspection, queue/runner health, safe cancellation and retry, image/profile
retirement, output/root retention and restore procedures. Expose aggregate
metrics without per-run labels; put identities in access-controlled structured
logs. Restore preserves cleanup obligations, expired grants and permanent
deduplication/retirement barriers.

## 11. Dependency and release gates

The following gates remain open after the Phase 0 probes.

| Gate | Owner and required delivery | Blocking effect |
| --- | --- | --- |
| Long-running execution | Reconcile unresolved daemon creates. Repeat the [two-slot output test](#retained-output-across-two-slots) across host loss and sustained pressure. | No production driver until the Linux host retires all resources |
| Workflow portability | Crab: qualify the single-job engine, standard labels, event semantics, job services and unchanged corpus | No first release on shell-only evidence |
| Independent distribution | Release owners: signed catalog, images, tools and offline upgrade media with provenance and retained versions | No release until clean install, upgrade, run and rerun pass with GitHub blocked |
| Isolation profile | Runner deployment: approved image with step executable, explicit `runsc`, effective network policy, encrypted spool and enforced disk quota | Refuse runner readiness until the combined Linux profile passes |
| Fleet routing | Repeat two-node capacity and cleanup tests across isolated hosts with compatible configuration, draining and owner loss | Keep production runner pools disabled until verified |
| Source retention | Shared publication/GC owners: atomic capture roots, reserved namespace, reference accounting and full live dependency closure | No private source execution before Phase-3 proof |
| Product bounds | Crab: enforce the specified parser/plan/output/control budgets, settings wire types and layout through existing owners | No unbounded or silently weakened first release |
| Recovery and rollout | Crab/Cellar deployment: explicit preparation and a coordinated, drained upgrade; retain original executors/images for pending cleanup; qualify rollback with actual written formats | Mixed incompatible peers and rollback against new state remain unsupported |

The [retained checkout trial](#retained-checkout-across-process-restart)
passed with test keys on one host and on [independent VMs](#independent-api-and-runner-vms).
The [private runner loss trial](#private-peer-interruption-and-recovery)
recovered on Cellar 0.3.0. A [separate runner disk loss](#runner-disk-loss-with-a-surviving-api)
test kept the API live with external fencing. Hold split deployment
until the adapter tests pass under load and independent physical
host failures are qualified.

Update this gate ledger with exact released dependencies and retained evidence as
implementation lands. Phase acceptance remains incomplete until its stated
end-to-end behavior is observed.

## 12. Historical design audit

The original audit below predates the unchanged-workflow requirement. It
covers the Cellar design only. Requalify against the target branch and its
current external CI provider tests before implementing the release gates.

The 2026-11-28 audit used `crab-v2` at `395a4487745` and pinned Cellar source.
At that time `main` at `cc2e4e25f46` still used Cellule. The audit established
no production or runtime acceptance.

The audit asked: **is Cellar-backed execution the best fix, rather than merely
a plausible runner implementation?** For the selected operator-owned Linux CI
scope, yes: it keeps allocation, fencing, capacity and retirement with their
existing owner.

A new standalone ownership service would duplicate those
contracts. Full Actions compatibility and untrusted third-party runner enrollment
remain separate programs. Cellar 0.2.2 supplies managed execution. Host-wide
spool admission and the Linux isolation checks remain open.

| Audited invariant | Evidence / sibling surface | Design closure and acceptance |
| --- | --- | --- |
| Entry and owner boundary | `src/cli/mod.rs` -> `src/server/mod.rs` -> `src/cells/runtime.rs` under `crates/crab-server`; Cellar native/child executor contracts | Dedicated runner role, ActionRun authority and explicit upstream execution interface; Phases 0–2 |
| Caller/callee durability | `crates/crab-server/src/git/receive/publish.rs` -> shared prepared Capsule commit; `crates/crab-remote/src/publication.rs` leases | Receipt-bound capture roots before source protection ends; GC race and lost-reply proof in Phase 3 |
| Direct-writer siblings | `crates/crab-sdk/src/client/mutation/commit.rs`, hosted SDK receive test and native/browser/S3 publication | Direct storage excluded from automatic events; hosted writers share reservation; no imaginary server hook for bypass writes |
| Authorization | `crates/crab-server/src/app.rs`, `auth/git_tokens/mod.rs`, catalog policy leases | Finite host-enforced admission lease, token scope unchanged, transfer/delete draining and current disclosure checks |
| Cancellation/reruns | Cellar Exec drop/monitor semantics and exact-child retirement | Repository-linearized selection/cancel, new-attempt CAS, no rerun before old retirement and no false success from missing processes |
| Output and check limits | `crates/crab-server/src/cells/repository/checks/mod.rs`, `api/checks.rs`; child output bounds | Trusted collection, cursor acknowledgements after manifest durability, slot reuse and bounded check projection |
| Alarm/recovery siblings | Repository issue-transfer and Organization project recovery in `crates/crab-server/src/cells/application/` | Earliest-deadline composition preserves current owners; fault and starvation regression tests |
| Required-check provenance | `crates/crab-server/src/cells/repository/checks/required.rs`, `crates/crab-server/src/api/integrations/pipelines/tests.rs` | Exact native target identity, same-name forgery refusal and final publication recheck; existing GitHub authority remains distinct |
| Retention and operations | Capture refs, Cellar cleanup/retirement and shared object-store boundaries | Explicit expiring/deleting ledger, irreversible admission fence, minimal permanent receipts, bounded GC and complete-root isolated restore |

Implementation acceptance must also inject run initialization failure after
capture, cancel before start, cancel after exit before publication, concurrent
reruns, parser expansion attacks, quota exhaustion across many repositories,
expiry during active log reads/uploads, source-root expiry during admission,
host authorization loss during a network partition, and application upgrades
while old profile cleanup is pending.

Every case must have one recoverable
decision, truthful output, retained cleanup and an unsuccessful requirement
unless a fully eligible success had already committed.
