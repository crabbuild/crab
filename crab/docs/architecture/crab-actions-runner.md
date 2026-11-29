# Crab Actions: Cellar sandbox runner design and implementation plan

Status: proposed; implementation and qualification have not started.
Baseline: `origin/crab-v2`, `395a4487745`, inspected 2026-11-28.
Dependency baseline: published `cellar-main = 0.1.2`, source
`db71523cbd22ad5c71d09dce97029b07d90abcef`.

This is the proposed plan of record for native Crab Actions. The existing GitHub Actions
integration remains an independently identified execution provider. No new
dependencies, runtime configuration, APIs, or compatibility claims are introduced
by this document.

## 1. Outcome and delivery scope

A contributor pushes to Crab, sees a durable workflow run, watches its jobs and
logs, and merges only after the required workflow passes for the exact selected
commit. Cellar allocates, owns, fences, and retires the execution sandboxes.
Crab owns workflow interpretation, admission, credentials, check provenance,
retention, and the browser experience.

Build one canonical native execution path on Cellar. Do not create a second
runner-registration service, container ownership lease, placement database, or
Docker controller in Crab. Reuse native Git, checks, storage, and authorization
owners rather than teaching an Actions adapter to publish directly.

The first useful release targets private, same-repository Linux CI. It supports
shell jobs and dependencies, push/PR/manual events, live logs, cancellation,
reruns, and workflow-bound required checks. Merge-queue candidate execution is a
required subsequent slice before claiming merge-queue support.

Actions-compatible `uses:` execution is a separate milestone above the same
sandbox path. Existing complex `.github/workflows` files will need changes until
their features enter the supported matrix. Unsupported keys fail visibly.

### Scope by milestone

| Capability | First release | Later, independently qualified |
| --- | --- | --- |
| Runtime | Operator-approved Linux image and explicit isolation runtime | Additional image profiles, architectures and OSes |
| Jobs | Shell steps, `needs`, job deadline, literal environment | Expressions, matrix, conditional jobs and reusable workflows |
| Triggers | Push, same-repository PR and manual dispatch | Merge queue in the next slice; schedules and other events later |
| Source | Exact Git commit; bounded read-only checkout | LFS and Xet hydration through existing owners |
| Output | Ordered log chunks and final step/job results | User artifacts, downloadable archives and caches |
| Credentials | Per-attempt checkout grant; trusted-host output collection | Reviewed secrets, deployment approvals and cloud OIDC |
| Third-party actions | Refused | Qualified JavaScript/composite actions, then Docker/service support |
| Collaboration | Private same-repository changes | Fork approval, public repositories and multi-tenant abuse controls |

No first-release user secret injection, repository write token, arbitrary image,
privileged job, host filesystem mount, or Docker socket exposure is permitted.
These exclusions define the initial product scope, rather than optional modes.

## 2. Evidence and existing owner boundaries

The following code was read at the baseline. Existing tests identify reusable
fixtures; none were rerun for this design.

| Surface | Existing behavior and source | Reuse or change |
| --- | --- | --- |
| Cell composition | `crates/crab-server/src/cells/runtime.rs`: external Cellar node, native class graph, `containers: None`, empty container declarations | Wire the engine and execution class deliberately |
| Cell dispatch | `crates/crab-server/src/cells/address.rs`, `application.rs`: Repository/Directory/Organization addresses; synchronous transactional commands and bounded replies | Add the run authority and asynchronous orchestration outside SQL callbacks |
| Durable recovery | `crates/crab-server/src/cells/application/issue_transfer_recovery.rs`: alarm-driven cross-Cell delivery and acknowledgement | Follow its transactional outbox pattern; coordinate the single alarm deadline |
| Publication events | `crates/crab-server/src/git/receive/publish.rs`, `server/webhooks.rs`: reserve before publication; require exact immutable publication receipt | Native trigger reservation must not depend on a webhook subscription |
| GitHub execution | `crates/crab-server/src/api/integrations/{dispatch,github,webhook}.rs` and `cells/repository/integrations.rs` | Retain its provider identity and signed-result contract |
| Required checks | `crates/crab-server/src/cells/repository/checks/required.rs`: one Repository snapshot for head/candidate reports | Add native workflow provenance; preserve the final publication check |
| Queue candidates | `crates/crab-server/src/api/pulls/candidate.rs`, `auto_merge/queue.rs` | Reuse the exact prepared candidate and its live prefix/order proof |
| Machine identity | `crates/crab-server/src/auth/git_tokens/mod.rs`: deploy/automation credentials deliberately Git-only | Add narrow attempt grants; do not widen existing tokens |
| UI | `packages/ui/src/features/settings/integrations.tsx`, `features/pull-requests/checks.tsx`, `lib/repository-route.ts` | Reuse check presentation; add native run navigation and controls |
| Local pipelines | `crates/crab-workflow/src/{yaml,scheduler,executor}.rs`: `crab.yaml`, local DAG and stage execution | Leave its grammar and local scheduler contract with that product |

