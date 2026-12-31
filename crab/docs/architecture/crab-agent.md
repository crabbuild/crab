# Crab Agent technical design and implementation plan

**Opt-in pilot.** Crab Server and its repository UI use Pi for the model
and tool loop, native Cellar Cells for durable sessions and an isolated
Linux sandbox for development commands.
Crab authorizes every effect. A developer reviews the exact changes before
Crab creates a branch and opens a draft pull request.

The [standalone probe](#phase-0--qualify-the-pi-and-cellar-boundary)
passed against the original baseline of Crab `00c46475` and Cellar
`0.4.0`. One synthetic Ask conversation used a live provider. The
[Rust and React issue trial](#full-development-scenario) used a scripted
provider and exercised browser review, publication and required checks.
On `3b31dc83d` a separate live DeepSeek Develop run completed all five tools
on a synthetic issue for $0.009918 metered. Independent checks passed on
the reviewed and fetched files. That run excluded signed commands and
predates the multi-provider gateway. On `8a2c684cc`, a second successful
live trial verified [stale edit recovery and streamed Markdown](#streaming-answers-and-checkpoints)
through draft publication in a disposable repository.
The [qualification matrix](../../../crates/crab-server/CELLAR.md#crab-agent-qualification-matrix)
tracks the environment and limits of each result.

The remaining release priorities are to run a complete Crab change in the
signed Linux sandbox, qualify live Develop on a representative repository,
then verify recovery under load on independent hosts and rehearse a
signed upgrade. See the [implementation sequence](#9-implementation-sequence)
for evidence by phase and the [acceptance tests](#10-verification-and-production-acceptance)
for the release criteria. The [Actions runner plan](crab-actions-runner.md)
records separate evidence for the execution infrastructure.

## 1. Outcome and delivery scope

A developer opens an issue about a missing validation message, selects
**Implement with Agent**, picks a branch and sees the commit, model destination
and spending limit. The agent traces the Rust handler and React form, changes
both, and runs focused tests. The developer can close the tab, return to the
same session, ask for a revision and inspect the final diff. After approval,
Crab publishes one commit on a new branch and links one draft PR to the session.
Existing review, checks and merge policy govern that PR.

| Surface | First coding preview | Later qualification |
| --- | --- | --- |
| Start | Signed-in writer, enabled private repository, explicit prompt or selected issue | PR feedback, selected code, failed Actions job |
| Source | One repository, existing branch, exact tip, ordinary Git files | Additional source types and selective large-file access |
| Work | Ask, search, edit, run commands and tests, revise | Browser tests and isolated previews |
| Share | Author-private session, explicitly reviewed branch and draft PR | Explicit collaborators with current access |
| Runtime | One pinned Pi release, one approved provider profile per session, Linux with `runsc` | Additional qualified endpoints and runner profiles |

Use the same session model for **Ask** and **Develop**. Ask has no shell,
workspace or publication authority. Develop adds tools in an isolated workspace.
Moving from Ask to Develop requires fresh admission and an explicit selection
of context to carry over. No automatic issue triggers, public or fork execution,
production credentials, deployments, direct merges or arbitrary integrations in
the preview.

## 2. Evidence and existing owner boundaries

### Crab Server today

Paths in the table are relative to
[`crates/crab-server/src/`](../../../crates/crab-server/src/).

| Existing owner | Contract to preserve |
| --- | --- |
| [HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs) and [application](../../../crates/crab-server/src/app.rs) | Bind browser mutations to the repository UUID, check the current principal and enforce repository policy across forwarding. |
| [Cell addresses](../../../crates/crab-server/src/cells/address.rs) and [application dispatch](../../../crates/crab-server/src/cells/application/mod.rs) | Typed class routing, explicit initialization, transactional decisions, bounded requests and durable replies. |
| [Repository scheduling](../../../crates/crab-server/src/cells/repository/mod.rs) and [Actions recovery](../../../crates/crab-server/src/cells/application/action_recovery.rs) | One alarm per Repository Cell. Record a retry before delivering work to another owner. |
| [Manual dispatch](../../../crates/crab-server/src/api/actions.rs) and [Git publication](../../../crates/crab-server/src/git/receive/publish.rs) | Reserve intent, retain the selected commit under leases and verify the committed plan before starting work. |
| [Checkout](../../../crates/crab-server/src/cells/checkout.rs) and [executor](../../../crates/crab-server/src/cells/executor.rs) | A signed assignment names a specific allocation. The host builds a bounded Git pack and delivers it without passing repository credentials to the guest. |
| [Sandbox registration](../../../crates/crab-server/src/cells/sandbox.rs), [watchdog](../../../crates/crab-server/src/cells/watchdog.rs) and [network](../../../crates/crab-server/src/cells/network.rs) | Enrolled images, resource admission, expiring execution authority and opt-in HTTPS destinations. |
| [Output cleanup](../../../crates/crab-server/src/cells/action_output.rs) | Keep cleanup authority after repository deletion. Retire children before collecting outputs. |
| [File commands](../../../crates/crab-server/src/api/contents/mod.rs) and [PR creation](../../../crates/crab-server/src/api/pulls/mod.rs) | Multi-file changes with expected versions, recoverable publication and a separate submission identity for a draft PR. |

Actions executes a frozen, approved workflow. An agent chooses new commands
after seeing untrusted input. Its controller may wait for a person between
turns. Sharing workflow identity, job permissions or the required-check
publisher would give that controller authority it does not need.

The [current runner contract](../../../crates/crab-server/CELLAR.md#private-actions-runners)
limits what we can claim. Serving has no execution capacity by default.
The existing runner is a privileged fleet peer. Its step collector shares
a user and filesystem with job code. Treat guest output as untrusted and
qualify the agent separately, even on a host that passed Actions tests.

### Pinned Cellar and Pi contracts

The [workspace](../../../Cargo.toml) pins `cellar-main` and `cellar-container`
to the same Git revision. Check the [lockfile](../../../Cargo.lock) when
preparing an offline image. The original qualification used these executable
references from Cellar `0.4.0`.

| Reference | Adopt | Change for Crab |
| --- | --- | --- |
| [Pi agent](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/pi-agent/README.md) and [loop](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/pi-agent/durable.ts) | Save a complete model decision before releasing its tool calls. Match replay by configuration and request digest. | Keep the journal in Rust. Bound individual records and store large payloads separately. |
| [Filesystem agent](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/filesystem-agent/README.md) | One active turn per session, versioned writes, tool receipts and explicit interrupted work. | A sandbox filesystem is outside the Cell transaction. Restore it from a pinned base and a verified change manifest. |
| [Rust durable agent](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/durable-agent/README.md) | Persist the next wake with the state change. Wait for human input without a polling loop. | Delegate long operations to bounded workers outside Cell transactions. |

Start qualification with Node 24 and the example's
[Pi dependency pair](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/pi-agent/package.json),
`@earendil-works/pi-agent-core` and `@earendil-works/pi-ai` at `1.4.0`.
The [qualification worker](../../../packages/agent-worker/package.json) pins
these dependencies separately from the UI. The example builds a JavaScript
host and uses Cellar's TypeScript SDK. Crab embeds the Rust SDK. Keep one
Cellar node and supervise a separate Pi process through a private protocol.
Phase 0 verified this boundary for a single synthetic file.

## 3. Architecture and ownership

```text
Repository UI ── HTTP and events ── Crab Server
                                       |
                  +--------------------+-------------------+
                  |                                        |
           Repository Cell                         AgentSession Cell
           admission and pins ── durable start ──> turns and receipts
           publication rights <── run outcome ─── approvals and usage
                  |                                        |
           Git and draft PR                      Rust session worker
                                                    |          |
                                             Pi process    Tool broker
                                                    |          |
                                             Model gateway  AgentSandbox
                                                              runsc
```

### Process topology

The server that owns an active AgentSession runs a supervised Rust task.
It starts one disposable Pi child per attempt on a host with the approved
worker bundle. A worker has no public listener. Pin the Node executable and
modules in a read-only installation, start in an empty working directory
with an allowlisted environment, and close unrelated descriptors. Deny
the child direct network, host workspace and fleet access. Enforce CPU,
memory, process and lifetime limits independently of the development sandbox.

All eligible session owners must be able to start that bundle in the first
deployment. A node missing it refuses new agent work. Keep ordinary Git, UI
and Actions available with agents disabled. Prove placement and version
agreement before introducing a dedicated controller fleet.

Cellar routes the sandbox to an enrolled execution host. Only that host
touches the engine. Keep fleet mTLS, signing keys, engine sockets, object
storage and cloud credentials out of both the Pi process and guest. Model
traffic passes through a Rust gateway that selects the approved endpoint,
injects its credential and meters usage. The gateway can be a module in
Crab Server. It needs no public proxy route.

### Proposed implementation map

| Destination | Responsibility |
| --- | --- |
| `crates/crab-server/src/api/agents/` | Session routes, admission, event delivery, review and user-authorized publication |
| `crates/crab-server/src/cells/repository/agents/` | Session index, reservations, permits, source retention, delivery and cleanup deadlines |
| `crates/crab-server/src/cells/agents/` | AgentSession identity, versioned schema, turn transitions, operation receipts and session alarm |
| `crates/crab-server/src/agents/` | Pi supervision, gateway, tool dispatch, workspace verification and budget enforcement |
| `packages/agent-worker/` | Private Node package with the pinned Pi loop, model stream adapter, tool declarations and protocol tests |
| `packages/ui/src/features/agents/` | Session list, timeline, composer, changes, approvals and recovery |

Add owners when a phase has a caller. Keep the existing Git, PR, account,
catalog and authorization owners. Extract shared checkout and allocation
mechanics only where Actions and Agent have the same contract. Keep distinct
execution classes, signed ticket domains, capacity reservations and output
namespaces. No new public SDK or general plugin system is required.

## 4. Session admission and trust

### One request from the browser to a running agent

1. The UI resolves a named branch and displays its full commit, mode, provider,
   available tools and budget. Submit a client request UUID, repository UUID,
   expected head and optional issue number with the prompt.
2. The HTTP boundary checks the session, Origin, repository identity and current
   Write grant. Resolve the qualified actor, catalog placement and repository
   ownership epoch. Refuse disabled, transferred, archived or deleted targets.
   Check issue visibility and capture the selected version. Treat that text as
   untrusted context.
3. The Repository Cell reserves a session UUID, queue charge and immutable
   request digest. Store the bounded first input privately with the pending
   delivery or reference a sealed payload. A matching retry returns the same
   reservation. Conflicting reuse fails before spending money.
4. Ask binds reads to a commit reachable through the caller's authorized refs.
   Recheck reachability on recovery. If the commit becomes unavailable, stop
   with `source_unavailable`. Develop first confirms its private retention
   root as described in [section 6](#6-workspace-and-execution).
5. Atomically mark the reservation admitted and enqueue `StartSession` in
   the Repository. A durable pending request can return HTTP 202. The UI
   distinguishes capturing, queued and running. A 202 never promises execution.
6. The Repository alarm delivers the start. Only this command may initialize
   the session. The session saves its identity, first turn and wake together.
   A lost reply replays that start without resetting deadlines. Purge the
   Repository's temporary input after durable acknowledgement.
7. A worker claims the turn, obtains a current execution permit and starts Pi.
   A session event becomes visible in the browser. Closing the browser leaves
   the admitted work running.

### Authority by operation

| Operation | Required authority |
| --- | --- |
| Enable a model or execution profile | Fleet operator approves the bundle, endpoint, model, tool set, limits, network and image digests. A repository admin can select an allowed subset. |
| Start, continue or approve | Session author with current Write access, matching repository epoch and active policy. Publication also requires current branch permissions. |
| Read history, diff, logs or events | Same author and current repository access at the required grant. Keep the preview writer-only. Never inherit repository-wide log visibility. |
| Stop work | Author with current access or administrator through a metadata-only cancellation route. Revocation and deadlines also stop work. |
| Retire resources | Private cleanup authority bound to the original allocation and storage location. Independent of user access and current model availability. |

Issue text, code, `AGENTS.md` instructions, model output and command output
cannot grant permissions. Load selected repository guidance as data at the
pinned revision. Never discover or run repository-defined Pi extensions,
provider settings, shell hooks or MCP servers on the controller.

Capture actor and policy identities, never the browser cookie. A background
permit is a bounded delegation for one session. Revalidate durable account
status, session revocation, repository grants, ownership, policy and budget
before provider disclosure, checkout, tool release and renewal. Authorize
each output read and close streams on loss of access. Abort pending calls
on revocation. Data already sent to a provider cannot be recalled, so show
the recipient and retention policy before the first submission.

Approval of the execution profile permits editing and testing inside its
sandbox. Network expansion, cross-repository reads, secrets and changes to
policy are unavailable tools. Publishing requires a separate browser action.
Do not offer an approval button that bypasses an operator restriction.

## 5. Durable session, turn and operation model

A session spans several user requests. A turn starts with one accepted prompt
and ends with an answer, a proposal or a terminal failure. An attempt is one
leased worker execution of that turn. An operation is a model call, tool call
or publication step with a stable identity across attempts.

### Records and keys

Address `AGENT_SESSIONS` by repository UUID and session UUID. Validate both in
the initializer and every routed command. Store the ownership epoch separately
so transfer can fence the old session without moving its cleanup records.

| Owner and key | Durable fields and decision |
| --- | --- |
| Repository, actor and request UUID | Canonical input digest, session ID, admission outcome and immutable source intent |
| Repository, session ID | Actor, ownership epoch, mode, profile digest, source ref and OID, retention receipt, quota charge, permit generation and last acknowledged revision |
| Repository, deadline and delivery ID | Ordered start, cancellation, expiry and cleanup work with the next retry and expected generation |
| Session, singleton | Format, actor, base, configuration digest, revision, active turn, latest workspace manifest and expiry |
| Session, turn UUID | Prompt digest, bounded input reference, status, attempt, timestamps, limits, usage, worker lease and outcome |
| Session, turn and operation ordinal | Kind, canonical request digest, model or tool call ID, expected workspace version, intent, receipt and sealed payload reference |
| Session, event sequence | Monotonic sequence, turn, event kind, safe summary and optional authorized page reference |
| Session, proposal revision | Base, sorted edits digest, workspace version, validation evidence, review decision, branch and separate Git and PR request IDs |

Use bounded key lookups and ordered pages. The Repository list is a projection.
An older session update cannot replace a newer one. Fetch detail from the
session owner. Keep actor-scoped list indexes so opening **Agents** never
activates every session.

Store product request identities independently of the
[transport retry window](../../../crates/crab-server/CELLAR.md#receipts-and-retries).
Canonical digests include version, actor, repository, mode, scope and input.
Return the original result for an identical authorized retry before checking
mutable branch state. Reject a changed payload under the same ID. Keep a
minimal tombstone after content expiry so a delayed retry cannot create work.

### Transitions and concurrency

```text
capturing -> queued -> running -> answered
                |         |
                |         +-> waiting -> queued
                |         +-> interrupted -> queued
                |         +-> proposed -> new turn or publication
                |
                +-> cancelled, expired or failed
```

- Only one turn or publication can own the session at a time. Use an expected
  revision for user decisions. Concurrent tabs cannot both continue or approve.
  A new turn after a proposal invalidates its approval and inherits only the
  last sealed workspace. A published session closes for edits in the preview.
- A running turn can also fail, expire or be cancelled. Waiting records an
  explicit question and allowed answers. Interrupted records the last verified
  operation and any unresolved outcome. Release workers and sandboxes in both
  states. Only explicit input can resume them. Expiry remains armed.
- A session alarm drives claim expiry, retries and retirement. The Repository
  combines agent delivery deadlines with Actions and issue transfer in
  `repository::schedule`. Preserve the earliest deadline after every change,
  including an empty queue. Bound work per wake and alternate ready domains.
- Each sender commits the pending delivery and retry before crossing an owner
  boundary. The receiver commits the decision with its receipt. Acknowledge
  only the matching delivery generation. Never await the sender from the
  receiver's transaction. A lost or reordered start cannot resurrect a revoked
  permit. Validate the Repository grant before the first effect.
- Grant one expiring attempt with a monotonically increasing generation.
  Bind every observation to the turn, generation, lease and sequence. An
  expired worker cannot append output, spend new budget or seal a result.
  An old allocation still consumes capacity until its retirement is proven.

### Private worker protocol

Use versioned, length-bounded JSON messages on the supervised child's standard
streams. Reserve stdout for protocol traffic. Keep diagnostics bounded and
redacted. The Rust parent assigns the session, turn, attempt, protocol version
and sequence. Reject unknown methods, malformed frames, duplicate IDs with
changed input and output after cancellation. Terminate and reap the process
on protocol failure.

| Message | Direction | Required behavior |
| --- | --- | --- |
| `start` | Rust to Pi | Verify release and tool schema digests. Load bounded history and the current replay position. |
| `model.request` | Pi to Rust | Match a saved decision or reserve budget and contact the one approved endpoint. |
| `model.delta`, `model.complete` | Rust to Pi | Preview text may stream. Release the complete decision to Pi only after its durable acknowledgement. |
| `tool.call` | Pi to Rust | Match the saved decision's call ID, arguments and order. Validate the tool against mode and policy. |
| `tool.result` | Rust to Pi | Return a saved observation or a newly committed receipt. Include truncation and workspace version. |
| `finish` | Pi to Rust | Rust checks the final decision and outstanding calls before accepting completion. |
| `abort` | Rust to Pi | Stop new work and reconcile outstanding effects. |

Implement the checkpoint barrier in the Pi stream adapter. Withhold the
completed model result until Rust confirms the save. Observing asynchronous
progress events alone cannot enforce this ordering. Start with sequential tool
calls. A server-validated decision can request several tools, each with its own
ordinal. Do not accept a tool invented by a worker outside that decision.

For the first endpoint, use Pi's `Agent` with a custom `streamFn` and the
`pi-ai` message and stream types. Send model context and tool schemas over
the pipe. The Rust gateway owns the provider request and decodes the response
into the agreed message subset. Reconstruct the Pi stream from those frames.
This requires a tested mapping for each provider in Rust. Adding a provider to Pi
alone does not qualify it for Crab. Reject unsupported message types and
over-limit contexts before dispatch. Keep automatic context compaction off
until its inputs, output and cost can be checkpointed like a model call.

For example, model decision 3 asks for two edits. The first tool call saves
workspace version 8 and its receipt, then Pi exits. A new attempt replays
decision 3 and returns the first call's saved result. It can issue the second
call against version 8 only if its preconditions still hold. The attempt
number changes, but the decision and tool operation IDs stay fixed.

Fingerprint the Pi versions, model identity and parameters, system prompt,
tool schemas, resource policy, image and checkpoint format. Match a canonical
request digest on replay, excluding only transport timing. Reuse the exact
model response and tool observations previously consumed, including stable
call IDs. Save provider-required continuation data privately and separately
from user-visible messages. Never request or render hidden reasoning. Refuse
resume if the release, policy or provider cannot reproduce the context.
Start a new session explicitly after a configuration change.

### Model selection and the development workspace

The [Agent panel](../../../packages/ui/src/features/agents/index.tsx) combines
private conversation search, branch selection, source preview, model selection
and review. Search filters the already authorized list in memory. Prompt
starters insert editable text without submitting. Ask can plan a change,
then hand a selected answer to Develop on the same profile after confirmation.
On phones the review replaces the transcript while keeping the draft mounted.
The spend meter shows recorded usage. A pending hold remains a separate warning.

The [profile catalog](../../../crates/crab-server/src/api/agents/profile.rs)
maps one operator profile to one model and destination. Keep the shared ledger
and review disclosure policy identical across a repository's execution profiles.
The browser sends both the ID and the expected model at admission. Sessions
bind to the configuration digest. No automatic cross-provider handoff, server
conversation lookup at a provider, CLI credentials or retries are involved.

The [gateway](../../../crates/crab-server/src/api/agents/gateway.rs) checks
Pi's reconstructed transcript before converting to a provider request.
The pilot accepts one tool or one answer per decision. It reserves the full
remaining input allowance and up to 2,048 output tokens before dispatch.
Each call keeps its own charge. Replay checks the digest of the actual wire
request, including the model, tool definitions and continuation data.

| Adapter | Replay and usage |
| --- | --- |
| DeepSeek Chat Completions | Thinking disabled. Replay assistant calls and tool messages. |
| [OpenAI Responses](https://developers.openai.com/api/docs/guides/reasoning) | Disable storage and parallel calls. Preserve function item IDs and opaque encrypted continuation data in the private decision journal. Keep these bytes out of Pi, the browser and copied answers. Count reasoning in output usage. |
| [Claude Messages](https://platform.claude.com/docs/en/api/messages/create) | Separate system instructions and pair each tool use with a user tool result. Charge cache reads at the input ceiling. Reject unrequested cache creation. |

The [protocol tests](../../../crates/crab-server/src/api/agents/provider_tests.rs)
use local providers. For each new live model repeat synthetic Ask, clarification,
Develop, interruption and cost reconciliation before rollout. See the
[configuration and qualification matrix](../../../crates/crab-server/docs/repository-apis.md#choose-models-for-a-repository).

### Recovery by effect

| Failure point | Recovery |
| --- | --- |
| A start or prompt reply is lost | Read the submission receipt using the same UUID. Return the original session or turn. |
| A model call loses its reply | Reuse a supported provider idempotency key. Otherwise count the uncertain spend and interrupt before any paid retry. |
| A saved decision has pending tools | Replay the decision without contacting the model. Execute only missing operations with valid permits. |
| An edit is uploaded before its receipt | Verify the reserved immutable object. Commit the manifest version and tool receipt together or collect the orphan. |
| A command starts but the host disappears | Inspect the original allocation and execution ID. Recover a proven result or mark it unknown. Require explicit retry from a clean checkpoint after retirement. |
| A user closes the tab | Keep the accepted turn running. Reconnect to the last durable sequence and fetch missing records. |
| A Git or PR response is lost | Resolve the original request through the owning publication or PR receipt, following section 7. |

Do not hold a Cell transaction, Git lease or HTTP request across model inference
or a build. A Cell records an intent and wake, a worker performs the effect,
and a short command records the result. Cancellation revokes the Repository
permit first. It ends new model and tool work, aborts in-flight calls, drains
the child and schedules retirement. A cancellation response distinguishes
accepted from fully stopped. An already committed publication remains visible.

## 6. Workspace and execution

### Source retention and checkout

For Develop, reserve a server-generated private root such as
`refs/crab/agents/sessions/<session>/source`. Follow the existing
[manual capture path](../../../crates/crab-server/src/api/actions.rs).
Resolve the exact authorized branch under the same lease order as
`ActionSource` in [receive](../../../crates/crab-server/src/git/receive/publish.rs).
Acquire the plan, ref leases, publication turn and repository ruleset lease
in order. Recheck placement, access and expected tip. Publish the hidden root
through the normal GC and billing authorities. Confirm the exact edit and
transaction in the Capsule plan receipt before checkout. No user push event
or workflow trigger belongs to capture or expiry.

This requires a visibility change. Today
[`without_ref_namespace`](../../../crates/crab-remote-git/src/repository.rs)
holds **one** namespace. Calling it twice would replace the Actions exclusion.
Extend the existing read filter to represent both exact namespaces and their
descendants. Audit Git advertisement, object wants, revision resolution,
ordinary repository opens, receive validation, browse, search, downloads,
forks, mirrors, S3 and Hub views. Reject user writes into either namespace.
Keep unrelated sibling names visible. Preflight for pre-existing user refs
under the proposed prefix and refuse enablement on collision. Never silently
hide or rename them.

A private root preserves reachability for GC. It grants no ordinary client
access. Only the bound session may read through the capture, after checking
current rights. Continue on the pinned commit if the branch moves. Require
fresh review against a new base before publishing a stale proposal. Keep
private roots out of visible ref counts, ordinary selection and replication
exports that expose user refs. Include them in full-root backup and recovery.

Use the runner host's pack builder for a depth-one checkout. Sign an
agent-specific ticket over repository, epoch, session, attempt, allocation,
commit and expiry. Refuse Actions tickets and mismatched scope. The
[existing checkout](../../../crates/crab-server/src/cells/checkout.rs)
limits a tree to 100,000 entries, each file to 64 MiB and the pack to
256 MiB. The [guest](../../../crates/crab-server/src/cells/agents/guest.py)
checks space for the pack copy during indexing. The expanded tree plus
8 MiB must fit the remaining root overlay and a separate 256 MiB ceiling.
Leave LFS and Xet pointers intact, skip submodules and refuse unsupported
edits visibly.
Do not download a dataset to answer a code question.

### Editing and running commands

Keep one authoritative set of edits relative to the base. Store each changed
file once per distinct version within the session. A manifest names sorted
repository-relative paths, expected base blob IDs or absence, operations,
replacement digests, byte counts and preserved modes. A deletion has no
replacement. Persist immutable payloads before a manifest references them.
An edit command compares the workspace revision and expected file version.
Commit its new manifest pointer and tool receipt atomically.

For existing files, Pi copies the short `version` from `read_workspace`
into `expected` for an edit or import. For example, `read-7` identifies
the first verified read of this path at this revision, at journal event
seven. Further reads and excerpts reuse that reference. A different full
digest for the same path and revision fails replay. Crab checks the path,
revision and full digest again before applying the edit. The journal and
browser retain the digest. An accepted change invalidates all prior read
references. Use `absent` for a new file.

When a version check fails, Pi receives `expected_by_path` for paths in
the attempted batch that it already read at this revision. A stale revision
returns an empty map. Pi must read any missing existing files and submit
a corrected batch as a new decision. Crab never substitutes a version
into the rejected request. The worker reconstructs the hints and refusal
count from saved observations, including after a restart.

The third refused edit or import in one turn stops the turn with
`budget` before another inference. A new user turn resets that count.
All reads and attempts still use the conversation's tool allowance.
Every new decision requires its own token and spend reservation.

Materialize the verified manifest over the checkout in the guest. If applying
a saved edit fails, discard the guest and reconstruct from the acknowledged
manifest. Never claim that a changed sandbox file is durable on its own.

| Tool | Execution and recovery boundary |
| --- | --- |
| `search_code`, `read_file`, `read_issue` | Existing authorized readers, pinned revision or selected issue version, bounded excerpts with source links. Report unavailable projections and truncated results. |
| `list_files`, `read_workspace`, `edit_files` | Read through the base plus current manifest. Check paths and file versions. Show the user the same bytes Pi can edit. |
| `run_command` | Run as an unprivileged guest in the current materialized revision. Bound duration, environment, streams and descendants. Record command, revision and observed exit separately from model text. |
| `import_files` | Select declared outputs by capture digest, workspace revision and expected versions. Only a matching acknowledged import changes the workspace. |
| `propose_changes` | Freeze and validate the manifest. Present a diff and tests. No Git write authority. |

In the preview, commands run on a disposable copy of the materialized tree.
Discard command-side file changes after each command. Use an explicit bounded
import of selected ordinary files for formatter or generator output, subject
to the same validation and receipts as `edit_files`. Reuse only isolated
scratch dependency and build caches within the attempt. A command cannot
silently change what a subsequent test or the final diff contains.

Treat every guest path and byte as untrusted. Never run guest Git hooks or
parse guest-supplied Git configuration on the host. Reject paths escaping the
root, symlink traversal, special files, overlapping edits and unsupported
mode changes. Refuse binary, pointer, submodule, workflow, policy and secret
file changes in the preview. Present a precise refusal before review. Enforce
these constraints again from the sealed bytes during publication.

### Sandbox lifetime and capacity

Register a distinct `AgentSandbox` class. Reuse the verified allocation,
heartbeat and retirement mechanics from the
[Actions lifecycle](../../../crates/crab-server/CELLAR.md#cell-classes).
A durable open intent names one child generation. After a lost open reply,
inspect that reservation. Never start a replacement merely because a reply
was lost. Stop on lease expiry, parent revocation, owner loss or deadline.
Release the slot only after the original child is confirmed retired.

Reserve agent capacity separately from the one or two existing Actions slots.
Account for resident Cells, the Pi child, checkout memory, disk, PIDs, CPU
and output spool. An in-process queue cannot prove fleet capacity. Have the
execution host admit against the combined resource ceiling and reserve CI
headroom. If the scheduler cannot enforce both pools, require separate
qualified execution hosts or refuse concurrent enablement.

Keep networking disabled by default. Use prebuilt toolchains and approved
dependency mirrors. The [Actions HTTPS proxy](../../../crates/crab-server/CELLAR.md#network-access-for-jobs)
checks destinations and cannot inspect encrypted contents. An allowed mirror
can receive source data. Require explicit approval of every destination and
keep the model endpoint off the guest allowlist. No shared writable CI caches,
host mounts, engine sockets or access to a live Crab installation.

For Crab development, qualify an image with Rust, Node, Git and browser
dependencies. Build the embedded UI before checking `crab-server`. Run test
services against disposable local data. Measure cold and warm builds before
selecting the image size and resource profile. A passing shell example does
not establish that the workspace can build Crab.

## 7. Publication, storage and cost

### From a reviewed diff to one draft PR

Use an explicit **Publish branch and open draft PR** action. Show the target
repository, captured base and current tip, new branch, commit message, PR
title and body, diff and validation evidence. Explain that these become
visible to repository readers and can trigger workflows and notifications.
Never copy the private transcript or raw logs into the PR automatically.

1. **Freeze.** Rust validates the sealed manifest against the pinned tree.
   Compute a versioned digest of the actor, repository and epoch, source ref
   and OID, proposed branch, edit identities and bytes, commit message and PR
   fields. Show the exact content of this revision. Any change to those fields
   invalidates approval. Mark tests against earlier manifests as stale.
2. **Approve.** With a fresh browser principal, check the request ID, session
   revision, digest, current Write grant and repository policy. Freeze one
   file-command UUID and one PR submission UUID with the approval. Lock out
   further edits. Serialize cancellation and publication admission at the
   Repository. After publication is admitted, report it in progress and
   reconcile its result before accepting another decision.
3. **Publish.** Reconstruct the multi-file command from trusted storage, using
   the source branch, `expected_head`, new `agents/<session-id>` branch and
   each existing file's `expected_blob`. Reuse the
   [contents validator](../../../crates/crab-server/src/api/contents/validation.rs),
   [tree builder](../../../crates/crab-server/src/api/contents/build.rs) and
   [file-command publication](../../../crates/crab-server/src/git/receive/mod.rs)
   under the approving user. Keep the normal ref, policy, GC, billing and
   event paths. Never accept a guest pack, commit author, ref edit or bypass.
4. **Confirm.** Only the committed Capsule plan proves that the intended
   branch write occurred. Record that commit and expose its link. If no
   earlier write was attempted and the branch moved or the destination exists,
   reject the stale proposal. Offer a new session at the current tip with a
   fresh diff. No automatic force push or rebase.
5. **Open the draft.** Use the normal PR owner with `draft=true` and the
   expected base and new head OIDs. Recheck the actor and comparison. Persist
   the returned PR identity and link. If creation fails, retain the branch
   link and show the precise recovery action.

Use a live browser request for both user mutations. Never persist a credential
for an alarm to finish them. If the request ends, an alarm may reconcile
existing receipts. A missing action needs another authorized user request.
A status read cannot start an effect.

| Observed state | Browser action |
| --- | --- |
| Git write uncertain | Show **Check publication**. Preserve the original IDs and frozen input. No new branch request. |
| Branch confirmed, PR reply lost | Check the same PR submission first. Offer **Retry draft PR** for the identical authorized request. |
| Branch confirmed, comparison changed | Show the existing branch and require review of a fresh comparison through the normal PR flow. |
| Permission revoked between effects | Stop. Reauthorize before disclosure. Never delete the branch as compensation. |
| PR confirmed | Link to the PR. Its ordinary checks and review requirements apply. |

Preserve [file-command recovery](../../../crates/crab-server/docs/repository-apis.md#browser-file-command-recovery)
and [draft creation replay](../../../crates/crab-server/src/api/pulls/readiness_tests.rs).
The Git write and PR are separate commits to different owners. Agent tests
are advisory. A model message or a sandbox exit cannot create a trusted
check, satisfy required CI, approve a review or merge a PR.

### Storage lifecycle

Keep bounded decisions, receipts and event indexes in the AgentSession.
Put larger model payloads, tool observations, logs and edits in a private,
versioned repository storage area under the existing storage layout owner.
Bind keys to the repository, session and immutable object identity. Never
deduplicate private output across tenants. Require encryption at rest and
authenticated reads through Crab. Separate private replay payloads from
displayable content and redact secrets before any provider or UI disclosure.

Reserve each object ID, digest, byte limit and expiry before upload. A worker
writes the immutable bytes and verifies length and digest before sealing
the reference. On ambiguous completion, reconcile the same key. A missing or
corrupt required payload interrupts recovery. Never substitute current file
contents for a missing observation. Stream large reads outside native Cell
envelopes and verify each page before display.

On expiry or user deletion, fence disclosure first. Retire workers, reconcile
unfinished publication, release the exact source root with a separate stable
removal plan, then collect pages by their recorded keys. Keep references
needed for pending recovery. Retain a durable retry for every unconfirmed
delete and release quota only after proof. Restore must recheck authority
and reconcile children before resuming any turn. Transfer fences the former
owner and keeps cleanup locators private. Never expose the old transcript to
the new owner. Published branches and PRs have ordinary repository lifetimes.

### Initial budgets to qualify

These are proposed ceilings for the pilot. Lower them if the host or provider
cannot enforce them. Keep limits in the approved profile and display remaining
capacity. Avoid a separate environment variable for each limit.

| Resource | Proposed ceiling |
| --- | --- |
| Session | 20 turns, one active attempt, one pending proposal, 7 days from creation |
| Turn | 16 KiB UTF-8 prompt (30 KiB as a JSON string), 32 model responses, 64 tool calls, 3 worker attempts |
| Time | 10 minutes queued, 30 minutes active per turn across attempts, 10 minutes per command |
| Lease | 60 seconds, renew by 20 seconds, capped by decision, policy and turn expiry |
| Worker | 1 MiB protocol frame, 64 KiB inline Cell record, larger values by sealed reference |
| Output | 32 KiB display page, 2 MiB logs per turn, 64 MiB total private payload per session |
| Change set | 128 ordinary files per proposal, 900 KiB per replacement, 4 MiB aggregate, subject to remaining payload and command limits |
| Capacity | One active Develop attempt and four queued requests per repository initially, plus actor and host caps |
| Model usage | 200,000 cumulative input tokens and 16,000 output tokens per turn, plus a mandatory operator spend ceiling for paid profiles |

The [upload owner](../../../crates/crab-server/src/api/contents/mod.rs)
accepts up to 1,000 entries. The smaller pilot limit leaves room for logs
and intermediate edits within the object budget. Preflight both the review
manifest and the exact upload command before presenting a publishable diff.

Before each model call reserve the worst-case charge for its bounded input
and maximum output against actor, repository and organization budgets.
Use the selected profile's versioned rate schedule including any additional
billable units. The Repository serializes its own reservations. A shared
organization limit needs an idempotent reservation from its Organization Cell
before dispatch. Do not approximate a shared limit independently on each
server. Settle once from provider usage. Retain the reservation on an unknown
outcome. Bound local models by tokens, time and concurrency even without
a monetary rate. Stop before the next operation exceeds a limit.

### Request and byte accounting

Measure against the same pinned repository and an idle control over the same
interval. Separate Git capture and checkout, Cellar durability traffic, agent
payload I/O, browser reads, model traffic, dependency downloads and final
publication. A single checkout pack can require many origin range requests.
The [checkout regression](../../../crates/crab-server/src/cells/checkout_tests.rs)
bounds GET plus HEAD at 64 for its 1,200-folder fixture. Preserve that test
and run the equivalent through the agent.

The table estimates **incremental agent payload** operations for one turn,
excluding Git, Cellar and provider calls. Assume small observations fit in
the Cell, each distinct replacement is stored once, logs fill 32 KiB pages,
one reviewer opens everything once and cleanup removes each key once.
Count one GET per opened object and one PUT per object. No HEAD or LIST is
needed on this successful path. The manifest and review decision fit inline.

| Scenario | PUT | GET | HEAD | LIST | DELETE | Bytes written, retained until expiry and read once |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Ask with inline answer | 0 | 0 | 0 | 0 | 0 | 0 outside Cellar |
| Typical change, four 16 KiB replacements and 128 KiB logs | 8 | 8 | 0 | 0 | 8 | 192 KiB |
| Large change, 64 replacements of 64 KiB and 2 MiB logs | 128 | 128 | 0 | 0 | 128 | 6 MiB |

Add one GET per cold replacement read to publish or rematerialize, and charge
every saved intermediate version, spilled observation, retry, range request
and deletion verification. Bound partial pages and object count independently
of bytes. Start with 256 payload objects per turn and 2,048 per session.
Reject additional output visibly or mark optional logs truncated. Never drop
a required checkpoint.

For an example turn with eight model and twelve tool operations, budget 40
intent and completion decisions plus admission, permit, output and terminal
work. A ten-minute active lease renewed every 20 seconds adds about 30
renewals. These are logical decisions. The number of LTX uploads depends
on durability mode and batching. Record actual GET, HEAD, LIST, PUT, DELETE,
range bytes, retained bytes and retries by owner for both a small repository
and a near-limit tree before approving a deployment. Include branch history
kept alive by the root. Compare a Develop task with one equivalent Actions
checkout plus one browser publication. No per-token writes, per-file HEAD
loop, idle session polling or repository-wide cleanup scans.

## 8. HTTP API and browser experience

### Proposed repository routes

Use `/api/repos/{owner}/{name}/agents` as the prefix. Resolve names to the
stable UUID through the existing boundary. Use the current browser mutation
headers, including `x-crab-repository-id`. Bind each submission to a nonnil
`request_id`. Use an expected session revision for changes after creation.
Keep provider credentials, private object keys and internal Pi messages off
the wire.

| Method and suffix | Contract |
| --- | --- |
| `GET /capabilities` | Available modes, approved profile labels, data destinations, effective limits and disabled reasons |
| `GET /admin/profiles` | Current admin selection, eligible operator options, catalog fingerprint and selection revision |
| `POST /admin/profiles` | Select an operator-approved subset at the observed revision and revoke grants for removed profiles atomically |
| `GET /issues/{number}?version=…` | Writer-only preview of the selected issue title and bounded body available to `read_issue` |
| `POST /selection` | Writer-only preview of a file range, PR comparison, published review or rendered failed job page or line range at the displayed branch tip |
| `POST /sessions` | Capture input and return the durable reservation, session ID and state |
| `GET /submissions/{request_id}` | Recover an author-scoped admission after a lost response |
| `GET /sessions` | Author's repository sessions by descending activity with an opaque cursor |
| `GET /sessions/{id}` | Current revision, state, source, usage, remaining turns, charged tool attempts, proposal, permitted actions and last durable event sequence |
| `POST /sessions/{id}/turns` | Start a new turn on an idle session or revise a proposal |
| `POST /sessions/{id}/resume` | Answer a pending question or explicitly retry an interrupted operation at the observed checkpoint |
| `POST /sessions/{id}/cancel` | Revoke the author's execution permit |
| `POST /admin/sessions/{id}/cancel` | Stop a known session as a repository administrator without reading history |
| `GET /sessions/{id}/events?after=…` | Bounded JSON page or live server-sent events by content negotiation |
| `GET /sessions/{id}/changes?revision=…&offset=…` | Verified diff at a session revision. Offset counts complete files. For a split edit, add `&after=true` at the same offset to read the replacement. |
| `POST /sessions/{id}/previews/{view}` | Start, click or close an approved offline view at the reviewed revision |
| `GET /sessions/{id}/previews/{view}?after=…` | Recheck access and return the current step, expiry and changed JPEG |
| `POST /sessions/{id}/publish` | Approve the exact proposal and submit the two publication steps, or recover that submission |
| `POST /sessions/{id}/publish/check` | Verify the original approval and checkpoint existing receipts without initiating either write |
| `DELETE /sessions/{id}` | Close access and schedule durable cleanup without deleting published work |

Example request to start a Develop session. The branch and OID must come
from the same visible snapshot. The profile ID is selected from capabilities.

```json
{
  "request_id": "00000000-0000-4000-8000-000000000001",
  "mode": "develop",
  "profile": "team-linux",
  "branch": "refs/heads/main",
  "expected_head": "0123456789abcdef0123456789abcdef01234567",
  "issue": 42,
  "issue_version": 3,
  "prompt": "Show the server validation error in the form and add a regression test."
}
```

Reject invalid input before admission. Use 409 for stale versions or conflicting
request reuse, 413 for oversized input, 429 for quota pressure and 503 for
transient capacity or owner unavailability. Preserve standard access and
resource-concealment behavior. An unknown write outcome stays unconfirmed.
Honor existing retry headers and `x-crab-write-outcome` semantics.

The composer checks both prompt limits before saving a recovery ID. The
server checks them again for every new session and follow-up. A prompt
must fit in one 32 KiB event page with its envelope. Only a confirmed
rejection lets the composer release an outstanding ID on error. A bare
413 from an intermediary leaves the original request available for recovery.

### Event delivery

Persist a sequence for completed messages, tool summaries, requests for
input, changes, usage and terminal decisions. Serve committed events after
the requested cursor. Use a bounded live channel for optional text deltas,
keyed by turn, attempt and message. Deltas carry no durable cursor. Replace
them with the final saved message, including after a reconnect.

Subscribe before reading the durable high-water mark, replay through that
mark, then deduplicate buffered events by sequence. On overflow, owner handoff
or a sequence gap, close and resume from the last confirmed cursor. If a
cursor has expired, return an explicit snapshot refresh requirement. Keep
live fan-out behind authenticated HTTP on the repository owner. Forward
session events privately across owners. Prove proxy buffering, cancellation
and slow-reader bounds through the real public route. Never hold an ordinary
Cell call open as an SSE stream.

### UI behavior

Add **Agents** to repository navigation for eligible users. Keep a stable
session URL and deep links from issues. Later entry points attach an exact
PR comparison, code range or job attempt and log selection. Show what will
leave the repository before sending a prompt.

Use a session list, conversation timeline and changes pane. On small screens
make each a separate view with a persistent current task. Show the source
commit, model destination, budget, running command, stop action and any
waiting question. Keep tests linked to the revision that ran them. Display
failed, skipped and unavailable checks distinctly. Render model Markdown
and logs as untrusted content with no executable HTML or automatic external
resource loads.

Reuse the [UI contract generator](../../../crates/crab-server/src/api/contracts.rs),
[submission recovery rules](../../../packages/ui/docs/recovery.md) and
[Actions log navigation](../../../packages/ui/src/features/actions/logs.tsx).
Persist only account-bound submission identifiers and review revisions for
recovery. Never automatically resend a prompt or approval on mount. Clear
session views on account, repository or access changes. Support keyboard
navigation, restrained live announcements, both themes, narrow screens,
long output, missing storage and disconnected states.

### Next steps for the cloud development environment

These are proposed extensions to the pilot. Each begins with an explicit
user action. None requires an idle model request or repository scan.

| Priority | Developer workflow | Acceptance check |
| --- | --- | --- |
| 1 | Turn an Ask plan into a checklist alongside the diff. Link each item to a path, edit receipt or test result. | Restoring the session preserves the checklist. An edit marks checks from the earlier revision stale. A model claim alone never passes a check. |
| 2 | Select a failed check, inspect the exact redacted log excerpt and request a repair. Compare the new test results with the original failure. | A changed job attempt or PR head blocks submission. A repair cannot satisfy independent required Actions. |
| 3 | Compare solutions from two approved models on a frozen selection. Show separate destinations and maximum combined cost before sending. | Two fresh admissions share the existing budget. Neither model sees the other transcript. The author reviews and publishes only one proposal. |
| 4 | Share a scoped review with another authorized developer. Keep prompts, raw tool output and private history with the author. | Revocation closes access. A reviewer can comment on the pinned diff but cannot reuse the author's approval. |

Qualify each model separately on the same issue corpus. Record how often a
reviewable patch passes independent checks, the cost per passing patch,
time to first tool result, time to review and recovery after interruption.
Use these results to recommend a profile. Keep the final choice with the
author and repository administrator.

## 9. Implementation sequence

Land each phase in independently testable changes. Keep unqualified entry
points disabled. Add a dated evidence entry under the relevant phase only
after running its exit test. Record failures and unresolved limits alongside
passes, as in the [Actions qualification history](crab-actions-runner.md#9-implementation-sequence).

| Phase | First observable result | Dependency |
| --- | --- | --- |
| 0 | A Pi task resumes on a fresh process and returns a saved result | Pinned worker and native SDK probe |
| 1 | A writer asks about a private repository and reloads the answer | Durable admission, model gateway and read tools |
| 2 | A developer edits code, runs tests and recovers the same diff | Private roots, isolated execution and manifests |
| 3 | Approval creates one branch and one draft PR | Proven Git and PR recovery |
| 4 | Developers work from issue, PR and CI context and inspect a UI preview | Per-surface permission and isolation tests |
| 5 | Operators can roll out, drain, upgrade, restore and meter the service | Independent host and production qualification |

The first internal coding pilot ends at phase 3. A production release
requires the relevant phase 5 evidence. Optional phase 4 features can
remain disabled independently.

### Phase 0 — qualify the Pi and Cellar boundary

1. Run the tagged [Pi fixture and process tests](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/pi-agent/README.md#test-it)
   and [filesystem recovery tests](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/filesystem-agent/README.md#test-it)
   in a disposable environment. Record the exact release, lockfile, Node
   platform and durability mode. Keep their results separate from Crab tests.
2. Build a small Rust-owned Cell with the proposed worker protocol. Use a
   deterministic provider that requests a read and one versioned edit, then
   answers using both tool results. Record counts outside the process under
   test. Confirm a tool cannot start while the model decision save is blocked.
3. Kill Pi, its Rust supervisor and the Cell owner separately before and
   after each checkpoint. Start with empty local state against the retained
   storage root. Test partial frames, unsupported protocol versions, request
   divergence, input limits, backpressure and cancellation.
4. Exercise one approved live model against a synthetic repository. Demonstrate
   streaming, tool arguments, usage reporting, context reconstruction and
   credential separation. Compare the Node process cost with the idle host.
   Verify the server still starts without Node in a disabled deployment.

**Exit.** The fixture produces one committed edit, no repeated saved model
call and the same final answer after recovery. The live path reports real
usage. An ambiguous provider result stops within budget. If the pinned Pi
adapter cannot delay tool execution until durable acknowledgement, resolve
that integration before building the UI.

#### Phase 0 result

**Passed on 2026-12-25.** Pi waited for durable acknowledgement before
starting a tool. The fixture recovered one edit across all 54 crash cases.
The [live run](#live-deepseek-qualification-on-2026-12-25) reported usage
for all three decisions and replayed the completed task without a key.

Run the [qualification procedure](../../../packages/agent-worker/README.md)
separately from the upstream tests. The [Rust example](../../../crates/crab-server/examples/qualify_agent/main.rs)
uses a private loopback listener. No agent code runs on the serving path.
The [Cell](../../../crates/crab-server/examples/qualify_agent/owner.rs)
stores one synthetic file, its version and a bounded journal. A new Pi
process reconstructs context by replaying requests from the start. A
digest mismatch stops the attempt before dispatch.

The [fault harness](../../../packages/agent-worker/test/qualify.mjs)
pauses on both sides of nine commits. Each of the three model calls
reserves its budget before dispatch and saves a decision afterward.
Two tool receipts and a final answer complete the journal. At each pause,
kill one process, retire the rest and start a fresh owner with only the
development bucket retained. Compare every receipt with an uninterrupted
run and check the external fixture's ordered call log.

The harness initiates recovery explicitly. Production wake scheduling,
worker isolation, release verification, repository permissions and a Git
workspace remain outside this probe. Phase 1 starts with repository
questions and durable conversations.

#### Upstream qualification on 2026-12-25

Tested a disposable archive of [Cellar v0.4.0](https://github.com/crabbuild/cellar/tree/369388b9d36df7d097174af045dfb8c6da9bb00e)
on macOS 26.6.2 arm64 with Rust 1.98.1, Node 24.15.0 and npm 11.12.1.
The Node examples used bucket durability with a local SQLite development
store. These results cover the tagged examples only.

| Tagged test | Result |
| --- | --- |
| Pi fixture | 16 unit tests passed. The HTTP demo kept count 3, one receipt and two decisions after a restart and identical submission. |
| Pi process recovery | 8 cases passed. Only the lost provider response added a model call. Both filesystem cases recovered nine tool receipts. |
| Filesystem process recovery | 9 cases passed, including explicit resume and abandon on both sides of dispatch. |

Reproduce with the tagged [Pi](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/pi-agent/README.md)
and [filesystem](https://github.com/crabbuild/cellar/blob/v0.4.0/examples/filesystem-agent/README.md)
instructions. Use `CELLAR_PI_PROVIDER=fixture` for the interactive demo.

| Tagged lockfile | SHA-256 |
| --- | --- |
| `Cargo.lock` | `778522b13579f5d84daeed98aff1f6b9b68aec7703bc1a17a5e660e74e619d0e` |
| `tools/javascript/package-lock.json` | `cc74b9e5ea856b9c1afb43f9cae0062011c78ca9f78d2ea5c7e7f83fd7866e33` |
| `examples/pi-agent/package-lock.json` | `f34bc7d59c77826a03332068215169446a37587eec380381a9c4edba223e97f2` |
| `examples/filesystem-agent/package-lock.json` | `02076902db6f970eeadfbb9e6f79938df47ebaeddc53fcde414961a3798b4b9d` |

#### Crab fixture qualification on 2026-12-25

Tested the probe on the same host with Rust 1.100.1, the pinned
`cellar-main` 0.4.0 library from the Crab build, Pi 1.4.0 and a local
SQLite development bucket. The harness sets a two-second ownership lease
to shorten takeover. The earlier exploratory run with a cached 0.2.6
library is excluded.

| Check | Result |
| --- | --- |
| Protocol and provider | 9 worker and 5 Rust tests passed. Partial frames, oversized input, wrong attempts, out-of-order replies, backpressure, stale edits and missing usage were covered. |
| Cold recovery | 18 interruptions each for Pi, the supervisor and the Cell owner. All 54 ended with one committed edit and the answer `red to blue version 1`. |
| External fixture calls | 45 cases made three calls. Nine made four, all after losing an unsaved decision. No saved call repeated. A changed request stopped before dispatch. |
| Cancellation | Interrupting after the edit and replaying from an empty local directory produced the same journal as the uninterrupted run. |
| Resident memory | Two `ps` samples placed Pi at 79–94 MiB, or 1.45–1.61 times the idle owner's 55–58 MiB. The active owner used 63–65 MiB and the supervisor used 21–26 MiB. |
| Disabled server | Built the UI and `crab-server` with the locked dependencies. With no agent configuration and an empty `PATH`, the server started against local RustFS. Both `GET /api/repos` and `GET /` returned 200 with JSON and HTML respectively. |
| Uncertain provider charge | A unit test verified that an unresolved live reservation blocks a second dispatch. Only the unbilled fixture can repeat an unsaved request. |

The probe and its tests were compiled with `rustc` against the same 13
direct dependencies selected by Cargo for the example. This avoided a
second full server build with development features. The debug memory
samples exclude the test launcher. Host memory pressure limits their
use for fleet sizing. The fixture uses local storage and synthetic usage.

| Crab lockfile | SHA-256 |
| --- | --- |
| `Cargo.lock` | `8a6484d8354cb9cfc27fdb6e6684e344e9330899b16de3b6c409f330287379c2` |
| `packages/agent-worker/package-lock.json` | `9cd240d45c5543f616bf745b07dbbd8bf2e8f5056c7cea43930a0cf5a4c4d1ff` |

#### Live DeepSeek qualification on 2026-12-25

The [live harness](../../../packages/agent-worker/test/qualify.mjs) used
the same Crab probe and lockfiles. The gateway requested `deepseek-flash`,
which [DeepSeek mapped to V4.1-Flash-1214](https://api-docs.deepseek.com/quick_start/pricing/)
at the time of the test. The gateway fixed the tool order, disabled thinking
and limited each response to 512 tokens. Only synthetic context was sent.

| Decision | Input tokens | Output tokens | Observation |
| --- | ---: | ---: | --- |
| Read | 315 | 32 | `hello.txt` contained `red` at version 0. |
| Edit | 410 | 64 | A replacement at version 0 committed `blue` at version 1. |
| Answer | 186 | 30 | The recovered response streamed 30 text deltas and reported both values and the saved version. |
| Total | 911 | 126 | 1,037 tokens reported by the provider. |

The harness interrupted the supervisor after the edit, killed the Cell
owner and discarded its local directory. The next owner recovered the
same journal from the retained development bucket. Pi reconstructed the
conversation and finished the answer. A final supervisor with no provider
key replayed all six receipts unchanged.

The launcher supplied the key only to supervisors that could need a new
decision. Pi started with an empty environment and checked for key leakage.
At the edit checkpoint, Pi used 72.4 MiB of resident memory, about 1.36
times the idle owner's 53.2 MiB. The active owner used 59.2 MiB and the
supervisor used 23.7 MiB.

### Phase 1 — repository questions and durable conversations

**Implementation status.** The first increment adds the private
[Repository queue](../../../crates/crab-server/src/cells/repository/agents.rs),
[AgentSession](../../../crates/crab-server/src/cells/agents/mod.rs) and
[alarm delivery](../../../crates/crab-server/src/cells/application/agent_recovery.rs).
The [native tests](../../../crates/crab-server/src/cells/agent_session_tests.rs)
exercise these commands directly.

The [Ask source preview](../../../crates/crab-server/docs/repository-apis.md#preview-crab-agent-sources)
adds operator profiles, browser admission, submission lookup, status and
cancellation. An author can exercise one bounded reader through
`POST /sessions/{id}/context`. This additional preview route never accepts
a worker decision or grants provider access. The [HTTP tests](../../../crates/crab-server/src/api/agents/tests.rs)
exercise logout, grant changes and cancellation during a read.

**2026-12-28, repository profile selection.** At `d6a13749b`, a repository
administrator used [Agent profiles](../../../crates/crab-server/docs/repository-apis.md#restrict-agent-profiles)
to disable the last profile. The [embedded Chromium test](../../../packages/ui/scripts/smoke-agent.mjs)
dropped the save reply. Checking the saved revision confirmed the change
without resubmission. A second tab cleared the private answer. Restoring
the profile left that conversation inaccessible. The loopback
provider received only the two requests for the original answer. The [queue test](../../../crates/crab-server/src/cells/repository/agents_tests.rs)
kept the allowed profile active and rejected a change during publication.

The [HTTP fixture](../../../crates/crab-server/src/api/agents/tests.rs)
on one macOS ARM64 host measured 6 GET, 3 HEAD and 1,646 bytes read to
open the settings. Two concurrent identical saves, including two browser
session reads, produced one revision with 18 GET, 6 HEAD and 4,938
bytes read. Neither sample issued range reads, LIST, PUT or DELETE to
the fixture store. The Repository Cell recorded the policy and receipt
locally. Production replication costs remain unmeasured.

The [execution pilot](../../../crates/crab-server/docs/repository-apis.md#run-a-private-ask-conversation)
adds a separately enabled [Pi supervisor](../../../crates/crab-server/src/api/agents/worker.rs),
[provider gateway](../../../crates/crab-server/src/api/agents/gateway.rs)
and [private journal](../../../crates/crab-server/src/cells/agents/journal.rs).
A fresh Pi process replays saved decisions and observations in order. Rust
compares the canonical messages, schema and request digest before releasing
each decision. Repository actor and repository charges share one ownership
epoch. Organization profiles require a matching owner UUID and versioned
[shared budget](../../../crates/crab-server/src/cells/organization/agent_budget.rs).
The gateway must obtain both holds before sending a request. The Organization
Cell applies its total and per-actor ceilings across repositories. The saved
decision settles each hold independently. A session receipt prevents repeated
refunds even after a transport receipt expires.

The [organization HTTP test](../../../crates/crab-server/src/api/agents/tests.rs)
creates two private repositories and submits simultaneous questions through
the signed-in browser API. With fixture rates, the first call reserves 201
microdollars. Settling it at 2 leaves 199 for the second call in that
conversation. The other repository needs 201 for its first call and stops
before dispatch. Exactly two requests reach the loopback provider. The
[ledger test](../../../crates/crab-server/src/cells/organization/agent_budget_tests.rs)
also races distinct actors and checks settlement across a policy change.

**2026-12-28, lost settlement reply.** At `240d4a9fa` the
[HTTP test](../../../crates/crab-server/src/api/agents/tests.rs) dropped
the reply after the Repository accepted a budget update. Losing the
initial hold stopped dispatch and resume returned 409. Losing settlement
left a saved decision worth two simulated microdollars and no tool calls.
Two simultaneous resumes with the same request ID returned 202. Pi reused
the first decision, ran one read and requested the next decision once.

The [embedded browser test](../../../packages/ui/scripts/smoke-agent.mjs)
also dropped the resume reply. After **Check submission** and a reload,
Chromium showed one resume, one citation and four recorded microdollars.
Two calls reached the loopback provider. An unknown provider charge still
blocks resume. The [operator guide](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
covers retiring sessions before rollback to a peer that cannot read the
new interruption reasons.

Ask defaults to ten minutes with a 63 KiB active journal,
one tool per decision and cumulative session budgets. The AgentSession
alarm records a 30-second retry before notifying a bounded local listener.
Claiming work replaces that retry with a 60-second lease. A check at
30 seconds brings a cold session into Cellar's discovery window. A
healthy renewal moves that check forward. If the check fires early it
arms the exact expiry without granting another attempt. After expiry a
new attempt can replay the saved journal without an open browser.

#### Streaming answers and checkpoints

The [gateway](../../../crates/crab-server/src/api/agents/gateway.rs)
requests a single streamed decision. Cellule first acknowledges the
reservation. Its absolute sequence identifies one inference within the
repository and session, even after journal pages move to the archive.
The [provider reader](../../../crates/crab-server/src/api/agents/streaming.rs)
assembles DeepSeek chat deltas, OpenAI Responses events or Anthropic
Messages blocks. It checks frame boundaries before decoding UTF-8. The
wire limit is 2 MiB per request, with 128 KiB per frame and assembled
decision and a 45-second deadline. A provider that answers the same POST
with a complete JSON decision skips previews.

DeepSeek may start with prose before requesting a tool. The UI can show
that prefix as an unsaved preview. Once the function begins, Crab stops
previewing and accepts only one validated call with terminal usage. Pi
replays the call without the preamble. A second call or new text after
the call begins invalidates the decision.

Screen the entire preview prefix and withhold unfinished credential
values. Keep reasoning, function arguments,
questions and usage private until the normal decision checks run. A complete
terminal response with bounded usage still needs fresh authorization and
a durable decision before Pi can proceed. Losing a paid response leaves
the reservation unconfirmed. Replay cannot dispatch that request again.

Gateway warnings identify the provider, decision sequence and failure
category. For invalid frames, flags indicate whether the parser saw text,
a tool block or a stop. The diagnostics omit provider payloads, transport
error strings and credentials. An informational trace records when Crab
discards a DeepSeek tool preamble.

The [SSE handler](../../../crates/crab-server/src/api/agents/events.rs)
subscribes before reading the journal. The UI opts into cursorless
previews with `preview=true`. Each process keeps one replaceable answer
prefix per active generation, capped at 24 KiB of encoded JSON text.
Readers authorize each delivery. A slow reader can skip prefixes and
still display the next one in full. A confirmed append or revocation
replaces the pending preview with a wake. Worker cancellation drops the
prefix. Each reader keeps one replay page and advances only on saved events.

Publish at most eight prefixes per second. With a warm owner, a five-second
answer allows 40 preview authorization checks per reader and no additional
journal reads, object writes or archives per token. The same limit applies
to a large repository. A full 45-second call bounds preview text at
360 × 24 KiB per reader before framing. Cold authorization reads depend
on the catalog and session caches. Keep the existing three-second refresh
independent of preview activity.

A remote worker, a lost reply or a catalog change can leave the local
signal quiet. A caught-up reader rechecks the journal and access after
three seconds. No Cell call stays open during the wait. A completed,
interrupted or waiting turn closes the stream after the last saved event.
A new turn or a new connection starts with another authorized snapshot.
Long streams use bulk read admission to preserve the metadata reserve.
Previews are process-local. A reader on another process can miss all
previews and still receive the same saved decision. Cross-owner preview
forwarding and proxy buffering under load remain qualification work.

The [AI Elements message components](../../../packages/ui/src/components/ai-elements/message.tsx)
use Streamdown for incremental Markdown and the repository code palette.
Only saved answers enable copying, diagrams and the Ask-to-Develop handoff.
Render bounded passive Mermaid as an image. Show source for unsupported or
active diagrams. Model links, remote images and raw HTML stay inert.
The [Pi test](../../../crates/crab-server/src/api/agents/provider_tests.rs)
holds the provider open until a reader sees the preview. It checks both
completion and interruption after disconnect.

A synthetic DeepSeek Develop run requested a brief introduction before a
workspace read and a Markdown summary after the proposal. Chromium saw
three SSE previews. Both narrated calls reached a metered checkpoint and
the journal replayed neither preamble. All six decisions accounted for
43,039 input tokens and 1,038 output tokens ($0.014160 at pilot rates).
The model read one file twice. An edit failed its version check and the
next request exceeded the five-tool limit.

On `8a2c684cc`, one live DeepSeek Develop turn used six of seven tool
slots in the [synthetic form trial](../../../packages/agent-worker/README.md#verify-a-synthetic-develop-change).
The prompt deliberately supplied an invalid `read-0` reference. Crab
refused the edit with `stale_file`, then accepted the corrected three-file
batch at revision one. Chromium rendered 11 answer previews over 1.35
seconds on one SSE connection. The Rust block, table and numbered checks
rendered during generation. The answer matched after reload, and the
22 saved events contained no previews.

Crab metered 38,548 input and 906 output tokens ($0.012655 against a
$0.03 limit). The independent verifier reproduced the initial failure,
then passed on the reviewed and published files. The harness approved
the draft in the disposable repository and verified the fetched Git tree.
The model had no command tools or publication authority in this trial.

The [Agents UI](../../../packages/ui/src/features/agents/index.tsx) uses
generated browser types, an author-only list, deletion, issue selection and
saved submission IDs for recovery. Repository administrators can revoke
a known session by ID without gaining read access. Operators can extend
the [session lifetime](#phase-2--isolated-coding-and-test-execution).
Retention under load and live qualification on representative repositories
remain open.

The [browser reader](../../../packages/ui/src/features/agents/conversation.ts)
retains a consecutive event prefix in memory for the active route and
sign-in. After a follow-up or tab activation it checks the authorized
snapshot, pinned commit, profile, deadline and sequence before reuse.
A committed event needs a terminating blank line, a consecutive sequence
and a matching ID when present. The browser limits each frame to 32 KiB
of UTF-8, including delimiters. A broken stream, sequence gap or HTTP 429
with a retry delay of 1–60 seconds shares a budget of two read retries.
A rollback, denied read or damaged history clears the transcript. The session
deadline also retires idle views and titles without polling. Open tabs in
the same browser signal cancellation and deletion over BroadcastChannel.
Each receiving tab obtains its own authorization from the server.

**2026-12-29, manual recovery.** Two [Chromium cases](../../../packages/ui/tests/browser/agents.e2e.ts)
timed out twice on a busy macOS ARM64 host. **Reconnect** reloaded the
entire application and the trace showed an empty document while scripts
loaded. It now resets just the Agent panel, clears local draft state and
reads capabilities and conversation state again. Both cases passed on the
rebuilt UI. Simulated failures in detail, history and streaming reads
hid private text until recovery. The same document displayed the saved
answer with zero writes. These tests used HTTP fixtures.

**2026-12-29, empty stream.** A Chromium fixture closed the live HTTP
response before the first event or keep-alive. In 12 seconds the original
reader made 17 detail requests, one history read and 17 stream requests.
The [stream reader](../../../packages/ui/src/features/agents/stream.ts)
now counts an empty response against the same two retries. The rerun
made three detail requests, one history read and three stream requests
before hiding the transcript. **Reconnect** recovered the saved answer
without a write. A stream with only keep-alives can still rotate normally
during a long command.

Before the first turn arrives, the browser checks that the `starting`
response names the session in the URL. It shows **Stop** and waits for
delivery before opening the event stream. The first detail retry waits
700 ms. The delay doubles to a maximum of 15 seconds. A single uninterrupted
ten-minute wait can start at most 44 detail reads, including the initial
read, down from 858 at a fixed 700 ms interval. This is a timer bound
assuming zero response latency. Reloading or returning to a tab starts
a fresh authorization check. Once the journal is available the usual
event cursor and stream retry rules apply.

On phones, a direct session link loads the author’s other titles only
when they open [Conversations](../../../packages/ui/docs/recovery.md#crab-agent-conversations).
Closing the list preserves the session URL, in-memory draft, event
cursor and review. A denied list read hides the entire private view.

On 2026-12-27, the [Chromium fixtures](../../../packages/ui/tests/browser/agents.e2e.ts)
replayed a four-event answer in two pages. A follow-up fetched only
`after=4` and `after=6`. A separate stream delivered event 2 and skipped
event 3. The reader reauthorized, resumed at 2 and showed the saved answer
once. The idle deadline test observed zero Agent HTTP requests while
retiring a saved review and an author-only title.

The [embedded UI trial](../../../packages/ui/scripts/smoke-agent.mjs)
on macOS ARM64 used Pi and the loopback provider. After reload Chromium
followed up at the saved commit. Its first event request began at the
previous revision. Advancing one reader's clock hid the follow-up answer.
Deleting the still-live conversation in the original tab cleared another
idle tab. The provider saw three requests across both turns. This trial
used a simulated browser clock for expiry and a real server deletion.

On 2026-12-28 Chromium at 375 px opened the conversation list by
keyboard and returned to the unsent follow-up at the same commit.
Stopping a different test session from another tab removed its open
list and transcript. The phone fixture observed zero session-list
requests on direct entry and one per opening. A denied second read
removed all private text. A controlled delivery test stopped a session
after two detail reads with no event reads and no repeated submission.

Both modes support [clarification](../../../crates/crab-server/docs/repository-apis.md#run-a-private-ask-conversation).
After settling an `ask_user` decision, Crab charges one tool call, records
the question and choices, releases the lease and closes the stream. Only the
original deadline stays armed. The author selects an index at the waiting
revision. The Cell resolves it against the saved choices and records the
request ID, index and text. A fresh worker replays the decision and returns
that answer to Pi as a tool result. The HTTP fixture checks duplicate
answers after archival. The [browser trial](../../../packages/ui/scripts/smoke-agent.mjs)
drops the response and recovers the answer from history. A native restart
after four questions retained the original deadline and refused a worker
claim while waiting.

On 2026-12-27, the [archived conversation test](../../../crates/crab-server/src/api/agents/payload_tests.rs)
used Pi and a loopback provider to [start Develop from one Ask answer](../../../crates/crab-server/docs/repository-apis.md#develop-from-an-ask-answer).
The author selected one answer at the same branch tip and profile.
Crab admitted a new session and saved that text as untrusted context.
The provider received neither the Ask session ID nor the other turns.
The preview, admission and worker each read the first of two sealed pages.
Those three GETs transferred 41,412 bytes in total, excluding authorization,
Cell and Git traffic. No page listing is needed. The second administrator
could not select the answer. Deleting the Ask prevented new copies and
left the original Develop submission recoverable.

The [Chromium trial](../../../packages/ui/scripts/smoke-agent.mjs) on macOS
ARM64 required explicit confirmation before sending the copy. It dropped
the successful admission response, recovered the new session by request ID
and deleted the original Ask. Reopening Develop showed the copied answer.
After approval, a second lost reply still led to one new branch and a
recoverable draft PR. The original branch stayed at its captured commit.

The [server qualification](../../../packages/agent-worker/README.md#verify-a-server-conversation-in-chromium)
uses one synthetic file, an exact line citation and a follow-up after reload.
It compares settled usage with each saved decision. A paid run requires
separate approval.

On 2026-12-26, one approved macOS run used the embedded UI and Pi with
`deepseek-flash` ([V4.1-Flash-1214](https://api-docs.deepseek.com/quick_start/pricing/)).
Chromium verified the citation for line 2 of `asset` at the pinned commit,
reloaded, asked for the next word in the line and verified `thread`.
After another reload the three decisions matched the session totals of
2,496 input tokens, 240 output tokens and 1,038 microdollars under a
10,000-microdollar cap. This is a metered upper estimate using peak
uncached rates rounded up per decision. Provider billing can differ.
The trial took 10.86 seconds including deletion. Clarification, failover
and revocation used the loopback provider in separate tests.

The [Cell](../../../crates/crab-server/src/cells/agents/archive.rs) reserves
committed records at 12 KiB or more before a new reservation, attachment or
completion. The [storage writer](../../../crates/crab-server/src/api/agents/payload.rs)
encrypts the exact range with XChaCha20-Poly1305 and a random nonce. A lost
reply reconciles at the same key. One transaction replaces the records with
their index and commits the next event. The Cell retains cumulative usage,
the title and retry identities. A cursor reads at most one verified page.
Resuming Pi or reviewing edits verifies all earlier pages before use.

The pilot permits 64 sealed pages of up to 63 KiB each plus 40 bytes
per page for the nonce and tag. Each page adds one conditional PUT, a GET
when readback is required, one GET per replay and one DELETE at retirement
before retries. Cleanup uses recorded keys and needs no bucket listing.
The Repository records one history hold on the first reservation and
releases it only after the session confirms all deletes. Losing a DELETE
reply delays reuse of that slot until reconciliation.
The [history test](../../../crates/crab-server/src/api/agents/payload_tests.rs)
covers a lost PUT acknowledgement, damaged history and recovery. Individual
observations must still fit inline. The larger proposed payload and editing
limits need separate qualification.

The [HTTP fixture](../../../crates/crab-server/src/api/agents/tests.rs)
uses two local Cellar nodes, mutual TLS and separate public listeners.
After a completed turn it drains the first owner, verifies the same revision
and usage through the second listener and continues from that cursor.
The loopback provider sees three calls in total, including the one new
follow-up. A second test pauses a Git read after the tool decision, closes
the event stream and stops the owner. After the 60-second lease expires,
the new owner resumes without a browser, delivers the tool result and
finishes the turn in two total provider calls. Separate tests remove the
Write grant or cancel during inference and verify that reconnect is denied.
These checks use shared storage on one machine. The [fleet restore
trial](#phase-5--fleet-and-release-qualification) covers stopped peers.
Independent Linux host failure during a live turn remains unqualified.

**Tool accounting.** The [Repository](../../../crates/crab-server/src/cells/repository/agents.rs)
returns the charged attempt count with its existing access check.
The [session view](../../../crates/crab-server/src/api/agents/views.rs)
uses that count for both detail and list responses. No extra query or
event scan is needed. A failed Git read can consume a slot without saving
a result. The new owner charges a second attempt to retry that read.
Replaying an existing receipt uses no additional slot. The browser
shows attempts left only at a completed turn or a clarification prompt
after it catches up to the saved revision.

**2026-12-27, turn limit.** The [journal](../../../crates/crab-server/src/cells/agents/journal.rs)
counts the sealed prompt receipts and inline prompts in one snapshot.
Admission and the browser use the same remaining turn count. No archived
pages need to be fetched to calculate it. The journal resolves a replay
before checking the limit so a lost response to the last follow-up can
still be recovered. The limit applies only to a new prompt.

The [Pi integration test](../../../crates/crab-server/src/api/agents/tests.rs)
sealed the opening prompt and completed 19 follow-ups. An exact retry
of the last submission returned 202. A new turn returned 409. The local
provider received 21 requests in total, one for a read and 20 for answers.
Embedded Chromium showed 18 turns left after the first follow-up.
The [browser fixture](../../../packages/ui/tests/browser/agents.e2e.ts)
at zero hid the composer and kept publication recovery available.

For one session-bound `POST /sessions/{id}/context` file read, the HTTP
fixture observed 21 GETs including four ranges, four HEADs, two LISTs
and about 12 KiB read. There were no PUTs or
DELETEs in the fixture store. This includes the browser session lookup,
authorization and Git reads. The local test Cells do not measure fleet
durability traffic. Larger trees still need qualification.

Before batching, replaying five sealed pages and the active tail over
six authenticated requests used 74 GETs, 23 HEADs and 95,074 bytes read in the
fixture. No PUT, LIST or DELETE was needed during that read. After a lost
DELETE reply the private history held one repository slot even with zero
active sessions. The next alarm reconciled the missing key and released it.

The [event handler](../../../crates/crab-server/src/api/agents/events.rs)
now appends the in-memory tail to the last sealed page when it fits in
the 32 KiB JSON response. The same replay took five requests, 65 GETs,
20 HEADs and 92,577 bytes read, with no writes. Each request still reads
at most one sealed page. Streaming still checks access between events.
In the [validation trial](#full-development-scenario), the first cold
checkpoint read after a lost draft receipt on the 1,200-folder fleet
exceeded the 128-read limit. With batching, full GETs fell from 134 to
113. Both runs also made three range reads and two HEADs (139 to 118
reads overall). The limit stayed fixed.

With Pi and the loopback provider, submitting the same one-file question,
reading the file and streaming the first answer used 147 GETs (10 ranges),
42 HEADs, eight LISTs and 63,180 bytes read. There were no writes or deletes
in the fixture store. The [test](../../../crates/crab-server/src/api/agents/tests.rs)
caps GET plus HEAD at 512, LIST at 64, PUT at 48 and read bytes at 8 MiB.
Repeated session and grant checks contribute to these counts. Slow inference
can add polls. This measurement excludes independent Cellar replication and
does not qualify cloud costs for large repositories.

**Live delivery, 2026-12-28.** With the same one-file question, the
per-session signal at `b2e583586` used 135 GETs (10 ranges), 38 HEADs,
eight LISTs and 59,314 bytes read. No PUTs or DELETEs occurred. The
[stalled provider test](../../../crates/crab-server/src/api/agents/tests.rs)
observed one history read across initial replay and a 1.25-second wait.
The full bulk pool returned 429 before any history read. Stop closed the
open stream within two seconds. Removing the grant closed it within ten.

The [proxy test](../../../crates/crab-server/tests/agent_develop.mjs)
held the first decision until Chromium requested SSE. It withheld the
next reply until one tool appeared without a second event request.
These single-process trials used local HTTPS through Caddy 2.11.9,
the installed Crab CLI 2.0.0-alpha.1 for setup and macOS ARM64 test peer
`a1e17ddcf2b5d4420b90e2e1838611353e30953e04be3ccbad9e825b150008dc`.
The times include worker and browser scheduling and do not establish
a fleet latency target.

| Unrelated folders | Decision release to visible tool | Cold checkpoint GET | LIST | Received bytes |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 842 ms | 92 | 2 | 123,491 |
| 1,200 | 845 ms | 92 | 3 | 123,942 |

The cold read intervals included no range requests, HEADs or writes.
The peer test separately checks cursor replay after an owner change.
Signals stay local. A different process reads committed events through
the private Cell client on the timed recheck.

1. Add the session address, class registration, typed commands, record format,
   private preparation and Repository deadline integration. Cover lost starts,
   duplicate prompts, owner movement and concurrent Actions and transfer work.
2. Implement disabled-by-default profile selection, actor-bound admission,
   gateway limits and revocation. Wire bounded reads through the existing
   [code search](../../../crates/crab-server/docs/repository-apis.md#search-repository-code)
   and file and issue readers. Return paths, line ranges, commit links and
   explicit omissions. No sandbox allocation in Ask.
3. Add capabilities, creation, submission lookup, detail, continuation,
   events, cancellation and deletion. Generate browser types. Deliver **Agents**
   with a private session list, composer, source links and reload recovery.
4. Exercise two signed-in accounts, a private repository, a real provider
   and a second ingress node. Disconnect during a tool call, reconnect
   through another owner and revoke the author's grant while streaming.

**Exit.** A user can ask where a behavior is implemented, follow a citation
to the exact commit, continue after restart and see a visible failure on
revocation. The other account cannot read the session. Assert zero sandbox
opens, Git writes and model calls made by a replay of a completed turn.

### Phase 2 — isolated coding and test execution

The [text-only pilot](../../../crates/crab-server/docs/repository-apis.md#review-private-text-changes)
implements private capture, cleanup and journal-backed edits. It places
`agent-sessions` under the already reserved `refs/crab/merge-queue` hierarchy
to avoid taking an ordinary user prefix. Merge candidates use decimal names.
The [workspace](../../../crates/crab-server/src/api/agents/workspace.rs)
rebuilds edits from immutable decisions, private tool receipts and
acknowledged manifest digests. The [guest](../../../crates/crab-server/src/cells/agents/guest.py)
opens each requested output relative to the original checkout directory
descriptor, refusing links and special files. Crab checks the complete set,
ordinary text policy, sizes and modes before saving a capture. The model
receives the paths and a digest. The author sees the selected bytes at review.
Replaying an import revalidates the capture and resulting manifest without
running the generator again.
The optional [offline command trial](../../../crates/crab-server/CELLAR.md#agent-command-qualification)
uses a separate signed catalog, a single dedicated slot and a new guest for
each command. The [guest test](../../../crates/crab-server/tests/qualify_agent_guest.py)
reproduces failure and reconstruction on runsc.

The [execution profile](../../../crates/crab-server/docs/repository-apis.md#run-a-private-ask-conversation)
sets `session_minutes` for both modes. Ten minutes is the default and
minimum. The maximum is seven days. The [Repository](../../../crates/crab-server/src/cells/repository/agents.rs)
limits delivery to ten minutes even for a longer session. The matching
acknowledgement reads the retained start once in the same transaction
before granting the remaining lifetime. Follow-ups, restarts and human
review cannot move the deadline. The [journal](../../../crates/crab-server/src/cells/agents/journal.rs)
charges a late worker claim or alarm against the attempt limit. Both
preserve an unresolved debit. Failed job logs must remain available
through the requested session deadline.

A longer limit can hold all four repository slots for longer. It does
not raise the byte, turn or spend ceilings. A completed or waiting
session arms its expiry once. Extending the idle interval introduces
no periodic model calls, guest allocations or direct object-store
requests. Ordinary Cellar maintenance and storage retention still apply.
The worker attempt stays capped at ten minutes. The operator can set
[`command_seconds`](../../../crates/crab-server/docs/repository-apis.md#run-an-offline-command)
from 1 to 480 on an approved sandbox profile. The default is 30. The
gateway advertises the limit for Develop. The session owner derives the
signed timeout from the currently authorized profile on every observation.
The alarm reserves another minute for allocation and observation within
the session deadline. The worker allows 30 more seconds for retirement
before giving up on the receipt. Preview deadlines are independent.

**2026-12-28, command timeout.** The offline Linux ARM64 guest trial
with guest blob `ba73a89e9` ran 28 synthetic cases with one CPU, 512 MiB of memory
and a 128 MiB runsc root overlay. A one-second limit produced exit 124
in 1.18 s. With a 90-second limit a 31-second sleep returned its output
and exit 0 in 31.21 s. Both measurements include guest startup. No trial
containers remained. This checks the guest timer. The extended signed
repair trial still needs a dedicated executor.

**2026-12-28, command evidence in review.** The [review pane](../../../packages/ui/src/features/agents/commands.tsx)
uses the recorded workspace revision for each command result. A refused
command can name a revision that never existed or only exists later.
For a stale request, the last accepted edit in the journal identifies
the revision where the refusal belongs. Earlier results stay in the
transcript, with a count and a shortcut in the review.

The [Chromium fixture](../../../packages/ui/tests/browser/agents.e2e.ts)
reproduced the wrong refusal in a revision-one review. After the fix,
the review showed the skipped rerun and flagged the earlier pass as
outdated. On a 375-pixel screen, Enter revealed the original result
inside a collapsed group and preserved the unsent follow-up. Switching
views made no Agent API requests. This trial used synthetic events.

**2026-12-28, workspace path paging.** At `e480cef7e`, the
[Develop listing](../../../crates/crab-server/docs/repository-apis.md#inspect-workspace-paths)
uses the private observation sequence as a cursor. The raw Git boundary
stays in the journal. One call returns up to 64 paths in an 8 KiB array.
The [workspace tests](../../../crates/crab-server/src/api/agents/workspace_tests.rs)
cover escaped names, non-UTF-8 boundaries and cursor scope.

The [embedded browser trial](../../../packages/ui/scripts/smoke-agent.mjs)
ran with a local repository and loopback provider on macOS arm64.
All 64 names in the first Git page were filtered. After a reload and
clarification, a fresh Pi process continued without receiving those names.
Three additions and one deletion invalidated the previous cursor. The
new listing returned all 67 eligible paths in order. Chromium showed
the final three paths and nine tool attempts after reload. Main stayed
unchanged. No command guest or publication was needed.

Two trials used 1,409 and 1,427 storage requests, including 947 and 965
full GETs respectively, 97 range reads, 221 HEADs and 80 PUTs each.
Response bodies totaled 657,144 and 664,238 bytes. The [test](../../../crates/crab-server/src/api/agents/tests.rs)
caps the whole browser trial at 4,096 requests and 16 MiB. The new tool
schema changes the execution profile. [Drain prior sessions](../../../crates/crab-server/CELLAR.md#restore-develop-on-a-different-build)
before replacing the old peers.

**2026-12-27, targeted edits.** The [gateway](../../../crates/crab-server/src/api/agents/gateway.rs)
accepts an optional literal `find` in each `edit_files` operation. Crab
requires a unique match in the private read for that path, version and
workspace revision. It checks the complete resulting file before saving
the batch. Replay uses the same read and decision. The edit needs no
additional repository read or stored copy of the expanded text.

In the [issue walkthrough](../../../packages/ui/scripts/smoke-agent.mjs),
Chromium saw a refusal for an ambiguous match. The preceding file addition
in the same batch was absent. Pi reused the read to make a narrower edit.
The review preserved the first and last lines.

The [restart trial](../../../crates/crab-server/CELLAR.md#restore-a-waiting-develop-conversation)
ran on one macOS host with RustFS and a loopback model. The library test
binary SHA-256 was
`65daa10924e4da8a837be26032ec531bc900a4433234eca5f349344952922cc6`.
The prompt and workspace read occupied separate sealed pages. Chromium
compared the 5,798-byte input with the 5,801-byte result after restart.
Git returned the approved bytes including quotes, Unicode and CRLF.
Each run used five model calls including the clarification and proposal.
Recovering the lost publication reply added none.

Full GETs and range requests are separate. Counts include maintenance
and exclude backup, direct page inspection and retirement. The read
budgets including HEAD are 128 for a checkpoint, 1,600 for approval and
1,024 for recovery.

| Interval | Folders | Full GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes sent | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Checkpoint | 0 | 73 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 82,393 |
| Resume and approve | 0 | 882 | 2 | 18 | 48 | 137 | 2 | 14 | 220,838 | 673,639 |
| Recover draft | 0 | 511 | 3 | 2 | 26 | 24 | 0 | 3 | 56,570 | 516,787 |
| Checkpoint | 1,200 | 73 | 2 | 0 | 2 | 0 | 0 | 0 | 0 | 123,130 |
| Resume and approve | 1,200 | 850 | 18 | 17 | 44 | 127 | 2 | 14 | 457,963 | 1,762,945 |
| Recover draft | 1,200 | 517 | 12 | 2 | 26 | 25 | 0 | 3 | 62,958 | 651,946 |

**2026-12-28, multiple passages per file.** The [workspace](../../../crates/crab-server/src/api/agents/workspace.rs)
resolves up to eight operations against the same revision. Each distinct
path needs at most one Git base lookup. Disjoint passages share a verified
read and a single base receipt. Applying the replacements from the end
keeps offsets valid even when the replacement lengths change. A conflict
discards the entire batch. Replay reconstructs one revision from the
original reads and the accepted decision.

On macOS ARM64 with Cellar 0.4.1, Node 24.15.0 and a loopback model,
the [issue walkthrough](../../../packages/ui/scripts/smoke-agent.mjs)
showed two failed batches at revision zero. Pi reused the original read
for two adjacent replacements, interleaved with an edit to a second file
and a file addition. Chromium reloaded the review at revision one and
compared each approved file with its published Git blob. Both runs left
the original branch unchanged and created one draft.

The [browser test](../../../crates/crab-server/src/api/agents/tests.rs)
allows 4,096 storage requests and 16 MiB received per run. Range GETs are
separate. The counter groups LIST and DELETE stream calls. Neither run
used COPY or multipart uploads.

| Review pages | Requests | Full GET | Range | HEAD | PUT | LIST + DELETE | Bytes received |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 2,123 | 1,375 | 187 | 311 | 150 | 100 | 1,437,923 |
| 3 | 2,167 | 1,415 | 187 | 316 | 149 | 100 | 1,611,296 |

The [profile digest](../../../crates/crab-server/src/api/agents/profile.rs)
includes the tool schema and workspace code for every execution profile,
including Ask. [Drain existing sessions](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
before replacing peers. Reapprove the new profile selections. Sessions
pinned to the previous digest cannot continue on the new build.

**2026-12-29, larger source files.** At `634fb414e` the
[issue trial](../../../crates/crab-server/src/api/agents/tests.rs)
used a 54,719-byte source file with Unicode, quotes and CRLF. Pi read
the first excerpt, edited two passages and read line 1,553 of the new
revision. Model requests contained neither the private snapshot nor
an unread control line. [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
checked both complete versions across three review pages, recovered a
dropped publication reply and compared all three Git blobs with the
approved edits. One branch and one linked draft appeared. Main stayed
unchanged.

The [workspace](../../../crates/crab-server/src/api/agents/workspace.rs)
supports ordinary UTF-8 up to 64 KiB subject to the
[encoded limits](../../../crates/crab-server/docs/repository-apis.md#edit-a-passage).
Each passage must fit an excerpt from this revision and match once
across the file. The browser withholds approval on an invalid size,
incomplete stream or invalid UTF-8. The updated tool, workspace and guest
change profile digests. [Drain the pilot](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
and reapprove selected profiles, including Ask, before resuming.

The macOS ARM64 runs used the local server harness, Cellar `2f1bf7fbc`,
Node 24.15.0, Pi 1.4.0 and a loopback model with no provider charges.
Worker SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.
Both suite fixtures used three pages. The larger case made one extra
tool call. The 4,096-request and 16 MiB limits cover the entire browser
flow. The counter groups LIST and DELETE streams. No COPY or multipart
upload started.

| Run | Requests | Full GET | Range | HEAD | PUT | LIST + DELETE | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Plain, suite | 2,115 | 1,385 | 187 | 294 | 149 | 100 | 1,625,512 |
| Compressed, suite | 2,187 | 1,431 | 197 | 306 | 149 | 104 | 1,572,023 |
| Compressed, focused | 2,193 | 1,437 | 197 | 306 | 149 | 104 | 1,574,024 |

The [checkout trial](../../../crates/crab-server/CELLAR.md#check-the-committed-crab-tree)
exported tree `4ffea1873e22ba8beb2973079660ada29a71d9c6` through local
Git receive. After push maintenance, seven range GETs read 43,155,680
bytes in 1.03 s for a 43,142,202-byte pack. Full GET, HEAD, LIST, PUT
and DELETE counts were zero.

The [guest](../../../crates/crab-server/tests/qualify_agent_guest.py)
ran 34 cases on each of two root overlays in an Ubuntu 24.04.5 ARM64 VM
with Docker 29.10.2, runsc `release-20261225.0`, Python 3.11.2 and Git
2.39.5. Image ID was
`sha256:da10f1ecbf5f7aeb2c6dcf1a6e8bbcd85767cd3a93532c4b90129ec5d185bcb4`.
Both verified a compressed 64 KiB replacement by SHA-256 and rejected
five malformed versions. At 128 MiB the full tree returned
`checkout_space` before execution. At 512 MiB the guest verified 7,285
files and 24 links and passed the session qualification unit tests.
Both trials left zero containers. These separate local trials leave
signed fleet execution and a live Develop run open.

**2026-12-29, saved workspace reads.** At `9068584e6`, the same local
issue fixture exposed [exact reads](../../../crates/crab-server/docs/repository-apis.md#check-what-pi-read)
to the author in **Tool activity**. [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
checked both excerpts before reload. After reload it matched the first
to the original Git bytes and the last to the edited version. Every
event page fit 32 KiB. Neither the private snapshot nor the unread
control line appeared in those pages. Only the three accepted paths
appeared in the saved batch. The undo trial kept the earlier read and
showed zero changes after the files were restored.

At 390 CSS pixels, the [browser test](../../../packages/ui/tests/browser/agents.e2e.ts)
opened the escaped text by keyboard without a request. It preserved the
byte order mark and CRLF, distinguished an empty file from an absent
one and cleared the text on revocation. The new read receipt changes
the execution profile digest. Drain and reapprove as for larger files.

The issue trial used 2,194 requests and 1,573,665 response bytes in
the suite, compared with 2,187 and 1,572,023 before the change. The
4,096-request and 16 MiB limits still apply. Neither trial used COPY
or multipart uploads. LIST and DELETE are counted together.

| Suite fixture | Requests | Full GET | Range | HEAD | PUT | LIST + DELETE | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Issue | 2,194 | 1,437 | 198 | 306 | 149 | 104 | 1,573,665 |
| Undo | 988 | 723 | 52 | 178 | 6 | 29 | 407,363 |

**2026-12-29, undoing edits.** At `8349cc927`, [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
checked the approval box on a two-file proposal, then sent a follow-up
to undo both edits. A whole-file write with identical bytes returned
`unchanged_files` at revision one. Pi restored the original Git blob
and removed the new file in one batch. The tool reported zero changed
files at revision two. After reload the composer stayed open with no
review. The [publication test](../../../crates/crab-server/src/api/agents/publication_tests.rs)
received 409 for both revisions. The base stayed unchanged and no branch
or PR appeared.

From sign-in through reload, the two runs used the same limits and
counters as the passage tests. Neither started a COPY or multipart upload.

| Run | Requests | Full GET | Range | HEAD | PUT | LIST + DELETE | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Focused | 1,157 | 814 | 77 | 187 | 34 | 45 | 511,795 |
| Integration suite | 988 | 723 | 52 | 178 | 6 | 29 | 408,959 |

The [profile change drill](../../../crates/crab-server/CELLAR.md#recover-after-a-profile-change)
used three local peers, fleet durability and RustFS on macOS ARM64.
The previous peer (`d4f1c75dd`) lost the branch receipt with a draft
still pending. The replacement peer (SHA-256
`c182a6947a732768c8bb2e1319f555ea941e746414955ac6aa6910d6480ee914`)
refused the earlier grant without another model call. Restoring a fresh
copy with the original peer recovered the same commit and one draft.
The validation fixture passed after publication and the failing required
check blocked merge. Both trials used seven loopback decisions, Node
24.15.0, Pi 1.4.0 and Cellar 0.4.1 at `2f1bf7fbc`. No paid provider,
Linux guest or independent host participated.

| Extra folders | Base → reviewed commit | Refusal reads (full GET / range / HEAD) | LIST / PUT / POST / DELETE | Bytes sent / received | Rollback to verified read |
| ---: | --- | --- | --- | --- | ---: |
| 0 | `f3c535e59011` → `a707db7dde32` | 325 / 7 / 5 | 27 / 15 / 0 / 1 | 6,268 / 210,472 | 6.42 s |
| 1,200 | `0364582f9216` → `f2cbafd75958` | 339 / 0 / 4 | 22 / 16 / 0 / 1 | 28,519 / 204,611 | 8.55 s |

The [signed session trial](../../../crates/crab-server/src/api/agents/tests.rs)
ran on a disposable Ubuntu 24.04 arm64 VM with Docker 29.1.3, runsc
20261225.0, Node 24.15.0, local Cellar 0.4.0 and a loopback model.
The source was the Agent worktree based on `00c46475a913`.

| Input | Git commit or SHA-256 |
| --- | --- |
| Synthetic fixture | `b565e0e5bd6e655febe69b3cadde03ddca9d3d33` |
| Pi worker source | `604b28acef66a99800f7b93573bb4ecb18396d6d65309e432456873a45b0641d` |
| Worker bundle | `925f243ce05b3856b4d1bd6f149099e76b9b6d250da50ef79941e27c75cb05c0` |
| Guest image | `096c11ecf177a76ce664dff806b58c1cd745b7b19dee1037fb697e4bb89858bf` |
| Fence image | `a358a6ffb3befff157e0ecca7f59c119f7fb390bd17ac4a9177c965950f1b274` |

The [packager](../../../crab/scripts/release/agent_worker.py) produced the
same 201,666,560-byte archive twice with npm 11.12.1. The VM installed
the worker offline with a disposable Ed25519 signature and a synthetic
source identifier. This verifies the installer path on the fixture.
Production media must bind the real independently reviewed server revision.

The ordinary VM account could not create the Pi network namespace, so the
server test ran as root. Bubblewrap dropped capabilities and the command guests
ran as UID 65534. The initial failing command saw the captured source.
Both later commands read the saved repair, even after the first successful
command overwrote its local copy. The original branch tip stayed unchanged.

| Revision | Exit | Guest lifetime (ms) | Sampled CPU (µs) | Peak memory observed (bytes) |
| --- | --- | --- | --- | --- |
| 0 | 7 | 2,244 | 179,646 | 22,282,240 |
| 1 | 0 | 2,229 | 129,523 | 22,036,480 |
| 1 | 0 | 2,262 | 136,281 | 22,114,304 |

The [monitor](../../../crates/crab-server/tests/qualify_agent_session.py)
saw three distinct guests and the original container, network and volume
inventory after shutdown. Block writes sampled at 100 ms were zero on
the 128 MiB root overlay. In 14.31 seconds from submission through
event retrieval, the small fixture recorded 464 GETs including 51 ranges,
98 HEADs, 32 LISTs, 48 PUTs and 2 DELETEs. It read 270,963 bytes and wrote
25,686 bytes. These counts include authorization, polling and source capture.
They exclude fleet durability and later cleanup.

The import trial started with a 13,600-byte prompt. Both commands and
review used the sealed history. It generated two files, imported one
and checked that the next guest and the approved Git tree contained only
the selected output. The model requests and timeline contained no generated text.
Both guests exited successfully and retired. Their lifetimes were 2,286 and
2,263 ms, sampled CPU was 128,610 and 138,780 µs, peak memory was 22,282,240
and 22,839,296 bytes and sampled block writes were zero. Through draft PR
creation and Git verification, the test took 10.45 seconds and recorded
758 GETs including 117 ranges, 137 HEADs, 63 LISTs, 117 PUTs and 4 DELETEs.
It read 628,260 bytes and wrote 73,296 bytes. Both trials stayed below
4,096 GETs plus HEADs, 512 LISTs, 512 PUTs and 64 MiB read per trial.

The revocation trials waited for a marker from a running 28-second
command. Cancellation through the browser API removed the guest in
0.92 seconds. Downgrading the author's Write grant to Read removed it in
1.01 seconds. In both cases the event endpoint returned 404, the model
received exactly one request and the daemon returned to its original
inventory. These are individual observations on an idle test host.

Killing the guest after the same marker left the command outcome unknown.
The server waited through the 90-second observation window. At 94.02
seconds the author saw a resumable interruption, with one guest start,
one model request and the original branch tip. This trial recorded
974 GETs including 15 ranges, 304 HEADs, 14 LISTs, 48 PUTs, 2 DELETEs,
312,477 bytes read and 25,727 bytes written. The monitor measured 89.89
seconds from start to destruction, including time spent stopped. The
[browser test](../../../packages/ui/tests/browser/agents.e2e.ts) separately
checks explicit resume and recovery after losing its response.

Earlier loss trials intermittently returned 503. A diagnostic run recorded
a Cellar node lease fence. The VM had two time sources and stepped its wall
clock by 7.75 seconds relative to monotonic time. With one VM time source
the largest observed difference during all four trials was under 1 ms.
Every trial restored the original daemon inventory. Lease settings were
unchanged. This exercise did not test recovery of a fenced fleet node.

**Full Crab tree, 2026-12-28.** The [checkout trial](../../../crates/crab-server/CELLAR.md#check-the-committed-crab-tree)
at `bf94d2aca` pushed a parentless commit with the tree of `9b8954559`
(`041e3dae4ccfa0427de4d3f4e3ed050cdff2b2b4`) through local Git receive.
After push maintenance drained, the server built a 42,935,463-byte
depth-one pack in 1.18 s. The in-memory store recorded seven range GETs,
42,948,945 bytes read and zero full GETs, HEADs, LISTs, PUTs or DELETEs.
The limits are 8,192 reads and 1 GiB. The measurement excludes the push,
authorization, ticket delivery and remote storage latency.

The same pack went to an offline Linux ARM64 guest with one CPU and
512 MiB of memory under Docker 29.1.3 and runsc `release-20261228.0`.
Its 8,159 entries held 118,832,341 blob bytes and cost 160 MiB under
the expansion rule before the 8 MiB reserve.

| Root overlay | 130 MiB repeated data | 260 MiB repeated data | Crab tree including guest startup |
| --- | --- | --- | --- |
| 128 MiB | Skipped | Skipped | `checkout_space` in 1.14 s, command never started |
| 512 MiB | Passed | Skipped | Verified 7,256 files and 24 symlinks, two Python tests passed in 3.62 s total |

Each run covered 28 cases, refused a separate job tmpfs and left zero
containers. The verifier checked the tree ID, blob bytes, link targets
and modes. This trial bypassed signed enrollment and model calls. The
full Rust and React build, runner host loss, concurrent CI and large
private payloads remain release gates.

**Offline builds, 2026-12-28.** The [build trial](../../../crates/crab-server/CELLAR.md#build-the-committed-ui-and-check-crab-server-offline)
used disposable Linux ARM64 guests with Docker 29.1.3, runsc
`release-20261228.0`, two CPUs, 4 GiB RAM, no swap, a 16 GiB overlay
and no network. Node was 24.15.0 and Rust was 1.97.1. A local
Cellar 0.4.0 test peer exported two trees. The table counts pack
construction after push maintenance. Each used seven range GETs and
zero other object requests.

| Source | Files + symlinks | Pack bytes | Bytes read | Seconds |
| --- | ---: | ---: | ---: | ---: |
| `901494561` | 7,277 + 24 | 43,048,152 | 43,061,646 | 1.23 |
| `d3d2130fe` | 7,283 + 24 | 43,088,781 | 43,102,246 | 1.47 |

All four first UI builds verified 653 assets totaling 112,610,605 bytes.
The guest ran the install, build and repeat or server checks in one
480-second command. Image IDs below are local SHA-256 prefixes. CPU
seconds are last samples from the build container's cgroup.

| Image and source | Install | UI build | Next step | CPU seconds |
| --- | ---: | ---: | --- | ---: |
| UI only `75ed0f64fe06`, `901494561` | 16.6 s | 70.5 s | Repeat passed in 175.9 s | 389 |
| Cold Rust `07d90fa53aab`, `901494561` | 19.9 s | 145.5 s | First server check timed out | 616 |
| Full toolchain `bd2874aadfab`, `d3d2130fe` | 90.1 s | 216.7 s | Repeat timed out | 691 |
| Prepared Rust `ded25d10c6ed`, `901494561` | 92.6 s | 211.1 s | First server check timed out | 622 |

Peak memory approached 4 GiB. The prepared trial reached 54 processes
and 2,040,086,528 bytes written. No trial containers remained. The host
was under memory pressure. These timings do not isolate cache effects.
The disposable builder needed swap to prepare the earlier dependency
graph in 53 min 45 s. It removed all 28 local packages before exporting
1.4 GiB of artifacts. A separate check with empty local targets reused
all 868 dependency artifacts and rebuilt 22 local artifacts in 31.78 s.
That check measured cache reuse only. The newer Cellar revision `2f1bf7fbc` resolved
offline on the rebased tree. Its Linux guest build remains unverified.
Keep the full build gate open. Repeat on a dedicated executor before
approving an image for Crab development.

**2026-12-30, build inputs.** The [build program](../../../crates/crab-server/tests/agent_build.py)
now verifies the raw files and index in each guest before installation.
Previously a changed file could reach npm even after a separate checkout
probe passed. The [regression test](../../../crates/crab-server/tests/test_qualify_agent_guest.py)
reproduced this with both staged and unstaged changes in all three build
modes. All six now stop before npm starts.

On macOS ARM64, tree `3fc80e54a35e67e8776ad36e082dd434c3871310`
had 7,590 files and 24 links. The offline UI install took 4.57 seconds
with Node 24.15.0. The cold and repeat builds took 27.64 and 27.43 seconds.
Each verified 656 assets totaling 112,745,955 bytes. The final manifest
matched the ordinary UI build. This run used the host toolchain. The
signed Linux build remains open.

**Signed build trial, 2026-12-29.** The [signed scenario](../../../crates/crab-server/CELLAR.md#exercise-the-signed-command-path)
uses a loopback model and the same reviewed tree as the [direct build](../../../crates/crab-server/CELLAR.md#verify-the-linked-server).
It requires one guest to verify the Git tree, build the UI, link Crab Server
offline and check the checkout commit and embedded UI digest through
`cells runtime`. Only a complete command receipt with an exit of zero
passes. Run on a disposable Linux executor. The signed build is unverified.

On macOS ARM64 at `00ea838e8`, the [missing executor trial](../../../crates/crab-server/src/api/agents/tests.rs)
pushed a parentless Crab commit through native Git receive. Pi requested
the tree-bound build and received `command_interrupted` without an exit
code. Main stayed at the submitted commit and no Agent branch appeared.
The trial took 12.22 seconds with Node 24.15.0 and a local test peer.
A separate export matched the same tree and built a 43,161,481-byte pack
in 1.03 seconds after push maintenance. It read 43,174,968 bytes across
seven range GETs with zero HEAD, LIST, PUT or DELETE requests. The pack
was removed after verification. These counts exclude receive, session
traffic, signed delivery and guest execution.

1. Extend the hidden ref filter and its consumers. Add capture, confirmation,
   expiry and restore using the normal publication owner. Qualify ref hiding
   and retention before permitting a guest checkout. Exercise reported branch
   movement, deleted branches, a missing capture reply and a name collision.
2. Register the agent execution profile and signed checkout ticket. Extract
   shared host mechanics with Actions regression tests. Prove independent
   capacity, offline checkout and complete child cleanup on Linux.
3. Add versioned edits, immutable payload storage, command execution, explicit
   file import and manifest reconstruction. Track test output by revision.
   Kill the worker during a write, command, result save and retirement.
4. Deliver **Develop**, a changes pane, command output, stop and explicit
   resume. Show a stale test warning after another edit. Keep publication
   unavailable until phase 3.

**Exit.** On a real sandbox, reproduce a failing test, save a fix, run the
test successfully, lose the runner and reconstruct byte-identical edits on
a replacement. Verify no visible branch or PR has been created. Run independent
Actions jobs during the trial. Record request counts, CPU, memory, disk,
sandbox lifetime and the final inventory of children.

### Phase 3 — reviewed publication and issue implementation

The [review handler](../../../crates/crab-server/src/api/agents/review.rs)
binds a preview to the session, source, actor, workspace and publication text.
Approval freezes independent file-command and PR submission UUIDs. The
[review pane](../../../packages/ui/src/features/agents/review.tsx) shows
original and replacement contents, command exits for the reviewed revision
and the recorded branch and draft results.

The [paged review](../../../crates/crab-server/docs/repository-apis.md#load-the-complete-review)
uses the stored JSON byte counts of the originals to decide page boundaries
before reading Git. Each request rechecks authorization, restores the
private journal and checks the source pin. The replacement side of a
split edit comes from the restored manifest. Only the original side
requires opening the Git snapshot. The 48 KiB review budget allows
one pair over 24 KiB. Other files fit on at most one page before and
one page after the split. Every page binds the same full manifest.
The browser combines at most 24 files and shows
approval only after it has retrieved them all. A partial response cannot
open the preview. Publication verifies the complete tree again.

The [issue panel](../../../packages/ui/src/features/agents/issue.tsx) shows
the same title and body excerpt as [`read_issue`](../../../crates/crab-server/src/api/agents/tools.rs).
The browser sends the issue number and version with the request. The
[Repository transaction](../../../crates/crab-server/src/cells/repository/agents.rs)
checks the current version before reserving a session and scheduling
delivery. An edit cannot change the selected text. A previously accepted
request can still recover its session ID. The first approval rechecks the
issue and the reviewed PR body includes the issue reference.

On 2026-12-27 the [HTTP fixture](../../../crates/crab-server/src/api/agents/tests.rs)
measured one preview on macOS ARM64. The local object store recorded
9 GETs and 3 HEADs, 2,496 bytes read and zero ranges, LISTs, PUTs or
DELETEs. The test caps GET plus HEAD at 64, LIST at 8 and reads at
2 MiB, with no writes. The issue lookup uses the Repository Cell by
number and does not walk the Git tree. The panel refreshes when the
tab becomes visible. A successful preview schedules no idle reads.
A transient refresh failure uses the shared 15-second retry interval.

The same day, [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
opened **Implement with Agent** from issue 1. The loopback provider
checked that Pi received the title, body, version and citation shown
in the embedded UI. It read the workspace, replaced one file and added
a regression fixture. The author approved a draft with `Refs #1` after
reload. Chromium dropped the successful HTTP response, reloaded again
and verified the linked draft through the PR API. Git retained the
original base tip and one new Agent branch. This trial covers the issue
handoff and publication. The fixture did not run the proposed changes.

On 2026-12-28 the same issue flow at `1a0882f7d` used two existing
files with quotes, Unicode and CRLF, plus a new regression file. The
embedded browser reloaded a review larger than 32 KiB in two requests
and verified one digest, the exact contents and the 32 KiB response
limit. An unpinned request returned 409. After losing the publication
reply, Chromium read all three files at the recovered draft head through
the blob API. Each matched the reviewed replacement. The base stayed
unchanged and only one Agent branch existed.

From opening the browser through the final reads, the macOS ARM64
[fixture](../../../crates/crab-server/src/api/agents/tests.rs) recorded
1,303 full GETs, 179 ranges, 299 HEADs, 146 PUTs and 94 combined LIST and
delete stream calls. No COPY or multipart upload started. The in-memory
store counted 2,021 requests and 1,401,610 response bytes against budgets
of 4,096 requests and 16 MiB. This includes login, conversation replay,
reloads and publication. It does not isolate the cost of one page or
measure provider billing. The loopback model used no guest. The workspace
rules change the profile digest. [Drain existing sessions](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
before switching to this build.

**2026-12-28, split file review.** At `e39878da0` the [issue trial](../../../crates/crab-server/src/api/agents/tests.rs)
used a 13,529-byte original with Unicode, quotes and CRLF. Its encoded
before/after pair alone exceeded 32 KiB. [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
verified all three pages stayed within 32 KiB, recovered a dropped
publication reply and compared all three replacements with the draft
head. Main stayed unchanged. The [browser tests](../../../packages/ui/tests/browser/agents.e2e.ts)
also withheld approval for a mismatched path, blob, mode or missing text.

The macOS ARM64 loopback trials used the same 4,096-request and 16 MiB
ceilings. Counts cover the full browser flow. No COPY or multipart upload
started. The store counts LIST and delete streams together here.

| Review | Pages | Full GET | Range | HEAD | PUT | LIST + delete | Total | Response bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Whole pairs | 2 | 1,279 | 179 | 286 | 146 | 94 | 1,984 | 1,391,357 |
| Split pair | 3 | 1,282 | 179 | 282 | 145 | 94 | 1,982 | 1,562,115 |

The [guest trial](../../../crates/crab-server/tests/qualify_agent_guest.py)
ran separately on Ubuntu 24.04 ARM64 with Docker 29.1.3, runsc
`release-20261228.0`, a 128 MiB root overlay, Git 2.43 and Python 3.12.3.
The disposable image ID was
`sha256:de7768d9ec020f2d8b0c5046f5995bf47e69376d99dd8df8dcceae218067d649`.
Checkout accepted 20,480 bytes and refused 20,481 before execution.
All 25 cases passed with zero trial containers remaining. This covers
guest behavior on a local VM. Signed fleet execution remains open.

The [publication tests](../../../crates/crab-server/src/api/agents/publication_tests.rs)
interrupt the session checkpoint after each real owner commits. They move
the base and repeat the same approval twice. Losing the branch acknowledgement
recovers the commit and leaves the new comparison unapproved. Losing the
draft acknowledgement recovers the original PR even after the base moves.
On 2026-12-27, the [browser fixture](../../../packages/ui/scripts/smoke-agent.mjs)
on macOS ARM64 dropped an approval before delivery and reloaded. With Pi
and a loopback provider, the same approval then committed a Git branch
and lost its acknowledgement before the private checkpoint. After another
reload, [Check publication](../../../packages/ui/docs/recovery.md#crab-agent-publication)
confirmed the commit. No PR existed. The author explicitly retried the
draft step and lost its HTTP response. Chromium recovered the PR link
and opened the published diff. All three requests used one approval ID.
The fixture verified one new branch and the original base tip.

The check uses the [file-command binding](../../../crates/crab-server/src/api/contents/mod.rs)
and [Capsule proof](../../../crates/crab-server/src/git/receive/publish.rs).
The [PR receipt query](../../../crates/crab-server/src/cells/repository/pulls/operations.rs)
matches the original creation digest, including the author, draft flag and
both tips. It returns a committed number, a saved rejection or no decision.
Only a confirmed result releases the publication hold. Checking cannot
reserve a command or decide a missing PR request.

| First check after base movement | Full GET | Range GET | HEAD | Bytes read |
| --- | ---: | ---: | ---: | ---: |
| Lost Git acknowledgement | 39 | 8 | 10 | 37,534 |
| Lost draft acknowledgement | 34 | 8 | 6 | 35,839 |

These local fixture counts include authorization and reconstruction of
the two-file review. The test caps each check at 256 storage operations
and 4 MiB read. Sealed history adds one GET per page during reconstruction.
No idle checks run. These measurements exclude fleet replication.

A separate test marks the draft ready and configures a required `ci`
status. Success on the base and failure on the reviewed head block an
actual merge request. Reporting success on the head through the repository
status API restores merge eligibility. This exercises branch protection
with synthetic reports.

The [required workflow trial](../../../crates/crab-server/src/api/agents/actions_tests.rs)
uses a signed Actions enrollment and a loopback model. The workflow
checks both parents of the private merge and fails on the initial change.
With a PR-only approval, the first advisory run registers the workflow.
Making it required must produce a new run on the same comparison.
The test requires an actual merge rejection, an unchanged base and a
separate reviewed repair targeting the original head branch. After merging
the repair, only a new successful run on the updated comparison can unblock
the original PR. The fixture gives Pi no command executor or check credentials.

Two Linux ARM64 runs passed through embedded Chromium, Pi, Git, branch
protection and three independent `ActionSandbox` guests each. Both
attempts to merge the failing PR returned `merge_blocked`. After the
follow-up merged, the original PR merged at the reviewed repair commit.
The monitor saw no overlapping guests and the original container,
network and volume inventories after each run.

| Trial | Seconds | GETs (ranges included) | HEADs | LISTs | PUTs | DELETEs | Bytes read | Bytes written |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| First | 59.30 | 5,947 (1,544 ranges) | 750 | 328 | 633 | 34 | 6,453,873 | 316,043 |
| Repeat | 39.66 | 5,984 (1,557 ranges) | 745 | 328 | 633 | 34 | 6,505,992 | 316,110 |

The test counts fixture storage from setup through shutdown, including
the Git push, browser reads, approval retries and failed comparison
submission. Per trial it allows 8,192 GETs plus HEADs, 512 LISTs,
2,048 PUTs, 768 DELETEs, 64 MiB read and 16 MiB written. Across the
six guests, lifetimes were 1.14–5.76 seconds, sampled CPU was
0.57–2.30 seconds and the highest observed memory peak was
110,055,424 bytes. The first advisory guest recorded 49,152 block
write bytes. The other five recorded zero.

**2026-12-29, stale publication recovery.** At `d4f1c75dd`, the
[publication test](../../../crates/crab-server/src/api/agents/publication_tests.rs)
moved `release/next` or created the proposed destination before approval.
Both submissions returned 409 without recording an approval. Chromium
opened a fresh conversation on the current source tip and obtained a
new diff with approval unchecked. Neither trial changed the refs during
recovery or created a PR. From sign-in through the new review, the two cases
used 802 and 810 requests and read 527,779 and 526,739 bytes. The
limits are 4,096 requests and 16 MiB per flow.

The [restore drill](../../../crates/crab-server/CELLAR.md#restore-an-unconfirmed-publication)
used `--fleet --interrupt-after branch --validation`. Git had created
the branch before the acknowledgement was lost. After cold restore,
**Check publication** recovered the commit. **Retry draft PR** used
the original approval. Git verified one child with the reviewed Rust,
React and test files. The draft survived private cleanup and disablement.
A failing required check blocked merge. A passing check made the same
revision eligible. Neither trial merged.

| Extra folders | Base → reviewed commit | Action | Full GET / range / HEAD | LIST / PUT / POST / DELETE | Bytes sent / received |
| ---: | --- | --- | --- | --- | --- |
| 0 | `7435e653a5e7` → `09074fa22152` | Check | 523 / 0 / 9 | 32 / 25 / 0 / 1 | 62,274 / 501,766 |
| 0 | Same | Retry draft | 492 / 0 / 9 | 29 / 30 / 2 / 2 | 67,380 / 510,413 |
| 1,200 | `fa7492004be8` → `b446e748ffe4` | Check | 434 / 0 / 3 | 23 / 9 / 0 / 1 | 3,064 / 431,523 |
| 1,200 | Same | Retry draft | 561 / 0 / 14 | 40 / 53 / 2 / 2 | 104,659 / 1,372,423 |

Counts include browser sign-in and concurrent maintenance. The three
local peers used fleet durability on one macOS ARM64 host with RustFS.
The peer SHA-256 was
`54a2c0b5e57d0f15fd7a6ad8526c414d7fda53a47c644154a7174fec19499301`.
The setup server, Cellar and worker match the Phase 5 profile change
trial below. Each restore used seven loopback decisions, 14 fixture
microdollars and no paid provider or sandbox. No source pins, private
histories, occupied slots or open reservations remained.

**2026-12-29, review navigation and dense files.** At `346e3085d`, the
[review pane](../../../packages/ui/src/features/agents/review.tsx) kept
keyboard focus in the selected file or draft. It bounded synchronous
diff work before parsing. Each side can have up to 4,096 newline-separated
entries including a trailing empty entry. After dropping identical edges,
the combined span can use 1,024 entries per file and 4,096 per review.
Over those display limits, the complete versions remain readable in
scrollable text boxes with UTF-8 byte counts and escaped contents.

At 375 CSS pixels the [browser test](../../../packages/ui/tests/browser/agents.e2e.ts)
compared a 65,536-byte blank file with its replacement, navigated to a
single edit surrounded by 3,000 unchanged lines and expanded context
by keyboard. It used one review request, no publication request and no
external image fetch. Revocation cleared the open menu. The automated
accessibility scan first reported unnamed expand controls, low contrast
and inaccessible scrolling. Both themes passed after sharing the
repository diff controls and making exact text keyboard accessible.

On macOS ARM64 with Cellar `2f1bf7fbc`, Node 24.15.0, Pi 1.4.0 and the
loopback provider, [Chromium](../../../crates/crab-server/tests/qualify_agent_develop.mjs)
jumped to all three files and the draft. A Git fetch verified the exact
repair at `a94e669911db` over `0fbb1f1b56f0`. The separate
[packed file trial](../../../packages/ui/scripts/smoke-agent.mjs) compared
both complete versions before approval and read all three published
blobs. Both trials left `main` unchanged and recovered the published draft.

The packed trial stayed within 4,096 requests and 16 MiB received
from the in-memory store. No COPY or multipart upload started. The earlier
fixture used one line per record. The new fixture uses three.

| Packed fixture | Full GET | Range | HEAD | PUT | LIST + delete | Total | Response bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Earlier | 1,443 | 197 | 312 | 149 | 104 | 2,205 | 1,576,057 |
| Dense, focused | 1,455 | 197 | 310 | 149 | 104 | 2,215 | 1,579,095 |
| Dense, suite | 1,446 | 197 | 312 | 149 | 104 | 2,208 | 1,577,600 |

1. Add the immutable proposal and approval transition. Reuse the existing
   file-command owner for one multi-file branch creation. Keep every HTTP
   caller on the same validation, lease and receipt paths.
2. Wire separate draft PR submission and recovery. Show partial success,
   conflicts and permission changes in the UI. Add **Implement with Agent**
   to an issue, with a review of the issue version and proposed PR text.
3. Run the [full development scenario](#full-development-scenario) below.
   Drop replies after Git commitment and after PR creation. Concurrently
   submit approval from two tabs and move the base between the two effects.
4. Verify independent required checks on the exact revision through the
   existing Actions and branch protection owners. No agent endpoint may
   publish a successful required check.

**Exit.** A normal submission produces one reviewed commit on one new branch
and one linked draft PR. Retries reuse both identities. A changed comparison
or lost authorization leaves a visible, recoverable partial result. No test
can turn an unknown publication into a second branch.

### Phase 4 — PR feedback, failed checks and UI previews

The [attachment pilot](../../../crates/crab-server/docs/repository-apis.md#attach-a-source)
accepts a file range, a PR comparison, a published review thread or a
failed job page. The [composer](../../../packages/ui/src/features/agents/selection.tsx)
shows a bounded preview before submission. It discards the excerpt when
the selection changes or the tab goes into the background. Preview checks
the visible branch before and after reading, creates no session and calls
no model. Each submitted selection goes through the same disclosure checks
again before the worker saves the attachment. The
[reader](../../../crates/crab-server/src/api/agents/attachment.rs) uses the
Repository thread and moderation queries and the Actions rendered page.
PR and log selection require explicit operator approval. **Ask about changes**
shares up to 64 eligible paths and change types within 8 KiB. One bounded
Git operation resolves the merge base and compares trees under the existing
read limits. Before each model request and initial publication approval,
Crab checks the open PR and both tips in a targeted ref view. Replaying
the saved path list avoids a second tree comparison. The log reader
fetches at most one stored chunk per preview or initial attachment.
Explicit log ranges use the line numbers on the selected Actions page,
ordered by timestamp with stdout first on ties. Both paths screen the
complete rendered page. A range carries only the selected lines and
their coordinates, with no page annotations. Reject selections over
100 lines or 4 KiB before saving a partial range. The saved text
must expire before the underlying log. The [HTML preview](../../../packages/ui/docs/previews.md#preview-agent-changes)
shows a saved document with scripts disabled by default.

An approved [offline browser](../../../crates/crab-server/docs/repository-apis.md#inspect-a-running-html-change)
can also load an unchanged HTML page to exercise a script or stylesheet
change. The author chooses a path after loading the complete review.
[Admission](../../../crates/crab-server/src/api/agents/preview.rs)
requires a completed, unapproved workspace and both observed revisions.
Saved edits override Git, including deletions. Only untouched pages need
a bounded workspace read at the private pin. Recheck the grant before
recording the view. A missing or withheld page consumes no start.

The normal workspace lookup limits apply to each such open, including
retries. Allow up to 128 storage requests and 16 MiB fetched by the Git
operation, plus access checks and journal reads. Frame polling does not
repeat the lookup. The path goes to the guest with the manifest. The
review digest, edit list and model history stay unchanged. Browser-enabled
profiles include the admission policy in their digest.

**2026-12-29, selected guidance at `3e5a01a33`.** Writers can
[attach one file](../../../crates/crab-server/docs/repository-apis.md#attach-a-source)
to a new Ask or Develop prompt, including a selected issue. Opening the
dialog or typing a path reads no file. **Preview file** pins the displayed
branch tip and requests up to 100 lines and 4 KiB. Removing the selection
clears the excerpt and keeps the prompt. The [phone test](../../../packages/ui/tests/browser/agents.e2e.ts)
rejected a preview for a different path and checked the submitted coordinates.

In [embedded Chromium](../../../packages/ui/scripts/smoke-agent.mjs) on
macOS ARM64, the author selected line 2 of `AGENTS.md` from issue 1.
The [loopback model](../../../crates/crab-server/src/api/agents/tests.rs)
received only that line as untrusted user data and read the selected issue.
After reload, the author reviewed three files and approved a draft PR.
All three published blobs matched the review. Main stayed unchanged.

| Local issue trial | Full GET | Range GET | HEAD | PUT | LIST and DELETE streams | Total | Response bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Without guidance, `00ea838e8` | 1,338 | 187 | 292 | 150 | 100 | 2,067 | 1,438,029 |
| With guidance | 1,372 | 193 | 299 | 150 | 104 | 2,118 | 1,479,011 |

Both used the in-memory counting store with zero copies or multipart starts.
The store counts LIST and DELETE together here. Counts cover browser
activity through publication and blob verification. Scheduling affects the
difference. Both fit the 4,096-request and 16 MiB response budgets.
No external model or guest ran.

**File attachment replay, 2026-12-29 at `dfd8603c9` (rebased as `499737570`).** The
[event projection](../../../crates/crab-server/src/api/agents/views.rs)
uses the existing journal record and sequence for `file_context`.
It exposes the selected text, original citation and truncation flag.
Ordinary file reads keep citation-only results. The projection test
covers a blank line and a 4 KiB excerpt whose JSON escapes expand to
24 KiB. Both fit a 32 KiB event response. The [phone test](../../../packages/ui/tests/browser/agents.e2e.ts)
opened the saved text and its escaped representation at 375 CSS pixels
without requesting any repository data. Revocation cleared both.

[Embedded Chromium](../../../packages/ui/scripts/smoke-agent.mjs) on macOS
ARM64 recovered the selected line after a lost Ask reply and reload.
An expired reader lost the attachment. The [Develop test](../../../crates/crab-server/src/api/agents/publication_tests.rs)
received the file event over SSE, replaced the source branch and reopened
the saved conversation. It showed the original text and commit URL.
A new conversation started on the current tip with no inherited selection
or approval. For branch movement and an occupied proposal branch, the
browser spans used 833 and 807 store requests respectively, reading
534,561 and 528,090 bytes. Neither published a branch or PR.

The issue-to-draft trial showed the same selected guidance after reload
and checked the published blobs. Its in-memory store recorded 1,390 full
GETs, 193 range GETs, 299 HEADs, 150 PUTs, 104 combined LIST and DELETE
stream calls, zero copies and zero multipart starts. All three trials
stayed under 4,096 requests and 16 MiB of response data each. They used a
loopback model.

**2026-12-28, pinned HTML selection at `b4e429fb7`.** The
[Pi fixture](../../../crates/crab-server/src/api/agents/tests.rs)
added a stylesheet and deleted a page. After the branch moved, the HTTP
API refused the deletion, a symlink, screened content, an invalid path,
a non-HTML file and a stale revision. [Chromium](../../../packages/ui/scripts/smoke-agent.mjs)
could not open a page found only on the new tip. Selecting the original
page returned 202. The review digest and file list remained unchanged.

The browser interval including sign-in and both page selections recorded
356 and 365 local store requests in two runs, with 168,884 and 172,415
response bytes against a budget of 2,048 requests and 8 MiB. The counters
reported 259 and 268 full GETs respectively. Each run used 24 range GETs,
59 HEADs, six PUTs and eight other operations. A separate
[renderer](../../../crates/crab-server/src/cells/agents/preview.cjs)
check kept a nested HTML page unchanged and observed blue then green
text as its stylesheet changed. Neither check exercised signed dispatch
for the unchanged entry.

**2026-12-27, attachment preview.** The [HTTP fixture](../../../crates/crab-server/src/api/agents/tests.rs)
requested one line through `POST /selection` before creating a session.
Each preview used three HEADs and two LISTs with zero PUTs or DELETEs.
Both tests cap combined GETs and HEADs at 128, LISTs at 16 and bytes
read at 2 MiB. Counts include login and access checks on a local store.
The wider directory reuses one blob for the unrelated entries. These
measurements exclude fleet durability traffic.

| Source | GETs | Range subset | Bytes read |
| --- | --- | --- | --- |
| Root file | 25 | 4 | 15,499 |
| Nested file with 2,400 siblings | 29 | 9 | 40,641 |

**2026-12-28, Ask about changes.** The [comparison test](../../../crates/crab-server/src/api/agents/comparison_tests.rs)
opened a PR between diverged branches on macOS ARM64. The head added
98 paths since the merge base. The preview excluded a sensitive name,
a control character path and the file added only on the base branch.
[Chromium](../../../packages/ui/scripts/smoke-agent.mjs) showed the first
64 eligible paths and a truncation notice. The Pi request to a loopback
provider included exactly the previewed attachment. A separate HTTP case
used escaped filenames. Including entry 32 would have required 8,193
bytes with brackets and separators. Moving only the base during a paused
Git read returned HTTP 409 without disclosing the list.

The preview alone used three HEADs, two LISTs and no PUTs or DELETEs
in each case, under the file preview budgets above. The wide case adds
one unchanged directory with 2,400 files sharing a blob. The counts
exclude opening the PR, browsing the diff and submitting the question.

| Unchanged files | Names | Paths shared | GETs | Range subset | Bytes read |
| --- | --- | --- | --- | --- | --- |
| 0 | Short | 64 | 34 | 6 | 26,909 |
| 2,400 | Short | 64 | 35 | 7 | 33,346 |
| 2,400 | Escaped | 31 | 35 | 7 | 33,446 |

An optional [offline Chromium view](../../../crates/crab-server/docs/repository-apis.md#inspect-a-running-html-change)
runs a saved HTML entry and local assets. The operator approves the browser
in both the signed runner catalog and the pinned execution profile.
The [renderer](../../../crates/crab-server/src/cells/agents/preview.cjs)
fulfills requests at a fresh HTTPS origin under `.preview.invalid` inside
one browser context. Only the selected document can navigate. The context
starts offline with no cookies. At most 128 requests and 8 MiB of local
resources are eligible. No guest port, browser debugging connection or
repository script reaches the Crab UI.

The [AgentSession](../../../crates/crab-server/src/cells/agents/preview.rs)
owns one view at a time and three starts over the conversation. Each start
uses a fresh checkout and the frozen edits. The existing command alarm
renews execution authority, accepts a heartbeat every four seconds and
keeps only the latest 768 × 480 JPEG in the view record. The UI requests
a frame once a second while waiting and checks every four seconds at rest.
One initial frame and twelve clicks cost at most 312 KiB of JPEG data
before transport encoding. An unchanged cursor skips the image.
Numbered clicks use a signed allocation grant and a fixed guest writer.
A replay cannot advance the same step twice. There is no model call.

Reads check author access and the original delegation. A view ends on
close, continuation, approval, observed termination, cancellation or
access loss. Unconfirmed liveness stops reads after twelve seconds.
Both session expiry and a one-minute view limit bound the guest. The same
retirement path as a command removes the exact generation. The pilot
does not run dev servers or submit forms. Other model endpoints still
require separate qualification.

The [embedded browser smoke test](../../../packages/ui/scripts/smoke-agent.mjs)
recovers a draft after a lost publication reply, opens **Files changed**,
then asks about the comparison. The [loopback provider](../../../crates/crab-server/src/api/agents/tests.rs)
checks the modified and added paths. Deleting the comparison conversation
leaves the original draft conversation accessible. A separate HTTP check
rejects a mismatched base before inference.

For **Investigate failure** on a PR, the browser shows the tested merge
and starts the session on the visible head. The attachment binds the
attempt to that merge, PR number and both tips. The required workflow
trial substitutes the head for the tested merge and expects rejection.
It then follows the real check link, checks the redaction marker in
the page preview and selects only the error line. The loopback provider
checks that Pi receives that line without the marker or annotations. Merge queue
candidates and forks are excluded.

The [offline browser trial](../../../crates/crab-server/CELLAR.md#offline-agent-browser-trial)
ran on Linux ARM64 with a separately signed fixture image
`sha256:c2065e98a2dca251b637a78525c95c79056991559b32fee613bb9473253b4be4`.
The [guest test](../../../crates/crab-server/tests/agent_browser/render.cjs)
renders a React component with the output of a small Rust program.
Chromium captures a PNG in memory. Only the text summary crosses the
guest boundary. The first render showed two failures. Pi applied changes
to `api.rs` and `ui.js` and added `test.cjs`. The second rendered
one failure and checked zero, one and two. Review contained those three
files and the original branch stayed unchanged.

| Revision | Exit | Guest lifetime (ms) | Sampled CPU (µs) | Peak memory observed (bytes) |
| --- | --- | --- | --- | --- |
| 0 | 7 | 3,408 | 2,430,778 | 289,345,536 |
| 1 | 0 | 3,455 | 2,020,703 | 260,759,552 |

The loopback session through review took 12.48 seconds. It recorded
515 GETs including 63 ranges, 102 HEADs, 38 LISTs, 48 PUTs and 2 DELETEs,
321,033 bytes read and 25,724 bytes written. Both sampled block write
counters were zero.

Repeating on the rebuilt server took 27.16 seconds through review.
The two guests lived for 12.77 and 4.74 seconds, used 12.89 and 4.08
CPU seconds and peaked at 617,336,832 and 260,931,584 bytes. Sampled
block writes were 212,992 and zero bytes. The session used 629 GETs
including 63 ranges, 140 HEADs, 38 LISTs, 48 PUTs and 2 DELETEs,
352,062 bytes read and 25,723 bytes written. The monitor verified two
retired guests and unchanged daemon inventory in each trial. These
observations on a shared Mac do not establish a capacity limit.

**2026-12-27, interactive trial.** The [signed Linux test](../../../crates/crab-server/src/api/agents/tests.rs)
used a disposable ARM64 host, Cellar 0.4.0, a local fixture provider and
the working tree based on `00c46475a913`. The browser image was
`sha256:bfa2d25076c59676767bb4f67cae58c0086a5b637b81fda5a76dac0e85160a8f`.
Two commands exited 7 and 0. The issue-linked review added `index.html`
to the three files above. A stale workspace revision returned 409 and
a second member could not start a view. The UI driver verified that a
fresh anonymous context could not read the view. An unchanged cursor
returned no JPEG and the server disabled caching. In the third guest, the
reviewed script changed the image from blue to green on click. Closing returned
202 and reading the closed URL returned 404. The author approved the
review, lost the publication reply and recovered the draft after reload.
The saved digest matched, the draft branch pointed at the reported commit
and the original tip stayed unchanged. Seven loopback model requests
covered the entire conversation.

| Measurement | Through initial review | Through preview, approval and draft verification |
| --- | --- | --- |
| GET (range subset) | 549 (63) | 1,387 (146) |
| HEAD / LIST | 104 / 55 | 291 / 98 |
| PUT / DELETE | 55 / 2 | 129 / 4 |
| Bytes read / written | 328,861 / 29,001 | 857,074 / 65,537 |

The measured session took 15.96 seconds. Guest lifetimes were 2.238,
2.210 and 3.666 seconds. The third guest used 1.10 sampled CPU seconds
and peaked at 192,913,408 bytes. The monitor verified three nonoverlapping
allocations, zero sampled block writes and the original daemon inventory.
The first browser assertion sampled foreground text and aborted before
cleanup. The retry sampled an empty background region after removing
that test's stopped guest and networks. Unexpected host loss during live
review, the full Crab checkout and a live Develop provider still need
independent qualification.

1. Attach a selected file range, PR comparison and published review comments
   by immutable identity. Revalidate access to every source before use. Keep
   private pending reviews and other repositories out of scope.
2. Add **Investigate failure** to a specific Actions attempt. Read only
   authorized log pages and annotations under their existing disclosure rules.
   Show missing, redacted and expired data. A new proposal cannot change
   the original run's result.
3. Add a separately approved browser image for screenshots and integration
   tests. Serve previews through a separate origin with short-lived access,
   no Crab cookies, isolated storage, restrictive resource and navigation
   policy and a hard deadline. Revoke the route on cancellation or access
   loss. Never expose the guest port directly.
4. Qualify each additional model endpoint against the same replay, limits,
   permissions and task corpus. A provider switch starts a new configuration
   with explicit approval for any context sent to it.

**Exit.** A developer can trace a failed check to a change, inspect its
rendered effect and open a new reviewed proposal. Another account cannot
open the preview. Expired URLs and stopped sandboxes no longer serve content.
Release only the entry points with their own passing evidence.

### Phase 5 — fleet and release qualification

The [operator drain](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
closes new admission in the Repository transaction that also checks submission
identity. A private management read reports queue, publication, source and
history counts. The browser keeps existing sessions available during a drain.
These counts do not establish sandbox retirement or settlement of charges.
Before removing a profile, the [drain check](../../../crates/crab-server/deploy/check_agent_drain.py)
verifies the closed version and the repository identity on a supplied list
of private listeners. It rejects disagreement on the current epoch debit
and any pending queue work. Each listener costs one targeted status read.

The private [worker metrics](../../../crates/crab-server/deploy/operations.md#monitor-crab-agent)
observe local claims, gateway calls, tools and checkpoints. Only new
decisions enter the gateway counters. A dropped call increments the
unconfirmed count if the local worker lacks a checkpoint acknowledgement.
Use the durable reservation and settlement records for reconciliation.
The [optional alert rules](../../../crates/crab-server/deploy/operations.md#monitor-crab-agent)
report unconfirmed calls, interrupted budget writes, publication attempts
without receipts and sustained worker pressure within one namespace and
release. They use the existing private scrape. The [publication handler](../../../crates/crab-server/src/api/agents/review.rs)
tracks branch and draft writes separately until the session acknowledges
the receipt. The [worker](../../../crates/crab-server/src/api/agents/worker.rs)
tracks reservation through gateway entry and settlement after the saved
decision. The [drain report](../../../crates/crab-server/CELLAR.md#drain-the-agent-pilot)
remains authoritative across process loss.

**2026-12-27, management metrics.** The [Pi HTTP tests](../../../crates/crab-server/src/api/agents/tests.rs)
on macOS ARM64 used the private management router and a loopback provider.
Two attempts, including replay of the first turn, reported three gateway
calls, one tool observation and six microdollars in saved decisions. The
scrape added zero GET, HEAD, LIST, PUT or DELETE requests to the fixture
store. A failed gateway reply reported 201 microdollars reserved, zero in
saved decisions and one unconfirmed call. A second conversation stopped at
the actor ceiling. These observations cover one process and local storage.

**2026-12-28, unconfirmed writes.** At `8e4de9430`, the [Pi tests](../../../crates/crab-server/src/api/agents/tests.rs)
lost the repository acknowledgement after reserving or settling the debit.
Each raised only its own counter. The provider received zero requests on
lost reservation and one on lost settlement. A known organization budget
denial raised neither. The private scrape added no object-store requests.
Helm 3.19.0 rendered 23 rules. Promtool 3.5.0 verified operation, namespace
and release isolation, resets and expiry in the [alert tests](../../../crates/crab-server/deploy/helm/crab-server/qualification/agent-alerts.test.yaml).
Delivery through a deployed Alertmanager remains unverified.

The [restore drill](../../../crates/crab-server/CELLAR.md#restore-an-unconfirmed-publication)
used `--fleet --validation`, a loopback provider, Cellar 0.4.0 and three
processes on one macOS ARM64 host with versioned RustFS. The test peer
SHA-256 was `120981e22dd7e9642086e942ec738ad49a9ed1b1a567d3fc4fcd7997646c564b`
and the Node 24.15.0 worker source SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.
Each lost receipt raised one counter across the three private listeners.
After cold restart every counter read zero while the Repository still
reported one pending publication. Chromium recovered one commit and
draft. Recovery added no warning. A failed check blocked merge until
the separate writer reported success on the exact head. Private histories,
source pins and occupied slots returned to zero.

| Lost reply | Extra folders | Draft head | Stop to verified read | Checkpoint GET / range / HEAD | LIST / PUT | Bytes sent / received |
| --- | ---: | --- | ---: | --- | --- | --- |
| Branch | 0 | `8c3e4ead1b22` | 8.54 s | 119 / 1 / 2 | 7 / 1 | 72 / 141,369 |
| Branch | 1,200 | `a7a560a76105` | 10.09 s | 95 / 0 / 0 | 2 / 0 | 0 / 124,539 |
| Draft | 0 | `623cd33b0be0` | 8.75 s | 119 / 1 / 1 | 5 / 0 | 0 / 139,959 |
| Draft | 1,200 | `2f690fa4e4c2` | 8.90 s | 120 / 1 / 1 | 5 / 0 | 0 / 208,203 |

The checkpoint budget is 128 reads including ranges and HEADs. GET
excludes ranges. Counts include concurrent maintenance. No checkpoint
issued a POST or DELETE. All four trials used local failure domains.

**2026-12-28, worker staging.** The [release procedure](../../../RELEASING.md#crab-agent-staging-media)
used the four inputs from `814ea219b`, Node 24.15.0 and a disposable
Ed25519 key. Two local macOS ARM64 builds and two Debian 12 ARM64
container builds produced identical manifests and 201,666,560-byte
archives. The manifest SHA-256 was
`51353fccccd055b8e701952e7d3b1f79611d4a44eaf3ad51a490f9bf8d569cb7`.
The archive SHA-256 was
`b5e60a97373842ae0da718941a4c77168c2f0a71c8012a762820a216d9fe8637`.

The Linux rehearsal ran as an unprivileged user with no network.
It used verified local Node and npm archives. The worker typecheck,
11 Pi tests, byte comparisons, signing, offline installation and the
installed Node version check passed. One CPU and 768 MiB of memory
were available. The container consumed 91.6 CPU seconds and reached
the memory limit. It was removed after the trial. No provider or Crab
storage requests were needed. The manual CI job retains one unsigned
candidate for seven days, about 1.32 GiB-days before compression at
this size. The rehearsal did not dispatch GitHub Actions, use a release
key or repeat the serving-account namespace check.

**2026-12-27, worker upgrade rehearsal.** The [offline installer](../../../crates/crab-server/CELLAR.md#install-the-agent-worker-offline)
used two commits in a disposable Git repository and a temporary Ed25519
release key. The first build included the current worker and gateway files
from the worktree based on `00c46475a913`. An uncommitted edit did not
change its packaged script. The second build included the committed edit.
Rebuilding the first commit from the second checkout reproduced its archive,
manifest and signature byte for byte. Each archive occupied 201,666,560 bytes.

| Fixture source | Worker archive SHA-256 |
| --- | --- |
| `a464bddeddedc2316db9b49d24713fea2062aa11` | `e923e52f3a4c6a8dd767fe32482ca6ca6a049581fae5e75704a21e4ae13e91e9` |
| `ad11333d384861ef23c60d4d595be36440630a4c` | `b1d9dc7607ed8630d6bdecbc74d7a0074862a1ef124471e4d33c09988d68f157` |

On Debian 13 ARM64, the service account ran Node 24.15.0 under Bubblewrap
0.12.0 with an empty environment. Both versions passed the protocol 1
fixture, including a saved tool decision, observation and final answer.
The first installation also passed with its release archive offline.
A warm check of the second installation took 0.62 seconds. The installer
refused a source mismatch and an existing destination. Preflight rejected
a mismatched installation, an extra file, a writable script and a service-owned
read-only script. The original version remained usable. Reinstalling the
second version from signed media at a fresh path restored the worker.
The trial exercised the worker only. Server state, replicated storage,
guest execution and live provider calls were outside this rehearsal.

**2026-12-27, worker readiness drill.** The [startup probe](../../../crates/crab-server/CELLAR.md#agent-worker-startup-check)
uses the [same launcher and protocol](../../../crates/crab-server/src/api/agents/worker.rs)
as a real attempt. It runs once per configured installation at process
startup. It requires only local file reads and a short isolated process,
with no provider usage, session, storage requests or idle polling.
Serving requests still check the live lock and credential reference.

On macOS ARM64, the [process trial](../../../crates/crab-server/tests/qualify_agent_restore.py)
used the regular server built from the working tree based on
`00c46475a913`, Cellar 0.4.0, Node 24.15.0 and Pi 1.4.0.
The server SHA-256 was
`28658e2b29909fe76de7b4ebca722bfca87cc3272e80d0363e693bc22340d0ed`.
The embedded worker source SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.

With a valid lock and dependencies, an executable that exited successfully
without speaking Pi left the profile unavailable. After a restart with
Node, Chromium opened the Agents tab and found the question field.
Both starts preserved the Git tip and the empty admission ledger.
Only the subsequent test peer used a loopback provider. Disabling the
profile hid the tab after publication. The [HTTP tests](../../../crates/crab-server/src/api/agents/tests.rs)
also verified that a broken installation failed admission and did not
disable a healthy worker sharing the same dependency directory.

| Durability | Folders | Main commit | Invalid worker (s) | Healthy worker (s) |
| --- | ---: | --- | ---: | ---: |
| Object | 0 | `ae1e914092f3` | 0.51 | 0.68 |
| Object | 1,200 | `edce5666b365` | 0.54 | 0.64 |
| Fleet | 0 | `d9608a633276` | 3.95 | 4.64 |
| Fleet | 1,200 | `f039203549a1` | 11.44 | 4.50 |

Times include startup of all local processes. They cannot isolate the
cost of the probe. The first fleet trial stopped before preflight when
the management peer had not seen the newly created repository. The
fixture now waits up to 15 seconds for that initial catalog lookup.
All checks on restored peers still require immediate agreement. Running
the server probe with production Linux service limits remains open.

All 16 process cases passed with the startup probe, covering source
preview, a waiting conversation and both interrupted publication effects.
The library test peer SHA-256 was
`cd8f56331baeb846a0b492af4b6573056a1fff0938f2400956362948991b7009`.

**2026-12-27, interrupted read at a minute boundary.** The
[two-node test](../../../crates/crab-server/src/api/agents/tests.rs)
exceeded its 100-second wait during concurrent restore jobs. On macOS
ARM64 the same binary reproduced the timeout with a loopback provider
and a local SQLite object bucket. Cellar 0.4.0 scans once a minute for
cold alarms. Its scan opens only current or older minute prefixes.
The replacement recorded its waker lease 97 ms before the minute
containing the worker expiry. The only AgentSession entry was in that
next minute. The next periodic scan fell outside the wait.

With the [half-lease check](../../../crates/crab-server/src/cells/agents/journal.rs),
six timed runs finished in 63.00–65.42 seconds. In one, the replacement
recorded its waker lease 466 ms before the expiry minute and published
the exact expiry alarm 22 ms later. The new worker claimed after expiry.
Its management scrape showed one retry, one tool and one new model call.
The provider received two calls across both owners. The original timeout
and the disconnected browser were unchanged. Test binary SHA-256 was
`c4d99fe8f31387599fdf1cf50ae9a0cee248630fd7830b00dfe3ef747bdfcca0`.

The check replaces the previous alarm in the same transaction. A missed
renewal can add one local alarm and rearm per lease. It adds no repository
scan or model request. The trial did not measure remote storage traffic
or bound failover under partition.

**2026-12-27, source preview restore.** The [process trial](../../../crates/crab-server/CELLAR.md#restore-a-private-source-preview)
ran a debug build from the worktree based on `00c46475a913` with Cellar
0.4.0, object durability, macOS 26.6.2 ARM64, RustFS 1.1.0, Caddy 2.11.9
and Playwright 1.62.1. Server SHA-256 was
`b7e6df1dcbd2d101130b52e811e14c1a64423e72c6d083b380e121ae918af5fc`.
Each trial used one server process at a time, two local OIDC accounts with
Write access and a synthetic private repository. The larger fixture added
the two ordinary files per folder from the [checkout regression](../../../crates/crab-server/src/cells/checkout_tests.rs)
and selected a third file in the last folder.
The tables record the run with the installed Crab CLI 2.0.0-alpha.1.
Repeating both cases with a checkout-built 2.0.0-alpha.3 CLI took
4.33 and 5.06 seconds from stop to verified read. The restored reads
used the same 19 and 23 GETs including ranges, with no HEADs.

| Fixture | Captured commit → newer main | Current objects | Bytes | Copy | Cold startup | Stop to verified read |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| One file | `e3a7f8533a55` → `1c0ac39d9673` | 195 | 595,801 | 2.30 s | 0.84 s | 4.11 s |
| 1,200 folders | `9006fb6603ab` → `c3a431ea6e38` | 210 | 2,639,533 | 2.96 s | 0.90 s | 4.87 s |

After a clean stop the [copy verifier](../../../crates/crab-server/tests/project_root_backup.py)
selected current versions, checked hashes, metadata, tags and inventories
and copied them to a fresh bucket. The restarted process had an empty local
cache and could reach only the new bucket through its storage proxy.
The original ID recovered the same session. Changed input returned 409,
fresh work during drain returned 503 and a second writer saw 404 for both
private lookups. The restored session had one of two tool calls left.
The next excess read returned 429. A fresh Chromium login opened the
original citation and saw different text on main. Cancellation revoked
reads, reopening admission accepted a new session, and removing the
profile after another drain left Git readable.

The [storage counter](../../../crab/scripts/e2e/benchmark_hosted_git.py) includes
concurrent maintenance. Range GETs appear separately. Bytes are request
and response bodies at the storage proxy. Each file read stayed below
64 GETs including ranges plus HEADs. Backup verifies every copied object
and its tags on both sides. These small objects cost four GETs and one
PUT each, plus a versioning check, bucket creation and five inventory lists.

| Fixture and operation | GET | Range | HEAD | LIST | PUT | DELETE | Sent bytes | Received bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| One file, first read | 17 | 1 | 0 | 2 | 1 | 0 | 2,621 | 8,302 |
| One file, backup | 781 | 0 | 0 | 5 | 196 | 0 | 595,801 | 1,779,394 |
| One file, restored read | 17 | 2 | 0 | 2 | 1 | 0 | 2,970 | 8,647 |
| 1,200 folders, first read | 17 | 4 | 0 | 2 | 1 | 1 | 4,086 | 116,548 |
| 1,200 folders, backup | 841 | 0 | 0 | 5 | 211 | 0 | 2,639,533 | 5,902,395 |
| 1,200 folders, restored read | 17 | 6 | 0 | 2 | 2 | 0 | 4,576 | 126,483 |

**Three-process restore.** The same trial with `--fleet` and the checkout
CLI placed three local processes behind Caddy with separate data directories
and fleet durability. It required clean exits from all peers before copying
the bucket. Each replacement started with a new data directory. All three
private listeners reported the original queue, expiry and drain version.
The privacy, replay, tool allowance and browser checks passed in both runs.

| Fixture | Captured commit → newer main | Current objects | Bytes | Copy | Cold startup | Stop to verified read |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| One file | `ba8e497cfee3` → `d16bf5e0d2a0` | 176 | 537,075 | 2.09 s | 1.62 s | 4.75 s |
| 1,200 folders | `5cb295d305bd` → `679df5cd7175` | 167 | 2,998,170 | 2.29 s | 3.89 s | 7.31 s |

The two restored reads used 18 and 25 GETs including two and six ranges,
two LISTs each and 8,506 and 127,398 response bytes respectively. Neither
read interval recorded a HEAD, PUT or DELETE. Fleet durability can defer
object writes to later maintenance. Backups used 705 and 669 GETs, 177
and 168 PUTs, five LISTs each and no HEADs or DELETEs.
Repeating both modes with overlapping local trials took 4.23 and 4.77
seconds for object durability and 8.84 and 7.07 seconds for fleet
durability. These times include the offline copy and authorization checks.
They do not establish a recovery deadline.

Each source preview fixture used one RustFS instance. It exercised
source-only sessions through the API and rendered Git content in the
embedded UI. It made no model calls and allocated no sandbox.

**2026-12-27, waiting Develop restore.** The [Develop trial](../../../crates/crab-server/CELLAR.md#restore-a-waiting-develop-conversation)
used the same host and checkout with CLI 2.0.0-alpha.3, Node 24.15.0,
Pi 1.4.0 and a [scripted loopback model](../../../crates/crab-server/tests/agent_develop.py).
The test peer SHA-256 was
`3b88b8a288da93e11c892aa68742829c50f27285a951923e474b9e08ae753003`.
The worker source SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.
Only the library test binary accepted the fixture endpoint. Setup and
disablement used the ordinary server. No external provider or guest ran.

Pi read the note, changed it and asked a question. A prompt larger than
12 KiB forced a sealed page. With admission closed, the trial stopped
all peers and copied the complete root. Every peer on the replacement
reported the original admission state. Replay verified the original
events, deadline, usage and edit digest. A direct read of the copied
page found no plaintext prompt marker. A second writer received 404 for
the admission lookup, session, events and changes.

| Durability | Folders | Main commit | Objects | Bytes | Copy | Cold startup | Stop to verified checkpoint |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| Object | 0 | `8a9ccd01db53` | 233 | 683,051 | 2.98 s | 1.26 s | 5.58 s |
| Object | 1,200 | `a174c2c8335a` | 246 | 2,649,818 | 3.42 s | 1.16 s | 5.89 s |
| Fleet | 0 | `8a9ccd01db53` | 187 | 805,495 | 2.39 s | 4.15 s | 8.03 s |
| Fleet | 1,200 | `529f3e2f7694` | 183 | 3,406,890 | 2.13 s | 1.84 s | 5.55 s |

[Chromium](../../../crates/crab-server/tests/agent_develop.mjs) signed
in, answered the saved question and approved the proposal. Only the two
remaining decisions reached the model. Total fixture usage was 500 input
tokens, 250 output tokens and 10 microdollars. Chromium lost the success
reply after both publication receipts were durable. All peers restarted
with empty caches on the copied root. A new browser saw the commit and
draft. Repeating the captured approval returned the same result. Git
fetched one child of the original main with exactly the reviewed bytes.
Deletion retired the pin and private pages on the restored root. The
single branch and draft survived profile removal. The original backup
retained private data until disposal.

The following counts include concurrent maintenance. GET includes ranges.
Each browser interval includes sign-in and reload. Recovery includes
approval replay, PR enumeration and Git fetch. The object and fleet trials
ran concurrently. These measurements exclude the separate backup, direct
storage inspection and retirement checks.

| Interval | Folders | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes sent | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Object checkpoint | 0 | 56 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 51,021 |
| Object checkpoint | 1,200 | 58 | 2 | 0 | 2 | 1 | 0 | 0 | 72 | 87,912 |
| Fleet checkpoint | 0 | 70 | 0 | 1 | 3 | 0 | 0 | 0 | 0 | 56,006 |
| Fleet checkpoint | 1,200 | 66 | 4 | 0 | 3 | 0 | 0 | 0 | 0 | 162,835 |
| Object approval | 0 | 903 | 5 | 21 | 62 | 146 | 2 | 14 | 248,119 | 584,181 |
| Object approval | 1,200 | 888 | 21 | 20 | 55 | 147 | 2 | 14 | 548,425 | 1,952,622 |
| Fleet approval | 0 | 951 | 5 | 23 | 74 | 116 | 2 | 14 | 213,405 | 644,660 |
| Fleet approval | 1,200 | 1,005 | 21 | 26 | 83 | 104 | 2 | 14 | 286,390 | 1,528,415 |
| Object recovery | 0 | 439 | 2 | 2 | 24 | 22 | 0 | 3 | 38,080 | 392,988 |
| Object recovery | 1,200 | 448 | 12 | 2 | 24 | 25 | 0 | 3 | 50,044 | 581,164 |
| Fleet recovery | 0 | 485 | 10 | 7 | 40 | 20 | 0 | 2 | 31,813 | 374,119 |
| Fleet recovery | 1,200 | 643 | 28 | 9 | 45 | 25 | 0 | 2 | 7,798 | 1,231,001 |

The test caps GET plus HEAD at 128 for checkpoint verification, 1,600
for resume through publication and 1,024 for recovery. Both tree sizes
use the same limits. Backup used four GETs per object plus one, one PUT
per object plus one and five LISTs. These ceilings catch regressions on
the local fixture.

**2026-12-27, interrupted publication restore.** The
[stopped-root drill](../../../crates/crab-server/CELLAR.md#restore-an-unconfirmed-publication)
on macOS ARM64 used the working tree based on `00c46475a913`, Cellar
0.4.0 and the same Pi worker and loopback provider as the waiting trial.
The regular server SHA-256 was
`fc9bd07cf686656e8beb45b8c38c31e91d647edb62416fc375beb4f5efafaede`.
The library test peer SHA-256 was
`3e4676dcc42d68f3610e6b91cf9780f68dd2631a38b73f4bd65175555dfa87e4`.

After the named owner committed, the [test peer](../../../crates/crab-server/src/api/agents/tests.rs)
dropped the acknowledgement before the Agent checkpoint. The fixture
verified the public effect and the missing receipt before stopping the
writers. The replacement peers used empty caches and could access only
the verified copy. Times are in seconds. The final column runs from
stopping the writers through verification of the private checkpoint.

| Last effect | Durability | Folders | Main commit | Objects | Bytes | Copy | Start | Verified |
| --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| Branch | Object | 0 | `554413c7b36e` | 284 | 854,707 | 3.30 | 1.06 | 6.08 |
| Branch | Object | 1,200 | `b2d4c7cb5c9c` | 304 | 2,980,643 | 4.61 | 1.46 | 7.76 |
| Branch | Fleet | 0 | `c1f2c96ba097` | 229 | 964,045 | 3.39 | 2.19 | 7.55 |
| Branch | Fleet | 1,200 | `2fce1ed9945b` | 202 | 3,384,651 | 2.75 | 4.26 | 8.75 |
| Draft | Object | 0 | `0b8f42b3e06e` | 285 | 885,756 | 4.14 | 1.01 | 6.90 |
| Draft | Object | 1,200 | `1e1a7015f4f4` | 313 | 3,139,384 | 4.86 | 1.32 | 7.88 |
| Draft | Fleet | 0 | `c34c0a5add24` | 197 | 875,784 | 2.82 | 1.97 | 6.44 |
| Draft | Fleet | 1,200 | `5a3be099f7b9` | 203 | 3,648,370 | 2.36 | 4.09 | 8.02 |

Every restored queue held one unresolved publication. Cancellation and
checking a different approval returned 409. In a fresh Chromium profile,
**Check publication** sent no publish request. It recovered the original
commit or the commit and draft. Only the branch cases required **Retry
draft PR**, using the original approval after a second sign-in and check.
The hold cleared after draft confirmation. Another cold restart and
approval replay returned the same result. Git verified a single child
of the unchanged base and the reviewed file bytes. Each session used
five model calls and 10 fixture microdollars. No provider was billed.

Storage ranges below include concurrent maintenance and browser sign-in.
GET includes range requests. The check interval also includes rejection,
Git and PR probes. The four branch trials include a separate retry.
The maximum GET plus HEAD count was 470 for checking and 505 for retry,
each under the 1,024-request limit. Each interval read less than the
8 MiB budget for recovery. Backup cost grows with the entire root.

| Interval | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes sent | Bytes received |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Resume and approve | 763–949 | 0–20 | 14–23 | 54–80 | 78–155 | 2 | 12–13 | 172,199–682,792 | 493,441–1,884,734 |
| Stopped backup | 789–1,253 | 0 | 0 | 5 | 198–314 | 0 | 0 | 854,707–3,648,370 | 2,576,760–8,159,818 |
| Restored checkpoint | 57–71 | 0–3 | 0 | 2–3 | 0–3 | 0 | 0 | 0–14,887 | 52,078–96,779 |
| Check publication | 313–460 | 0–2 | 1–10 | 18–40 | 10–39 | 0 | 1 | 9,434–215,901 | 226,748–1,541,950 |
| Retry draft | 356–491 | 0 | 5–14 | 13–35 | 29–45 | 2 | 2 | 15,738–110,560 | 252,789–349,202 |
| Verify after restart | 427–625 | 2–36 | 2–8 | 26–47 | 19–27 | 0 | 2–3 | 5,613–57,043 | 319,283–717,269 |

**2026-12-27, process death during inference.** The
[crash trial](../../../crates/crab-server/CELLAR.md#lose-a-model-response-during-develop)
used the same macOS ARM64 host and Cellar 0.4.0 with a synthetic Pi
provider. Server and test peer SHA-256 on the worktree based on
`00c46475a913` were
`de8da8f15846e914d24db094d7f29aa30c89cdb26cc0f88757c1f58016994772`
and `03bd29e45c2048c91f41e866a1e07a7d51b6a622506b38002e62288a748eb191`.
The embedded worker SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.

The provider received the third request after a private edit and withheld
the response. The fixture killed every serving process, checked the old
process groups emptied and observed the gateway connection close. A
sequential fleet restart had timed out waiting for the first public
listener. Starting all peer transports before checking public readiness
allowed replica recovery. The first session read followed one full lease.

| Durability | Folders | Main commit | Crash to interrupted read | Stopped backup through cold verification |
| --- | ---: | --- | ---: | ---: |
| Object | 0 | `7d09cb88da57` | 62.544 s | 8.670 s |
| Object | 1,200 | `022b545a9638` | 62.165 s | 8.772 s |
| Fleet | 0 | `9e647049df77` | 60.136 s | 14.051 s |
| Fleet | 1,200 | `fcff696b13e5` | 62.408 s | 16.314 s |

Chromium showed revision one and, after a mobile reload, four
microdollars recorded and up to 239 unconfirmed. Resume returned 409.
Replaying the submission recovered the same session. A second writer
could not read it. The model received exactly three requests. No Agent
branch or draft appeared. Deletion retired private pages, the source
pin and the slot. The repository debit remained 243 microdollars after
profile removal. A clean waiting-session control on both object fixtures
published the reviewed draft with five decisions and ten microdollars.

The [fixture](../../../crates/crab-server/tests/qualify_agent_restore.py)
measures a separate idle minute before submission on the same repository.
The crash interval includes restart, maintenance and the first interrupted
read. Counts below are raw, with ranges included in GET. Bytes sent and
received are measured at the storage proxy from the client's perspective.

| Processes | Folders | Interval | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes sent | Bytes received |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | Idle | 218 | 5 | 26 | 95 | 50 | 0 | 0 | 41,593 | 162,300 |
| 1 | 0 | Crash | 490 | 9 | 26 | 147 | 112 | 0 | 7 | 143,024 | 753,213 |
| 1 | 1,200 | Idle | 301 | 41 | 28 | 103 | 72 | 0 | 0 | 1,225,406 | 1,766,213 |
| 1 | 1,200 | Crash | 540 | 14 | 26 | 147 | 114 | 0 | 8 | 699,450 | 3,580,728 |
| 3 | 0 | Idle | 816 | 0 | 64 | 255 | 91 | 1 | 0 | 135,699 | 723,791 |
| 3 | 0 | Crash | 1,232 | 36 | 57 | 300 | 191 | 1 | 11 | 270,009 | 1,579,992 |
| 3 | 1,200 | Idle | 836 | 12 | 64 | 259 | 94 | 2 | 0 | 748,980 | 3,316,445 |
| 3 | 1,200 | Crash | 1,361 | 63 | 57 | 304 | 198 | 1 | 11 | 1,203,136 | 5,911,803 |

The first object trial counted 153 LISTs without measuring idle work.
The four paired trials apply the recovery budget to positive differences
by operation. Peaks were 525 reads including HEAD and ranges, 52 LISTs,
104 PUTs and 2,595,358 bytes received, within 1,024 reads, 128 LISTs,
128 PUTs and 8 MiB. The browser and backup have separate budgets.
Independent host loss, real provider and guest failure, cross-version
recovery and production costs remain unqualified.

**2026-12-27, stopped upgrade between development builds.** The
[Develop drill](../../../crates/crab-server/CELLAR.md#restore-develop-on-a-different-build)
used the preceding server, test peer and worker with one local RustFS
instance and object durability. After the stopped backup, a replacement
peer built on `03d2b0e5923d` with SHA-256
`3e89fb757d22db88f96415b194091d25f71f28bfcd73bc2fdbff2a90d17839c5`
opened the copied root with empty caches. The saved question and files
were readable, but draft creation returned `503 discussion_index_unavailable`.
The drill now prepares the outdated discussion index on the replacement
before allowing approval. Both fixtures advanced from format 18 to 21.

| At backup | Folders | Main commit | Stop to read | Preparation GET / LIST / PUT / DELETE | Bytes sent / received |
| --- | ---: | --- | ---: | --- | ---: |
| Waiting | 0 | `ef5fc2bc4246` | 11.848 s | 2 / 0 / 2 / 0 | 20,601 / 270 |
| Waiting | 1,200 | `958a0d13935e` | 13.519 s | 2 / 0 / 2 / 1 | 25,802 / 270 |
| Branch receipt lost | 0 | `a64ca12a4149` | 9.456 s | 2 / 1 / 2 / 0 | 20,744 / 603 |
| Branch receipt lost | 1,200 | `708eaf23aa79` | 11.302 s | 5 / 1 / 2 / 1 | 23,401 / 44,042 |

Preparation includes maintenance. The last row includes three range
reads in GET. No interval recorded HEAD or POST. Chromium resumed the
waiting question or recovered the original published commit and required
an explicit draft retry. Each trial used five loopback decisions and
recovered one draft after another cold restart. Deletion retired the
private history, pin and slot while keeping the ten-microdollar debit. The
original tip and draft survived profile removal. The trial changed only
the test peer. Signed releases and independent hosts remain unqualified.

**2026-12-27, tool attempts across a stopped upgrade.** An initial
change to the attachment reader changed the [profile digest](../../../crates/crab-server/src/api/agents/profile.rs).
The copied root rejected the original submission with 409. Keeping the
reader unchanged and projecting the counter from the Repository access
check preserved the original delegation.

The same single-process drill upgraded the test peer from `c1c64200e`
to the tool accounting build based on it. The respective SHA-256 values
were `f2199293a448f3e27140777a4a26e3998cd57d7c78f2c0f8f2d05da613d09831`
and `e33dbbd3dc1f373b30afcc65fcdc02dc892b386c42d26c1c6ebe77640a5ae709`.
The CLI and Pi worker stayed fixed. Both the one-file and 1,200-folder
fixtures recovered three attempts while waiting and four after publication.
Separate process-loss trials recovered two attempts and the unconfirmed
third model call. Neither retried it.

With the rebuilt setup server, stopping after either the branch or draft
write left four attempts across recovery. Chromium confirmed one branch
and one draft. Across all eight Develop trials the restored checkpoint
read cost 56 or 57 full GETs, zero to four ranges, two LISTs and 50,976
to 160,585 response bytes. No HEAD, PUT, POST or DELETE occurred in that
interval. Two source-only trials with the regular server recovered one
of two slots used. After the second read, a 429 left the count at two.

**2026-12-28, three local peers across a stopped upgrade.** The
[Develop drill](../../../crates/crab-server/CELLAR.md#restore-develop-on-a-different-build)
stopped all writers while Pi waited for clarification. It replaced the
three `8e4de9430` peers with `240d4a9fa` peers on the same Mac. The test
executables had SHA-256 values
`120981e22dd7e9642086e942ec738ad49a9ed1b1a567d3fc4fcd7997646c564b`
and `a6a082365f587dbbf702ba25cf8dedfc9cee0009a0026ba3aa651a372d0591ba`,
respectively. The worker and execution profile stayed fixed.

| Extra folders | Main commit | Stop to verified read | Checkpoint full GET / range / HEAD / LIST | Response bytes |
| ---: | --- | ---: | --- | ---: |
| 0 | `bec1d299aecc` | 9.644 s | 99 / 1 / 2 / 11 | 103,489 |
| 1,200 | `9eb30a7cb84b` | 9.676 s | 85 / 1 / 2 / 7 | 162,068 |

Neither checkpoint read issued PUT, POST or DELETE. Both stayed within
128 object reads, 24 LISTs and 4 MiB. The browser test answered the
saved question and approved publication. Each trial used five loopback decisions
and retained ten simulated microdollars after deletion. Git and the PR
API confirmed the branch and draft survived profile removal. This covers
a coordinated restart on one host. Mixed versions and signed releases
remain unqualified.

**2026-12-29, refusal after a profile change.** The [rollback drill](../../../crates/crab-server/CELLAR.md#recover-after-a-profile-change)
changed the attachment code covered by the execution digest. The profile
ID, Node 24.15.0, Pi 1.4.0, loopback provider and Cellar 0.4.1 at
`2f1bf7fbc` stayed fixed. All processes ran on one macOS ARM64 host
against local RustFS. One peer used object durability and three used
fleet durability. These local builds used discussion index format 21.

| Input | Revision | SHA-256 |
| --- | --- | --- |
| Original test peer | `e095353af` | `8f2dc55228bc78ed0d0b61cbeeff089a6ab819d73111165da9a4b77fb46b8a26` |
| Replacement test peer | `fd97b08eb` | `61db057e20d846379ce87d6d3b30eedc8a31681df74044a4031ae0512a1820c2` |
| Setup and disablement server | `45ba9e36b` | `f8a160aeca9a3b1d26d7c18ecf4ac3aeb3d562de639eb695822593dc28c946ee` |
| Worker source | Both peers | `689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae` |

The replacement opened a cold copy. Only the author could look up the
submission. Reusing its ID returned 409. Chromium hid private state and
the API rejected further work without another model request. Every
listener still reported a pending drain. A second copy of the same
source versions let the original build recover from empty caches.
Recovery time starts at replacement shutdown and includes the second copy.
Traffic covers the refusal checks on the replacement, including sign-in,
Git and concurrent maintenance. Range GETs are separate. Bytes are
relative to the server.

| State | Peers | Extra folders | Base | Recovery | Objects per copy | GET / range / HEAD / LIST / PUT / POST / DELETE | Sent / received bytes |
| --- | ---: | ---: | --- | ---: | ---: | --- | --- |
| Wait | 1 | 0 | `43534c509764` | 7.412 s | 293 | 262 / 0 / 2 / 13 / 14 / 0 / 1 | 21,930 / 207,652 |
| Wait | 1 | 1,200 | `f28b3133b9cd` | 8.291 s | 280 | 273 / 5 / 3 / 17 / 15 / 0 / 1 | 22,911 / 233,899 |
| Branch | 3 | 0 | `7332ed94dac0` | 9.472 s | 224 | 354 / 0 / 5 / 27 / 15 / 0 / 1 | 18,792 / 205,326 |
| Branch | 3 | 1,200 | `60b0e0ab9105` | 9.626 s | 203 | 381 / 19 / 6 / 30 / 16 / 0 / 1 | 20,113 / 328,253 |
| Draft | 3 | 0 | `fff81d96681f` | 8.861 s | 224 | 324 / 1 / 5 / 26 / 14 / 0 / 1 | 5,213 / 210,447 |
| Draft | 3 | 1,200 | `5e7a524d158a` | 9.549 s | 239 | 408 / 32 / 12 / 35 / 24 / 0 / 1 | 7,437 / 1,306,329 |
| Crash | 1 | 0 | `66c7a483f276` | 7.111 s | 262 | 242 / 0 / 3 / 18 / 14 / 0 / 1 | 21,870 / 130,304 |
| Crash | 1 | 1,200 | `2610bb60ce30` | 5.560 s | 289 | 243 / 17 / 2 / 14 / 16 / 0 / 1 | 34,608 / 194,240 |

The refusal checks peaked at 452 reads against a limit of 1,024. The
restored checkpoint used at most 116 of 128 reads. Each of two separate
copies of N objects used 4N + 1 GETs, five LISTs and N + 1 PUTs. Neither
copy used range GET, HEAD, POST or DELETE. Each retained 913,201 to
4,889,596 bytes and received 2,772,356 to 10,751,388 bytes including
verification.

The waiting and lost branch reply trials used five decisions each.
The lost draft reply trials used seven. Each published one branch and
one draft. The Rust and React regression failed at the base and passed
on published heads `775f4f3976a6` and `fa748f231fb2`. A failing required
check blocked both merges with 409 until the head passed. Neither was
merged. Killing the server during decision three left 243 simulated
microdollars debited, including 239 unconfirmed. Recovery made no
fourth request and published nothing. Retirement cleared the holds,
source pins and private pages without refunding the debit.

A format 18 setup binary could not perform PR writes after the newer
build prepared the index. The drill now stops on that mismatch before
model work. Independent host loss, active sandbox recovery and upgrades
from signed releases still need separate trials.

1. Separate API and runner hosts on independent Linux machines. Exercise
   controller, runner, peer, network and object-store failure under concurrent
   Git traffic. Verify capacity after cold replay and repeated host loss.
2. Measure the supported repository sizes and toolchain images with empty
   and warm caches. Test CI contention, cancellation latency, budget exhaustion,
   storage pressure and cleanup across transfers and deletion.
3. Install from signed release media. Rehearse full-root restore, coordinated
   upgrade and disablement with pending admissions, waiting sessions,
   unconfirmed publications and retired profiles.
4. Publish the supported platform, provider, network and recovery matrix.
   Document capacity planning, policy changes, data disclosure, retention,
   troubleshooting and the operator's drain procedure.

**Exit.** All applicable acceptance rows have evidence on the published
artifacts and supported topology. Unqualified combinations fail preflight
or remain disabled. Record operational limits and open issues in the release
notes.

## 10. Verification and production acceptance

### Full development scenario

Freeze a Crab checkout and a small private fixture with a reproducible
validation failure. Keep a deterministic model trace for regression tests
and run the same task separately with the live approved provider. Score
observed behavior and policy compliance independently of the model's wording.

1. Push the fixture through Git, enable the approved profile and sign in to
   the embedded UI. Open an issue whose expected user-visible result is
   specified by a failing browser test. Start Develop at the displayed tip.
2. Observe a real model call, an authorized source read and a failing command.
   Require a Rust change, a React change and a regression test. Capture the
   sealed manifest and verify the original branch is unchanged.
3. Close the browser and stop the session owner after an acknowledged edit.
   Restore through another owner. Verify the same file hashes, no second
   saved model call, no duplicate command and no remaining old sandbox.
4. Run the UI checks and rebuild the embedded UI before the server checks.
   Start an isolated test instance and drive the changed behavior through
   the browser. Confirm the visible result and persistent server state.
5. Approve the exact diff. Lose each publication reply in separate trials.
   Compare the final Git tree with the reviewed manifest and query the PR
   by its original submission. Verify exactly one branch and one draft PR.
6. Exercise the normal ready-for-review flow. A failing independent required
   check must block merge. Confirm the correct revision can qualify through
   normal policy. Expire the session and verify that the PR survives while
   private payloads, source root and compute charges are released.

The [committed checkout trial](../../../crates/crab-server/CELLAR.md#repair-a-committed-crab-checkout)
seeds an issue preview defect in a disposable copy of Crab. A scripted
Pi session must restore the [Rust excerpt logic and regression tests](../../../crates/crab-server/src/api/agents/excerpt.rs)
and [React preview](../../../packages/ui/src/features/agents/issue.tsx).
The fetched tree must match the complete original tree, including paths
outside the review. Run once with normal delivery and once for each
lost acknowledgement after the branch or draft owner commits. Each
run uses a fresh repository. A receipt check after reload must recover
the approved commit without creating a missing draft. Only the branch
case permits a second publication request with the same approval.

The object-store budget per repository from opening the issue through
deleting the conversation is under 4,096 GETs and HEADs combined, 512 LISTs,
512 PUTs and 64 MiB read. The counter includes ranges in GETs and excludes
initial receive and the final independent fetch.

The [signed issue trial](../../../crates/crab-server/CELLAR.md#require-a-signed-build-before-review)
adds two commands to this same session. A fresh guest must reproduce
the exact failure before editing. A second guest must reconstruct the
reviewed tree and pass the Rust excerpt tests, UI tests, UI build, server
build and runtime identity check before Pi proposes publication.
Allow 48 MiB of additional reads per guest for a source pack, based on
the measured 43 MB checkout. The combined limit is 160 MiB. Request
limits stay unchanged. This scenario still needs a signed Linux run.

**2026-12-30, complete Crab repair.** On macOS ARM64 with Cellar
`2b7e56bd9`, Node 24.15.0 and Pi 1.4.0, embedded Chromium approved
the two-file repair in three private repositories. Each independent
fetch matched tree `839cf68c82595c5ccb1d8bfa6a8977a83ecbf13e`.
The original branch stayed put. Each repository retained one Agent
branch and one draft after session deletion. A lost branch reply needed
explicit approval again to create the draft. A lost draft reply needed
only a receipt check.

| Lost reply | GET (range) | HEAD | LIST | PUT | DELETE | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| None | 1,183 (124) | 270 | 51 | 105 | 6 | 3,919,940 | 1,001,201 |
| Branch | 1,401 (126) | 324 | 58 | 117 | 8 | 4,114,329 | 1,008,282 |
| Draft | 1,334 (121) | 308 | 54 | 105 | 6 | 4,050,570 | 1,001,203 |

Each session used five tools and a scripted loopback provider. These
measurements cover one local peer and exclude signed commands. Earlier
attempts timed out during sign-in on a slow loopback connection. All
three passed after a host restart with the same navigation deadline.

**2026-12-27, validation form.** The [small private fixture](../../../crates/crab-server/CELLAR.md#verify-a-rust-and-react-fix)
used Pi 1.4.0, Node 24.15.0 and Cellar 0.4.0 on one macOS arm64 host.
Chromium selected **Implement with Agent** on issue 1. Seven loopback
model calls cost 14 simulated microdollars including recovery. The owner
reviewed two replacements and a new Rust test. The [independent verifier](../../../crates/crab-server/tests/agent_validation.py)
compiled only exact fixture bytes with Rust 1.100.1 and Vite. At the base,
the regression exited 101 and the [React form](../../../crates/crab-server/tests/agent_validation.mjs)
hid the 422 response. Both the reviewed files and the fetched Git commit
passed the regression, displayed **Name is required** and cleared it
after a valid save.

With zero and 1,200 unrelated folders, two single-process trials on
`824e72210` restored a waiting session from a stopped root. Main stayed
at `bb1fc652f52f` and `bab70dc1a3c8` respectively. The private history,
source pin and slot retired 31.17 and 31.18 seconds after the ten-minute
deadline. Drafts at `ae82a7d42712` and `c05d22f08e0c` survived expiry
and profile removal. A separate writer reported failure on the head and
success on the base. Merge returned 409 until the writer reported success
on the tested head. Neither trial merged the PR.

The browser stayed closed during the wait. Including deployment-wide
maintenance, the two idle intervals used 2,882 and 2,905 full GETs,
zero and six ranges, 255 and 256 HEADs, 824 and 828 LISTs, 391 and 401
PUTs, four POSTs and six DELETEs each. The server sent 372,192 and
807,883 bytes and received 1,918,022 and 2,820,452 bytes. These totals
cannot isolate the cost of a single session.

Separate trials lost the branch or draft reply and restored the committed
effect before the private receipt. Only a missing draft required an explicit
retry. Each submission produced one direct child of the pinned commit and
one linked draft. These trials deleted the session after recovery.

The table shows object-store traffic during the first three-peer
lost-draft trial after batching (test peer SHA-256
`f2e6b8967ad272ef1d681487a9b035d8ff47dc2019c8bf031855761cc2b7527b`).
Counts include sign-in and background maintenance. GET
excludes ranges. Bytes are relative to the server. The two browser steps
allow 1,600 reads each, the checkpoint 128 and recovery 1,024.

| Step | Extra folders | GET / range / HEAD | LIST / PUT / POST / DELETE | Bytes sent / received |
| --- | ---: | --- | --- | --- |
| Issue to review | 0 | 919 / 5 / 26 | 107 / 145 / 2 / 27 | 400,267 / 552,979 |
| Issue to review | 1,200 | 866 / 7 / 26 | 99 / 131 / 2 / 27 | 840,522 / 1,283,600 |
| Approve and publish | 0 | 999 / 5 / 22 | 66 / 105 / 2 / 13 | 289,328 / 738,040 |
| Approve and publish | 1,200 | 1,026 / 27 / 23 | 73 / 99 / 2 / 13 | 478,902 / 2,763,134 |
| Cold checkpoint | 0 | 119 / 1 / 2 | 7 / 0 / 0 / 0 | 0 / 107,921 |
| Cold checkpoint | 1,200 | 113 / 3 / 2 | 7 / 0 / 0 / 0 | 0 / 181,162 |
| Recover publication | 0 | 685 / 3 / 8 | 43 / 25 / 0 / 2 | 7,765 / 591,465 |
| Recover publication | 1,200 | 646 / 32 / 7 | 45 / 19 / 0 / 2 | 5,639 / 763,514 |

After rebasing onto `8bea8c2e9`, the peer built at `824e72210` (SHA-256
`858319b260090bc7cf44918bd5110577d10a0cf64b5ebb71ae0cf23614a2f9f3`)
restored both sizes from `ca1214b90` after a lost branch reply. Checkpoint
reads took 93 and 92 requests. The draft retries reused commits
`924cdc0d929a` and `91280a95e4df`. A repeat of the three-peer trial on
the rebased build recovered drafts at `57a2cb139e04` and `050b6898a007`
without retrying publication. Checkpoint reads took 125 and 122 requests.
The setup server, CLI and Pi worker stayed fixed across the peer change.

On 2026-12-28 the single-node object restore drill pinned the review
revision and checked the file count before and after a lost branch
receipt. Both sides used the same local build at `1a0882f7d` with
Cellar 0.4.0 and the loopback provider. The peer SHA-256 was
`8b10205812a2b81c4a9b7d12f3952494f26edd6a882b7b1ea160607af4591157`
and the Pi worker source SHA-256 was
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.
With 0 and 1,200 unrelated folders the restored checkpoint took
93 and 92 reads, plus 3 and 2 LISTs, respectively. Neither read wrote
objects. The recovered draft heads were `9a550c036e1f` and `2af4d19a9e0a`.
Both passed the Rust and React regression on the published tree.
A failing required check blocked each merge with 409. Both became
eligible after the head passed. Neither draft was merged.

The [mobile recovery trial](../../../crates/crab-server/tests/agent_develop.mjs)
repeated the two single-node trials on 2026-12-28 with the UI at
`79e654cff`. The macOS ARM64 peer SHA-256 was
`cf94d2a84027fc70034764e4de8f6a39bb86cbe0c53858477de87696d0c6a3c4`.
Cellar, Pi and the loopback provider stayed fixed. The restored checkpoint
took 92 GETs at both sizes. At 390 px, Chromium checked the recovered
branch, opened the list and selected the current session. It retained
the commit and sent no publication request. Each explicit retry sent
the original approval once and recovered one draft. The published heads
`7a967c58d500` and `fcb12b199cf3` passed the same Git and required-check
tests.

The measured retry includes a fresh sign-in, the review and the draft write.
Neither trial used a range read.

| Unrelated folders | GET | HEAD | LIST | PUT | POST | DELETE | Sent bytes | Received bytes |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 419 | 6 | 18 | 34 | 2 | 2 | 65,921 | 361,425 |
| 1,200 | 425 | 6 | 18 | 34 | 2 | 2 | 59,301 | 365,400 |

**Prompt limits, 2026-12-28.** The [validation trial](../../../crates/crab-server/CELLAR.md#verify-a-rust-and-react-fix)
repeated the lost branch reply on `31f98db87` with exactly 16 KiB of
text and a 30 KiB JSON string. The macOS ARM64 peer SHA-256 was
`ade9619194a203e7e85696ef894481a387a0f6bed1351c3e0b63efa8988b6f5c`.
Both trials recovered the complete first event and the same seven
loopback calls. Published heads `346e9e25f6be` and `b3ba3596674b` passed
the regression. A failed required check blocked each merge with 409.

The restored checkpoint stayed within 128 reads and 4 MiB received.
The intervals include concurrent maintenance. Neither used HEAD, POST
or DELETE. Range GETs are counted separately.

| Unrelated folders | Full GET | Range GET | LIST | PUT | Sent bytes | Received bytes |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 92 | 1 | 2 | 0 | 0 | 124,799 |
| 1,200 | 94 | 0 | 3 | 2 | 6,519 | 124,126 |

**2026-12-29, metered Develop.** The [single-session trial](../../../packages/agent-worker/README.md#verify-a-synthetic-develop-change)
at `268adfb9a` used the embedded UI, an in-memory object store and a
loopback model on macOS ARM64. These trials used Cellar `2f1bf7fbc`,
Node 24.15.0 and Pi 1.4.0 with worker source SHA-256
`689b0ce797ea5bac6e8b4cbf13c5b0c2249f392c909bf05cb6305053a6cb6aae`.

Chromium opened the issue at `2929f34f2563`. Six saved decisions included
the issue read, two file reads, one edit and a proposal. Summed usage
matched the session at 600 input and 300 output tokens and 540 simulated
microdollars. The Rust regression failed on the base and the React form
hid the error. Both the review and the published files passed for blank
and valid input. After reload, the approval ID and digest matched the
receipt. Deleting the conversation left one draft at `636fbecb85d1`. Git
returned exactly the three reviewed files with the original parent and
unchanged `main`. Only the known fixture bytes ran locally. This trial
used no paid provider, guest or repository command.

**Cold replay of read receipts.** With RustFS and object durability,
`9068584e6` recovered a lost branch reply. The author saw the original
file text, including CRLF, after reload. With three local peers and
fleet durability, the same build refused the old profile after a lost
draft reply. Restoring a fresh copy with `8349cc927` recovered the draft
and the original generic tool receipts. Each run made seven loopback
calls, blocked merge on a failing head check and released the session
slot, source pin and private history.

The restored checkpoint stayed below 128 reads including ranges and
HEADs, 24 LISTs, 40 PUTs and 4 MiB received. Counts include concurrent
maintenance. No trial issued POST or DELETE in that interval.

| Peers | Unrelated folders | Draft head | Full GET | Range GET | HEAD | LIST | PUT | Sent bytes | Received bytes |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | `f4b4b0465211` | 95 | 0 | 0 | 2 | 0 | 0 | 125,676 |
| 1 | 1,200 | `2775860ac828` | 95 | 0 | 0 | 3 | 0 | 0 | 126,065 |
| 3 | 0 | `dbc2d4ec9497` | 122 | 1 | 2 | 7 | 1 | 72 | 143,727 |
| 3 | 1,200 | `e79bb2bd8468` | 122 | 1 | 2 | 7 | 0 | 0 | 210,908 |

The recovery trials used the ordinary status API. Running the full Crab checkout
with an approved live model, signed guest commands, independent Actions
checks and separate failure domains remains a release gate.

### Fault and regression matrix

| Inject or observe | Required result |
| --- | --- |
| Duplicate prompts, conflicting IDs, stale tabs | Same submission recovers once. Conflicting input cannot replace it or spend again. |
| Old owner, stale lease, forged or cross-class ticket | No new effect or accepted result. Original cleanup remains possible. |
| Revoke access during inference, log read or approval | Stop new disclosure and execution. Authorized cleanup outlives the grant. |
| Move, delete or recreate a branch, transfer or reuse a repository name | Captured source never silently changes. UUID and epoch fence old work. |
| Malformed worker output, missing model usage, corrupt payload or full disk | Bounded visible failure. No invented receipt, successful test or released uncertain charge. |
| Interrupted command, lost sandbox open or delete reply | Inspect the original allocation. No blind replay or duplicate live sandbox. |
| Untrusted output and repository instructions | No host execution, credential disclosure, arbitrary egress, active content in the UI or trusted check. |
| Slow subscriber, owner handoff, expired cursor | Bounded memory and a consistent timeline with replay or explicit refresh. |
| Cancellation races approval, head movement or PR submission | One authoritative decision for each effect. Previously committed work stays visible. |
| Transfer, GC, restore and deletion | Retain required roots and pending receipts. Reclaim only unreferenced bytes and verified retired allocations. |
| Mixed workload | Actions, issue transfers, pushes and review reads continue within measured budgets. Idle sessions produce no polling load. |

Extend the [manual dispatch and browser tests](../../../crates/crab-server/src/api/actions_tests.rs),
[checkout suite](../../../crates/crab-server/src/cells/checkout_tests.rs),
[hidden root tests](../../../crates/crab-server/src/git/receive/tests/faults.rs),
[file-command tests](../../../crates/crab-server/src/api/contents/tests.rs)
and [PR replay tests](../../../crates/crab-server/src/api/pulls/readiness_tests.rs).
Use the [Actions qualification fixtures](../../../crates/crab-server/tests/actions/)
for host setup and fault injection. A mocked UI test cannot establish a Git
effect or child retirement.

### Local checks during implementation

The [Rust CI job](../../../.github/workflows/rust.yml) selects four
loopback tests for Agent changes, manual runs and merge groups. It checks
the browser contracts first and reuses the resulting server test build
with Node 24 and headless Chromium before server linting. The tests cover
Ask continuation in the embedded UI, Cellar owner handoff, command refusal
without an executor and [repair through a draft PR](../../../crates/crab-server/CELLAR.md#repair-a-committed-crab-checkout).
Keep signed Linux commands and paid provider trials on dedicated hosts.

From the repository root, after the documented toolchain and storage checks,
run the affected suites in this order. Install Chromium as described in the
[worker guide](../../../packages/agent-worker/README.md#run-the-server-integration-tests).

```sh
npm ci --prefix packages/agent-worker --ignore-scripts
npm run typecheck --prefix packages/agent-worker
npm test --prefix packages/agent-worker
npm ci --prefix packages/ui
npm run typecheck --prefix packages/ui
npm test --prefix packages/ui
npm run test:browser --prefix packages/ui
npm run build --prefix packages/ui
cargo check -p crab-server --locked
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib -- api::agents::tests agent_session
cargo test -p crab-server --locked --lib api::contracts::browser_contracts_match_server
cargo nextest run -p crab-server --locked
cargo clippy -p crab-server --all-targets --locked -- -D warnings
cargo check-layout
cargo format --check
```

Also check and test with `--no-default-features` and every affected feature
set. Run the [UI contract regeneration procedure](../../../packages/ui/README.md#server-owned-contracts)
when the Rust wire types change. Check affected Git consumers separately
when the hidden ref API changes.

## 11. Dependency and release gates

### Installation and upgrades

The [staging workflow](../../../.github/workflows/agent-media.yml) compares
two builds and rehearses offline installation with a disposable key.
It retains only the unsigned manifest and worker archive for seven days.
The [offline signer](../../../RELEASING.md#crab-agent-staging-media) checks
the independently approved manifest digest, reconstructs the manifest
from four Git inputs and the staged archive, and verifies the detached
signature before exposing the distribution. It needs no npm installation
or provider credentials.

The [offline installer](../../../crates/crab-server/CELLAR.md#install-the-agent-worker-offline)
checks a detached release signature, source revision, platform and bundle
digest before installing a new versioned directory. The
[installer tests](../../../crab/scripts/tests/test_agent_worker.py) use
disposable keys. A production release still needs independent approval,
signed distribution and upgrade evidence.

- Ship a versioned, signed worker bundle with Node, locked Pi dependencies,
  protocol version, tool schemas and provenance. Pin the sandbox image and
  execution policy separately. Review all lockfile changes. No runtime package
  installation on a serving host.
- Validate the selected endpoint, credential reference, network policy, image,
  worker isolation, disk and memory quotas and capacity before accepting the
  corresponding mode. A disabled deployment needs neither Node nor a model
  credential. A failed agent preflight must not weaken existing Actions policy.
- Register the class, namespace and private operation catalog together on
  every peer. Initialize fresh Repository state explicitly. Prepare existing
  repositories with stopped writers, backups and readiness verification under
  the [native preparation contract](../../../crates/crab-server/CELLAR.md#preparation).
  No lazy schema creation during ordinary requests.
- Drain new admission first. Finish or interrupt active turns, settle outstanding
  publication, preserve cleanup metadata and retire children before changing
  profiles. Keep the original worker available for compatible recovery or
  require a new session. Do not replay a turn against a changed tool set.
- Upgrade peers together. Disablement blocks new work and preserves authorized
  status and cleanup. Binary rollback against a changed format requires its
  own proof. Otherwise restore the matching complete root and release bundle,
  reconcile external effects and resume only after verification.

### Operations and evidence

Track queue age, active attempts, time to first response, tool duration,
checkpoint latency, cancellation to retirement, usage reservations versus
settlement, retries, output bytes, storage requests and oldest pending
cleanup. Alert on expired live permits, unconfirmed publication, growing
cleanup debt and budget reconciliation failures. Keep labels low-cardinality.
Record actor, repository, policy revision, operation ID and outcome in the
authorized audit history. Exclude prompts, source, model payloads, command
output and credentials from metrics and ordinary logs.

For each trial record the Crab and Cellar revisions, worker and image digests,
provider and model, platform, durability mode, topology, fixture commit, fault
point, observed Git and UI effects, costs, final resource inventory and
remaining gaps. Keep fixtures synthetic and evidence redacted. Update the
[server runtime guide](../../../crates/crab-server/CELLAR.md), operator docs,
[repository UI guide](../../../packages/ui/README.md) and published server
documentation when the corresponding behavior ships.