### Pinned Cellar dependency contracts

Primary sources, pinned to the dependency source revision:

- [Named allocation and cleanup contract](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-container/allocations.md).
- [Bounded child executor](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-container/child_executor.rs).
- [Native container and process API](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/application/containers.rs).
- [Native engine and isolation configuration](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/containers/mod.rs).
- [Provider capability and qualification matrix](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-container/compatibility.md).
- [Sandbox execution authority tests](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/runtime/sandbox_execution_tests.rs).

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

### Blocking dependency proof

The pinned bounded child API is not yet proven to deliver a long-running CI job,
host-observed exit status, and incremental durable logs together. Do not describe
that combination as implemented or silently replace it with an unbounded
`exec_output` request.

Phase 0 must establish a single execution contract for this combination. Prefer
the existing native engine and named-child lifecycle. If a generic bounded
process-observation or output-cursor operation is missing, implement and release
it in Cellar, then consume that published release. Do not add a Crab fork,
dependency patch, fabricated operation name, polling shell shim, or direct Docker
fallback. Subsequent execution phases depend on this gate.

### Required execution interface: proposed Cellar extension

The selected design requires a host-managed execution record below the
named-child boundary. The rows below specify new dependency requirements, not
functions available in 0.1.2. Implement them in Cellar's generic execution owner
and consume a published release; the standard child lifecycle remains canonical.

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

The dependency release must add authenticated bounded operations to the actual
child allowlist, include configuration/profile identity and terminal tombstones,
and test output/exit/cancel races. Raising handler budgets or wrapping an HTTP
self-report from the sandbox does not meet this interface. Phase 0 verifies
delivery of this specification and records the consumed release and evidence.

## 3. Architecture and ownership

The proposed product adds two native Cell classes: `ActionRun` and a dedicated
`ActionSandbox` execution class. Each workflow-run attempt has one ActionRun;
each runnable job attempt has its own sandbox child. Logical run/job identifiers
remain independent of Cellar's allocation generation and container run number.
Name an ActionRun from the repository UUID, logical run UUID and run attempt;
bind all three in its initializer and route checks. A user rerun gets a new
ActionRun identity, while the Repository index presents one logical run history.

```mermaid
flowchart LR
    Event[Committed Git or PR event] --> Repository[Repository Cell]
    Repository -->|Durable start outbox| Run[ActionRun Cell]
    Run --> Catalog[Cellar SandboxCatalog]
    Catalog -->|Authenticated allocation| Sandbox[ActionSandbox child]
    Sandbox --> Process[Isolated step executor]
    Process --> Logs[Bounded log transport]
    Logs --> Store[Object storage]
    Sandbox -->|Host execution and retirement proof| Run
    Run -->|Durable result outbox| Repository
    Repository --> Check[Native required check]
```

| Owner | Canonical responsibility |
| --- | --- |
| Repository Cell | Workflow identity/path registry, trigger admission, Actions policy, run index, repository-wide job permits, durable start outbox, current required-result selection and check publication |
| ActionRun Cell | Immutable captured execution plan, job states, attempts, acquired permit receipts, sandbox catalog, deadlines, cancellation and durable result-publication outbox |
| Cellar | Sandbox allocation, authenticated child dispatch, activation authority, capacity placement, resource lifecycle and cleanup |
| Trusted runner host | Engine-backed job observation, bounded log transport, checkout admission and correlation to the assigned attempt |
| In-sandbox step executor | Sequential shell commands, working directory, environment, step progress and stdout/stderr |
| Object storage | Immutable plan/output bodies, log chunks, sealed manifests and later artifacts |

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

Use the existing `crab-server` executable with a proposed `runner` subcommand.
It starts a Cellar execution node and private health/peer transport, without
public repository routes. Share native application registration and product
contracts with the serving process. Avoid a second package or a public runner
registration API until another consumer requires one.

Serving nodes admit orchestration and repository operations without an engine
socket. Runner nodes declare the execution class, approved image/runtime and
hard engine capacity. Phase 0 must prove Cellar class/capacity routing prevents
execution landing on a serving node and still routes cleanup to full nodes.
The CLI command, class names and file locations here are proposed interfaces.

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

Discover YAML under `.github/workflows/` in one captured Git tree. Use a strict
parser with duplicate-key rejection, bounded expansion, safe path validation
and source-located errors. Store the exact original bytes and normalized plan
digest. Do not translate this grammar into `crab.yaml` or change local pipelines.

The registry gives each configured path a stable repository-scoped workflow UUID.
Renaming requires an explicit registry edit; deleting or disabling a required
workflow leaves an explainable blocking requirement. A display name is not an
identity, and a new file at an old path cannot inherit a different workflow's
authority without the registry decision.

### Initial grammar

Support `name`; `on` with the events below; `jobs.<id>` containing `name`,
`runs-on`, `needs`, `timeout-minutes`, `env`, and `steps`; and steps containing
`name`, `run`, `shell`, `working-directory`, and `env`.

Require the operator-defined `crab-linux` profile initially. Shell is explicitly
`bash`; literal environment values are strings. Reject expressions, `uses`,
`permissions`, secrets, matrix, `if`, services, containers, reusable workflows,
event filters and all other keys until their semantics are implemented.
Checkout occurs before project steps through the trusted driver.

```yaml
name: Tests
on: [push, pull_request, workflow_dispatch]
jobs:
  test:
    runs-on: crab-linux
    timeout-minutes: 30
    steps:
      - name: Run tests
        shell: bash
        run: cargo test --locked
```

This is a documented subset with deliberate PR semantics, not a claim that an
unchanged GitHub workflow executes equivalently. The parser must preserve `on`
as a string key and test it against the selected YAML library's actual behavior.

### Event and definition selection

| Event | Definition bytes | Tested source | Admission |
| --- | --- | --- | --- |
| Push | Captured pushed commit for ordinary runs | Exact committed new ref tip | Verified publication receipt; initial scope is branches |
| Pull request | Captured base-branch tip | Captured PR head | Current base/head/comparison revision; same repository only initially |
| Manual dispatch | Captured default-branch tip | User-selected authorized ref resolved once to a SHA | Current Write grant and versioned workflow selection |
| Merge queue, later slice | Captured target-branch tip | Existing verified queue candidate | Live queue prefix, order/settings revision and candidate identity |

PR runs in the first release explicitly test the head commit. GitHub's synthetic
PR merge behavior is not implied. The UI labels head and candidate results
separately. Unsupported cross-repository/public events refuse before checkout
and display the scope restriction; they cannot generate a green requirement.

PR-supplied workflow edits cannot redefine their own required gate. Bind each
required result to the policy-authorized definition captured from the target
branch. A changed target definition makes an old result ineligible and schedules
the new requirement. Push/manual runs qualify only if their captured definition
and target match the same requirement contract. Run admission includes a
definition digest and policy revision, rather than only the workflow UUID.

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
browser edits, catalog S3 writes and SDK Git pushes using that HTTP endpoint.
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

The sandbox agent launches each `run` step as a fresh noninteractive Bash process
with `--noprofile --norc -e -o pipefail`. It sets a clean explicit environment,
merges job and then step literals, and refuses overrides of runner-reserved
variables. The working tree persists between steps; shell variables and process
state do not. Standard input is closed. Job timeout includes checkout and all
steps; cleanup has a separate recovery deadline and can continue afterward.

Reject empty commands/jobs, duplicate IDs, unknown dependencies, cycles,
non-string environment values and unsupported `on` shapes before effects. The
initial `on` accepts a single event string or a sequence of supported event
strings; dispatch input maps and event filters are unsupported. A required
workflow must subscribe to its required target event, otherwise configuration
blocks visibly. Optional YAML `name` is presentation only.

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
| Run attempt | Logical run UUID, monotonically increasing attempt, workflow/definition/plan digests, tested SHA, definition SHA, target kind, captured comparison and ownership epoch |
| Job attempt | Job key, attempt, immutable profile digest, dependency outcome, absolute deadline, sandbox checkpoint and execution evidence |
| Publication | Run/attempt version, workflow identity, tested SHA, result digest, native provider identity and permanent receipt |
| Output manifest | Run/job/attempt, ordered chunk digests and sizes, final sequence, completeness and retention state |

Use indexed tables/pages for growing collections. Do not put all jobs, logs,
artifacts or run history in one document. Existing Cell request/result limits
remain hard boundaries. Large immutable definition/plan bytes live in object
storage with verified identities before their Cell pointer is committed.

### State transitions

Run execution states: `queued -> planning -> running -> completed`.
Run conclusions: `success`, `failure`, `cancelled`, `timed_out`,
`infrastructure_failure`, or `invalid_workflow`.

Job execution states: `blocked -> queued -> starting -> running -> completed`;
queued/starting/running may enter `cancelling` before completion. Dependency
failure makes descendants `skipped`, with the aggregate workflow unsuccessful.
No runnable jobs yields `invalid_workflow`.

Independent jobs continue after another job fails; descendants of that failed
job never start. A run completes only when every job has a final disposition and
cleanup is accounted for. An accepted whole-run cancellation wins over late
completion. Otherwise aggregate timeout, infrastructure failure, ordinary
failure and success in that order, preserving individual job reasons. The
absolute six-hour run deadline covers planning, queues, checkout and execution;
it cancels remaining jobs. Cleanup can continue after that deadline.

Track cleanup independently: `not_allocated`, `pending`, `confirmed`,
`needs_attention`. A terminal execution cannot erase pending cleanup or free its
capacity charge. A success remains ineligible for required-check publication
until its sandbox retirement is confirmed. Cancellation becomes terminal after
confirmed retirement; a permanently uncertain retirement is an infrastructure
failure with continuing cleanup and a visible operator action.

Retries create new attempt identities and fresh sandboxes. Explicit user reruns
reuse the original captured definition/source and create a new run attempt;
running a newer ref is a new dispatch. The first release has no automatic rerun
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
the attempt. Rerun does not renew expired source retention or old authority.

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
3. Start the approved execution image. Resolve the assigned source through an
   attempt-scoped Git capability; materialize a fresh working tree at the exact
   tested SHA. Verify HEAD before project commands.
4. Execute ordered steps in that sandbox. Each step gets the declared literal
   environment, validated relative working directory and remaining job budget.
   Stop after the first failure; terminate descendants at cancellation/deadline.
5. Collect output and step evidence through the Phase-0-qualified transport.
   Obtain host-observed termination for the assigned execution, seal output,
   and persist completion intent. An in-sandbox HTTP callback alone is not a
   provider-authenticated successful check.
6. Destroy the exact child; confirm retirement through Cellar. Publish the
   eligible result through the durable Repository outbox/receipt.

The step executor carries no check-publishing credential or fleet identity.
Job-controlled input cannot select another attempt, object prefix, checkout SHA,
image, runtime, profile, or provider. Results bind observed execution to the
assigned test; they do not attest that arbitrary project tests are honest.

### Long-running execution and logs

Use short durable control invocations around the job lifetime. The implementation
must prove that a job longer than the normal handler/client budgets continues
under its declared lifetime and remains observable after a control invocation
ends. Do not increase every Cell budget to the maximum CI duration.

Phase 0 delivers the required Cellar execution interface above. The in-sandbox
agent executes steps; trusted hosts collect logs and observe termination.
Consume the published dependency and its lifecycle tests before the native
driver lands. Sandbox messages alone cannot authorize a successful check.

Cancellation persists intent before signalling or destruction. A lost response
leaves cancellation pending. On host/owner loss, recover control state and
observe the original execution; if continuation cannot be proven, report
infrastructure failure and retire it. Never claim process or working-tree resume.

### Git retention and checkout

Captured SHA strings alone do not retain Git/Xet/LFS data. Reserve internal
`refs/crab/actions/events/<event>/...` roots for source and definition commits
through the shared publication owner before releasing source protection. Runs
hold references to that capture; a rerun reuses it while retained. Validate the
namespace against receive, advertisement, GC and native read consumers. Existing
reserved-namespace checks cover merge-queue refs only; Actions protection is new
work. User operations through server admission cannot forge/remove these roots.
Internal root publication must not recursively trigger another workflow.

For a server-mediated push, reserve capture intent before publication and include
its source/definition retention roots in the same receipt-bound Capsule ref
transaction as the user ref update. Shared write/ref/GC fences protect the
transition; preserve acknowledgement of the user's original ref commands.
For PR/manual/queue events, hold the existing source read-retention and ref/policy
leases until capture-root publication is proven, then commit/admit the event.
Release those guards only after durable roots exist or a proven nonpublication.
No later background task may try to pin a SHA already left unprotected.

Capture intent records the plan, exact before/after values and expected roots.
The reconciler admits work only from a matching committed publication receipt;
it retries observation after an uncertain reply. Confirmed nonpublication
retires unused intent. An unknown plan remains quarantined, counted and visible;
receipt absence or elapsed grace alone cannot authorize root deletion or replay.
Capture roots and run references have a transactional reference index, including
pending run initialization, so expiration cannot race a newly admitted rerun.

These roots are proposed ordinary Git-retention inputs, not a new capsule format.
Phase 3 must prove the full retention closure through GC and compaction. Runtime
read-retention sessions alone are insufficient across owner loss. A required
new storage/GC contract must be resolved with its owning crate before execution.

The initial checkout route reuses upload-pack with an exact allowed ref/SHA
scope. Its token cannot enumerate unrelated refs, fetch unrelated objects, push,
or access API administration. Broader history, submodules and pointer hydration
are explicit capabilities. Initially refuse required large-file hydration with
an actionable error, rather than silently running tests on pointer text.

Checkout executes inside the isolated sandbox even while credentials are in
scope. Use a fresh Git directory, isolated HOME/config, no hooks, no submodule
recursion and no repository/global smudge or clean drivers. Credentials are
passed only to the trusted fetch process, never argv, the container's root
environment or a persistent helper. Validate tree modes and pointer attributes
before checkout; refuse unsupported symlinks/control-path collisions and
hydration rather than invoking source-controlled filters with the read token.

Retain roots while a run can execute or be explicitly rerun. Expiration disables
rerun visibly, then releases roots only after terminal execution, confirmed
cleanup and no active output/checkout leases. Queue replacement cannot remove a
still-running attempt's captured source.

### Scheduling and capacity

ActionRun implements `needs` admission and deterministic job order. Repository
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
authorization lease. Queue overflow records a visible admission rejection and
blocking result; it cannot drop a publication event or overcommit compute.

The queued-run limit counts active records; terminal rejection tombstones do not
retain plans/logs or source roots. Refuse a new managed publication before its
commit if required capture/admission metadata cannot be durably reserved. Once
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
automation grant and do not inherit a human bypass. Repository deletion first
tombstones public access/admission, then cancels and drains Actions before final
source/output purge. Preserve a protected cleanup locator and original executor
configuration after catalog removal; cleanup must not require a live user grant.
Transfer cancels old-epoch work and starts new authority explicitly. Historical
output disclosure still follows current access to the transferred repository.

### Execution profile

Start with an approved Linux image digest, `runsc` isolation, dropped capabilities,
no privilege escalation, CPU/memory/PID bounds and a bounded ephemeral disk.
Disk limits must be enforced by the chosen engine/runtime/storage profile;
Cellar's memory capacity accounting does not establish a filesystem quota.
Refuse admission if a required isolation/resource property is unavailable.

Use a dedicated runner node pool with no source-repository or operator volumes
inside job containers. Restrict egress and cloud metadata/private infrastructure
access through a measured network profile. Internet access for dependency
downloads is an explicit operator policy. Cellar's HTTP/HTTPS interception has
profile-specific prerequisites; do not assume its `runc` helper works under
`runsc`. Prove the selected runtime and network combination in Phase 0.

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
Cellar output cursor. Accept only the next sequence per channel; a final seal
names each channel's final position. This bounds orphan writes and prevents
out-of-order gaps from being mistaken for completion. Encrypted local spools
have their own host/fleet byte admission and are drained or retired on shutdown.

Redact checkout capabilities and derived forms at the trusted collection
boundary, with a bounded overlap across chunk boundaries. Inject checkout
credentials only during checkout, remove credential helpers/configuration before
project steps, and test log leakage. Redaction is defense in depth, not a reason
to inject operator credentials. User secrets remain deferred.

User artifacts and shared caches are later milestones. Artifacts require sealed
path/size/digest manifests, traversal/symlink protection and access/retention
tests. Cache writes require trust partitioning so an untrusted branch cannot
poison a privileged job's inputs. Release-asset APIs are not CI artifact storage.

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
successful seal cannot produce that check. Rerun of expired inputs is refused.
Run/child Cell erasure follows native retirement proof and the Repository's
permanent minimal receipt. Deleting a repository cannot abandon this ledger.

Backup/restore covers the complete server and Cellar roots, capture refs,
output manifests, issuer state and permanent retirement metadata. Restore in a
fenced isolated fleet first; never attach a restored copy while the original
fleet can still own its identities. Expired deadlines/grants stay expired.
Require explicit recovery of pending executions and cleanup before reopening
Actions admission, and test unread result/DELETE replies across restore.

### Proposed initial product budgets

These are implementation targets, not measured limits or new environment knobs.
Enforce them before allocation and at each streaming boundary. Phase 0 may amend
them with evidence before the first schema/API is landed.

| Resource | Proposed bound |
| --- | --- |
| Workflows discovered per captured tree | 32 files; 64 KiB each; 1 MiB aggregate |
| Plan | 32 jobs, 64 steps/job, 256 dependency edges; bounded total encoded bytes |
| Encoded input | 256 KiB plan; 16 KiB command/step, 32 KiB literal environment/job including step overlays; no aliases, recursive YAML expansion or multiple documents |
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

The initial `crab-linux` profile requests 2 vCPUs, 4 GiB memory, 16 GiB ephemeral
job disk and at most 128 MiB encrypted output spool. Validate checkout before
materialization against a 1 GiB logical-tree/250,000-entry ceiling as well as
the disk reservation. These are selected deployment targets to qualify, not
claims that the pinned engine exposes every required quota. Refuse readiness
where the full profile cannot be enforced; adjust it only through a reviewed
profile revision and new configuration digest.

## 8. Checks, APIs and browser behavior

### Provider-bound checks

Reuse canonical check records for display and the existing final merge admission.
Add an explicit native required-workflow reference to branch/ruleset policy;
leave `required_integrations` identifying the existing GitHub connections.
Do not impersonate the GitHub integration issuer or accept a display-name match.

A native gate binds repository/workflow UUID, authorized definition digest,
tested SHA, target kind, eligible run attempt, policy/comparison identity and a
confirmed successful result. A manually created same-name status/check cannot
satisfy it. Queued/running, cancelled, skipped, timed out, missing, invalid,
disconnected, cleanup-pending and infrastructure-failed results block.

The Repository transaction selects the native result and named/provider reports
for one captured head/candidate snapshot. Final Git publication revalidates the
same requirement under existing ref/policy leases. Existing GitHub head and queue
dispatch tests must continue to pass without a signing-authority downgrade.

Project richer native reasons onto the existing check enum: success only after
the complete proof, `cancelled`/`timed_out` for those terminal outcomes, and
`failure` for infrastructure/parse/admission errors with a native reason link.
Do not silently enlarge existing serialized enum values or output limits.

Reruns reuse the canonical native check row for the same required-target identity
at that SHA; immutable attempts/results remain in Actions storage. Reserve the
slot before compute. A new identity that exceeds the current 100-checks/commit
limit is a visible blocking admission failure, not permission to evict unrelated
checks. Project at most 32 job summaries into the existing 50-step check output;
the native run page owns the fuller per-job steps/logs. Keep check output within
192 KiB and annotations within 50, as required by the existing owner.

### Proposed HTTP surface

All public routes live under `/api/repos/{owner}/{name}/actions` and apply the
existing repository boundary. Mutations use the existing versioned submission
and uncertain-write contract.

| Suffix / method | Purpose |
| --- | --- |
| `settings` GET/PUT | Admin-owned enablement, registry and approved-profile selection; expected revision and submission ID on edit |
| `workflows` GET | Registry, availability and parse/configuration state |
| `runs` GET | Paged authorized run history |
| `workflows/{workflow}/dispatch` POST | Capture authorized manual intent |
| `runs/{run}` GET | Captured source, definition, attempts, jobs and cleanup |
| `runs/{run}/cancel` POST | Persist versioned cancellation |
| `runs/{run}/rerun` POST | New attempt for the retained original inputs |
| `runs/{run}/jobs/{job}/logs` GET | Cursor-based verified output |

Attempt selection is explicit on job/output requests. An omitted attempt resolves
once to the selected attempt and is returned in every page/cursor; a concurrent
rerun cannot splice its output into the previous stream. Job keys are validated
plan identifiers, rather than filesystem paths. Public reads use private cache
policy and current authorization even when data objects are immutable.

Checkout is a separately classified machine route authenticated by an
Authorization-header capability, with redirects disabled and strict body limits.
Output publication uses private host authority. IDs, cursors and attempts are
validated/bounded wire values; a URL alone never conveys authority. No GitHub runner registration,
Actions REST, `gh run`, or GitHub job-token compatibility is implied by these APIs.

Add Actions navigation alongside the existing repository views. Runs show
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

### Phase 0 — qualify the Cellar execution contract

**Dependencies:** none. **Output:** a small dedicated-environment prototype and
retained evidence, plus an amendment here naming exact selected APIs/versions.

- Consume the exact published SDK; assess the matching `cellar-container`
  adapter instead of copying its lifecycle. Any missing generic primitive goes
  upstream and must be released before use. Review manifest/lockfile changes.
- Prove named child creation, generation fencing, repeat-safe destruction,
  unknown-start reconciliation and API-node/runner-node capacity routing.
- Prove a job outlasting request budgets, incremental bounded output,
  authoritative exit observation, timeout/cancel and remaining descendants.
- Deliver the specified generic Cellar execution record, observe/output cursor
  operations and joined spool lifecycle in a published dependency release;
  update the child operation allowlist and prove duplicate submission refusal.
- Prove explicit `runsc`, effective CPU/memory/PID/disk ceilings, egress policy,
  absent engine/cloud credentials and pre-effect refusal when unavailable.
- Prove engine/node restart and owner loss; record which cases reconcile and
  which require infrastructure failure. No process-resume claim is allowed.

**Exit gate:** one Linux fixture executes a command, shows output before exit,
cancels a long command, proves exact-resource absence, and recovers interrupted
control without duplicate execution or false success. Failure to prove a
required mechanism blocks the affected implementation, with a concrete upstream
change/release requirement recorded here.

### Phase 1 — durable admission, parser and workflow-run state

**Dependencies:** Phase 0's interface decisions. **Owners:** `actions/`,
Repository actions, ActionRun, Cell address/application registration.

- Implement the strict grammar, deterministic validated plan and stable registry.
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

### Phase 2 — manual shell job through the native runner

**Dependencies:** Phases 0–1. **Owners:** native driver, CLI/runtime and deployment.

- Add the `runner` process role, explicit engine/profile wiring and health proof.
- Register ActionRun and ActionSandbox/executor on the necessary hosts and route
  execution using Cellar capacity. No separate registration/heartbeat store.
- Implement one shell job, trusted assignment/observation, source-free synthetic
  fixture input, cancellation, deadline, bounded logs and confirmed destruction.
- Keep step code in the sandbox and provider/check authority on trusted hosts.

Keep this phase's source-free fixture isolated. Public project execution remains
closed until Phase 3 installs its machine-grant and checkout boundaries.

**Exit gate:** manual API request produces real streamed output and a durable
success/failure; cancel kills the full workload, reaches confirmed cleanup and
survives an unread reply. No green check is published in this phase.

### Phase 3 — exact Git checkout, retention and machine grants

**Dependencies:** Phase 2. **Owners:** auth, receive/publication, storage and read.

- Implement source/definition retention roots through existing publication APIs.
  Close capture/GC races with the receipt-bound ref transaction. Cover hosted
  Git/browser/S3/SDK namespace paths and document direct-storage exclusions.
- Add attempt-scoped read-only checkout and private host output authority. Keep existing tokens
  unchanged; revoke on cancellation, ownership/policy change and expiry.
- Fetch the exact selected SHA, verify HEAD, clear credentials and refuse
  unsupported hydration/submodule requirements before project execution.
- Release retention and admission only through the recorded cleanup ordering.

**Exit gate:** a private real repository checks out and runs its test command;
unrelated-object fetch/push fails. Branch deletion/force-push, GC and compaction
cannot change the captured input. Revocation and secrets-in-log probes pass.

### Phase 4 — native checks, push/PR triggers and browser runs

**Dependencies:** Phase 3. **Owners:** publication/PR writers, native checks,
API/UI, settings and schema preparation.

- Reserve native events independently of external webhook subscriptions. Cover
  stock HTTP Git, browser, S3 and hosted SDK publication through their shared owner; PR
  open/reopen/head changes use canonical comparison/activity writers.
- Add native workflow provenance and required policy references. Publish through
  permanent Repository receipts and preserve exact-head/candidate read snapshots.
- Add run history/details/logs, workflow selection, dispatch, cancellation and
  rerun with durable submission recovery and visible unsupported/error states.
- Update generated UI contracts from their Rust owners and operational/docs
  surfaces. Do not modify unrelated navigation or marketing design.
- Add settings mutation, policy/definition re-evaluation, expiration/collection,
  repository deletion/transfer draining and native check-slot accounting.

**Exit gate / first release:** push -> durable run -> real private checkout ->
tests -> visible logs -> required native check -> protected merge. A same-name
manual check, stale definition/head, expired grant, missing workflow or cancelled
job cannot authorize publication. Qualification in section 10 is mandatory.

### Phase 5 — exact merge-queue candidates

**Dependencies:** Phase 4. **Owners:** existing candidate/queue and Actions owners.

- Admit native work for the existing verified candidate after its publication
  receipt; carry candidate, prefix, queue order/settings and comparison identity.
- Reuse the queue's bounded build window and avoid duplicate native dispatch
  across worker retries. Retain candidate source independently for the run.
- Invalidate superseded eligibility immediately, cancel obsolete work and
  publish only an eligible exact-candidate result through existing merge gates.

**Exit gate:** two queued PRs execute real candidate tests; moving the base,
reordering or replacing a candidate cannot merge an untested commit. Stock Git
fetch of the eventual merge tip equals the tested/published candidate contract.

### Phase 6 — action engine, artifacts and broader policy

**Dependencies:** qualified Phase 4; Phase 5 for queue support claims.

- Evaluate an `act`-based engine against a pinned workflow corpus inside the
  same Cellar execution path. Check engine license, supported syntax, context,
  action-resolution rules, post-step cleanup and signal behavior.
- First qualify pinned JavaScript/composite actions; explicitly inventory Node
  runtime and native host API dependencies for each supported action/version.
- Execute the engine's local-process mode inside the assigned sandbox. Refuse
  any action/runtime path that needs the host engine socket in this milestone.
- Keep ActionRun as the sole cross-job scheduler. Qualify an engine interface
  that executes exactly one admitted job without rerunning its `needs` jobs;
  an engine CLI's job filter alone is not proof of that contract. An adopted
  engine replaces the initial shell step executor for all supported jobs; remove
  the old executor rather than selecting parallel paths or falling back.
- Define checkout/action-source separation, action SHA pinning, API/job-token
  contexts and artifact/cache protocols before advertising those actions.
- Add artifact sealing/retention and caches, then separately design secrets,
  approvals, fork policy, cloud OIDC and Docker/service workloads.
- Keep engine support in an explicit matrix. Unsupported syntax/API versions
  fail, and no feature is emulated by silently ignoring its policy.

**Exit gate:** a published, versioned compatibility corpus passes on the chosen
Cellar profile. No claim of full GitHub Actions or official runner compatibility.

## 10. Verification and production acceptance

Tests prove behavior at owner boundaries, not every internal branch. Use existing
native HTTP/Cell fixtures and dedicated Linux container environments. Do not
substitute a fake provider's lifecycle success for real process termination.

| Proof | Required observed outcome |
| --- | --- |
| Parser/planner | Duplicate keys/IDs, cycles, traversal, expressions, huge input and unsupported fields refuse before effects |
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

Regression coverage must preserve existing GitHub workflow deliveries/dispatch,
required-check snapshots, all publication transports, issue-transfer alarm
recovery, checkout authorization, GC roots and ordered shutdown. Starting points:

- `crates/crab-server/src/api/integrations/tests.rs`.
- `crates/crab-server/src/api/integrations/tests/dispatch.rs`.
- `crates/crab-server/src/api/integrations/outbound_tests.rs` and `outbound_tests/`.
- `crates/crab-server/src/git/receive/tests/`.
- `crates/crab-server/src/server/peer_e2e_tests/`.
- `crates/crab-server/tests/qualify_cellar_process.py` and Kubernetes qualification.
- Pinned Cellar [child execution tests](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-container/tests/child_execution.rs)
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

The selected design is specified above. The following delivery work remains;
none is evidence of runtime support in this documentation PR.

| Gate | Owner and required delivery | Blocking effect |
| --- | --- | --- |
| Long-running execution | Cellar: publish the specified durable execution/exit/output/cancel interface and bounded child allowlist changes | No Crab execution driver on 0.1.2 alone |
| Isolation profile | Runner deployment: approved image with step executable, explicit `runsc`, effective network policy, encrypted spool and enforced disk quota | Refuse runner readiness until the combined Linux profile passes |
| Fleet routing | Cellar/Crab composition: execution-only class placement, compatible configuration and cleanup routing under saturation/retirement | No production runner pool before Phase-0 evidence |
| Source retention | Shared publication/GC owners: atomic capture roots, reserved namespace, reference accounting and full live dependency closure | No private source execution before Phase-3 proof |
| Product bounds | Crab: enforce the specified parser/plan/output/control budgets, settings wire types and layout through existing owners | No unbounded or silently weakened first release |
| Recovery and rollout | Crab/Cellar deployment: explicit preparation and a coordinated, drained upgrade; retain original executors/images for pending cleanup; qualify rollback with actual written formats | Mixed incompatible peers and rollback against new state remain unsupported |

Update this gate ledger with exact released dependencies and retained evidence as
implementation lands. Phase acceptance remains incomplete until its stated
end-to-end behavior is observed.

## 12. Design audit record

Audited 2026-11-28 against `395a4487745` and pinned Cellar source. This PR targets
`crab-v2`. Current `origin/main` (`cc2e4e25f46`) still has
`crates/crab-http-server/Cargo.toml` with Cellule dependencies; it does not provide
this native Cellar composition. Do not apply this RFC's wiring to that older
branch by renaming paths. No production/runtime acceptance is claimed.

The audit asked: **is Cellar-backed execution the best fix, rather than merely
a plausible runner implementation?** For the selected operator-owned Linux CI
scope, yes: it keeps allocation, fencing, capacity and retirement with their
existing owner. A new standalone ownership service would duplicate those
contracts. Full Actions compatibility and untrusted third-party runner enrollment
remain separate programs. The required Cellar execution extension is explicit
upstream work, not a hidden assumption about the pinned release.

| Audited invariant | Evidence / sibling surface | Design closure and acceptance |
| --- | --- | --- |
| Entry and owner boundary | `src/cli/mod.rs` -> `src/server/mod.rs` -> `src/cells/runtime.rs` under `crates/crab-server`; Cellar native/child executor contracts | Dedicated runner role, ActionRun authority and explicit upstream execution interface; Phases 0–2 |
| Caller/callee durability | `crates/crab-server/src/git/receive/publish.rs` -> shared prepared Capsule commit; `crates/crab-remote/src/publication.rs` leases | Receipt-bound capture roots before source protection ends; GC race and lost-reply proof in Phase 3 |
| Direct-writer siblings | `crates/crab-sdk/src/client/mutation/commit.rs`, hosted SDK receive test and native/browser/S3 publication | Direct storage excluded from automatic events; hosted writers share reservation; no imaginary server hook for bypass writes |
| Authorization | `crates/crab-server/src/app.rs`, `auth/git_tokens/mod.rs`, catalog policy leases | Finite host-enforced admission lease, token scope unchanged, transfer/delete draining and current disclosure checks |
| Cancellation/reruns | Cellar Exec drop/monitor semantics and exact-child retirement | Repository-linearized selection/cancel, new-attempt CAS, no rerun before old retirement and no false success from missing processes |
| Output and check limits | `crates/crab-server/src/cells/repository/checks/mod.rs`, `api/checks.rs`; child output bounds | Trusted collection, cursor acknowledgements after manifest durability, slot reuse and bounded check projection |
| Alarm/recovery siblings | Repository issue-transfer and Organization project recovery in `crates/crab-server/src/cells/application/` | Earliest-deadline composition preserves current owners; fault and starvation regression tests |
| Required-check provenance | `crates/crab-server/src/cells/repository/checks/required.rs`, `api/integrations/tests.rs`, `tests/dispatch.rs` under that API module | Exact native target identity, same-name forgery refusal and final publication recheck; existing GitHub authority remains distinct |
| Retention and operations | Capture refs, Cellar cleanup/retirement and shared object-store boundaries | Explicit expiring/deleting ledger, irreversible admission fence, minimal permanent receipts, bounded GC and complete-root isolated restore |

Implementation acceptance must also inject run initialization failure after
capture, cancel before start, cancel after exit before publication, concurrent
reruns, parser expansion attacks, quota exhaustion across many repositories,
expiry during active log reads/uploads, source-root expiry during admission,
host authorization loss during a network partition, and application upgrades
while old profile cleanup is pending. Every case must have one recoverable
decision, truthful output, retained cleanup and an unsuccessful requirement
unless a fully eligible success had already committed.
