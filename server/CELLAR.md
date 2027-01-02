# Native Cellar runtime

Cellar is the Cell runtime embedded in `crab-server`. Upstream renamed
the project to Cellule in 0.5.0. Crab uses the `cellule` SDK at revision
[`95b8b82e7`](https://github.com/crabbuild/cellar/commit/95b8b82e7283dbf3a7becde918b23ac7f24891fb)
with the memory-4 container class. This revision includes the replication and SQLite
checkpoint changes since [0.4.1](https://github.com/crabbuild/cellar/releases/tag/v0.4.1).
See the [three-node Git comparison](../docs/benchmarks/forgemark-cellule-f104f938-rustfs.md)
for throughput, latency and restart checks against Git and replicated Enroute.

The matching `cellule-container` adapter supports
[native Actions qualification](../docs/architecture/crab-actions-runner.md#cellar-qualification)
and signed executor enrollment. By default the serving node installs
no container engine or execution class. The CLI and
management route report the SDK version and revision selected in the workspace
lockfile, for example `0.5.0+95b8b82e7`. The runtime identifier remains
`cellar`, as do the `crab_cellar_*` metrics and `.crab/cellar/` storage prefix.

Cellar owns Cell execution. It routes requests to the node that owns a Cell. It
manages leases, activation, replication, recovery and eviction. It keeps each
Cell's SQLite database and LTX log on local disk and publishes them to object
storage.

Crab keeps the product rules. Crab owns HTTP authorization, Git publication,
repository policy and the catalog. Name, UUID, and prefix partitions persist
through Cellar, independently of each Repository Cell.

This page covers the runtime and its storage, the data each Cell class owns,
the explicit preparation each upgrade needs, fleet lifecycle, operator changes
and verification evidence.

For illustrated walkthroughs of entity ownership, issue creation, and issue
transfer, see [How Crab Server models repositories in Cellar](docs/cellar-architecture.md).

![crab-server runs one native Cellar node. The node hosts Repository, Organization and Directory Cells, keeps local SQLite and LTX state, publishes to object storage and talks to peer nodes over private mTLS.](../diagram/crab-server/cellar-runtime.svg)

## Runtime and persistence

### Dependency pins

**Use a fresh fleet for 0.5.0 qualification.** The SDK changed its
[peer stream protocol](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/log/mod.rs#L3173)
and [follower state checksum](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/log/follower_state.rs#L52).
An existing follower can reject its previous state. Keep the old fleet
and its journals intact until a migration has verified recovery of
acknowledged pushes. A same-version restart tests only the new format.

- The workspace matches Cellar's exact `rusqlite = 0.40.2` dependency. It
  disables the default features. It keeps bundled SQLite, statement caching and
  checked unsigned integer conversions.
- Cache inspection propagates progress-handler setup errors.
- The linked libsqlite3-sys 0.38.2 bundles SQLite 3.53.2. That release includes
  the upstream [WAL-reset fix](https://www.sqlite.org/wal.html#walreset) for
  concurrent write/checkpoint connections. This removes the old SQLite
  dependency blocker. Provider, fault, resource and cross-platform
  qualification gates remain.
- `cellule` and `cellule-container` come from the same Git revision. There are
  no dependency patches or vendored changes.
- Cellar serializes reload capture with checkpoint work. Reload therefore
  keeps only the database position already uploaded to object storage.
- A detached effect uses one cancellation-aware join. Node renewal
  timeouts distinguish preparation from a submitted conditional write.
  A submitted write may commit after timeout. Cellar must reconcile it
  before relying on the new lease.
- The serving lease is six seconds across the fleet. Normal renewal every
  two seconds budgets 30 conditional writes per node per minute, up from
  18 for a ten-second lease. Slow renewals can increase traffic. Check
  renewal latency and false evictions under storage pressure before rollout.
- Mixed Cellar runtime versions are not qualified.
  Do not roll back to 0.4.0. It cannot read the journals in which
  followers now keep the latest commits.
- Cellar signs its internal `/do/`, `/cell/` and `/evict/` routes with the
  fleet key and hides handler errors from clients. Crab calls none of those
  routes and keeps `expose_errors` off.

The [peer forwarder](src/peer/mod.rs) retires idle connections to the
loopback Cellar HTTP server after a 10-second pool timeout. Even allowing
another sweep interval, this leaves time before Cellar’s 30-second header
deadline. Active requests and upgraded tunnels have separate lifetimes.

### Cell classes

The compiled application binds these Cell classes:

| Binding | Cell | Owns |
|---|---|---|
| `REPOSITORIES` | One native `Repository` Cell per catalog UUID | Repository collaboration records |
| `ACTION_RUNS` | One native `ActionRun` per repository UUID, run UUID and attempt | Frozen manual, push or pull request plan, job states, cancellation and queue expiry |
| `AGENT_SESSIONS` | One native `AgentSession` per repository UUID and session UUID | Private journal, worker lease, approval, start receipt and expiry |
| `DIRECTORY` | One shared native `Directory` Cell | Private qualified account keys and chosen public actor profiles |
| `ORGANIZATIONS` | Independent native `Organization` Cells | Explicit membership, invitation and team authority |
| `CATALOG_PARTITIONS` | Name, UUID, prefix, decision, and audit partitions | Repository placement, lifecycle, grants and audit state |
| `XET_INDEXES` | Directory and four-bit hash-prefix Cells per repository, plus six-bit shared candidate Cells | Derived Xet placements, xorb descriptors, verified file identities, and reuse metadata. Each Cell has a 5 GB occupied SQLite page budget. |

Repository grants remain in the catalog. Team grants resolve against current
Organization membership.

The Repository reserves a queue slot and freezes each manual submission
before publishing the Git roots. A reservation has no groups, deadline or
start delivery. After verifying both edits in the Capsule plan receipt,
the server submits the binding, selected commit and transaction ID.
The Repository converts that reservation into a run and start delivery
atomically. Lost replies reuse the original intent. A different actor,
payload, commit or conflicting confirmed transaction cannot replace it.
A pending capture remains charged until confirmed.

The single Repository alarm selects the earliest issue-transfer, Actions,
SQL or Agent deadline. Each wake rotates the first domain and gives each one
a bounded turn. Each delivery writes a retry
before contacting another Cell. An identical start can recover a lost
reply without replacing the original plan or resetting its deadlines.
The receiving ActionRun initializes its own schema only on a start command.
The Repository replaces pending workflow and queued job group owners
atomically with admission. Each run tracks its remaining slots by digest.
Replacements and job results share one pending update per run. A writer
cancellation or workflow replacement supersedes the whole batch. The
first whole-run request owns the cause. Only a replacement sets the
run's `superseded_by`. If a batch changes during delivery,
the acknowledgement re-arms the merged scope. The Repository defers
cancellation until the old start is acknowledged, so
a lost start reply cannot send cancellation to an uninitialized ActionRun.
The captured plan records the condition, inputs, dependency ranges and
matrix legs for every job and nested call. Admission and ActionRun use the
same scheduler. ActionRun commits a replacement, dependent skips, ready
cleanup jobs and matrix refill in one transaction. A completed group of
skipped and cancelled legs contributes one result. A partial group waits.
Re-evaluation reads the saved plan and job rows without reopening Git.
The reply identifies the attempt and the queued job indexes. Only the
current delivery can reconcile those indexes with Repository reservations.
The ledger rotates waiting attempts after each grant. With an enrolled
executor, permits go only to runs that its approval covers, up to the
signed `memory-4` slot limit. Without one, up to two planning permits
show which jobs would run next. When all slots are occupied, the next job
waits until retirement releases capacity. Building ahead in the merge
queue does not add sandbox slots. A reservation arms the same
Repository alarm for delivery of the attempt's complete permit set.
ActionRun checks the immutable run, queued job indexes and deadline before
saving the set. Repeating a grant leaves the revision unchanged. A stale
grant cannot shrink that set or restore a cancelled leg. Acknowledgement
clears only the matching retry and job set. Cancellation preempts grant
delivery, then reissues any surviving grants after acknowledgement.
Group displacement and writer cancellation retain existing reservations
until ActionRun confirms removal or delivers a terminal receipt. The ledger
counts the union of queued reservations and executor claims. The private
executor command binds an acknowledged job to the frozen run, executor and
manifest before open. A second request reconciles the same name. Release
requires proof that a revoked claim never started, a permanent open
refusal before provider submission or a later Deleted record for the same
catalog generation. A terminal receipt retries while any claim remains.

A typed Cellar `Capacity` refusal during open keeps the charge and the original
60-second lease. The next alarm rechecks Repository authority, records
consumption of the refusal and checks the local permit after the write
is durable. Only an unchanged first-generation reservation can retry
the start. Each retry needs a fresh refusal. If the reply is lost, the
parent can only inspect an existing reservation. Waiting for capacity
does not renew the lease or increase idle fleet sampling.

On a partial cancellation ActionRun schedules
retirement for the cancelled grants. On timeout or terminal delivery it
checks every active claim for that attempt. Only the original parent can
read its Cellar catalog, stop that generation or recover its exact
tombstone. For a ready child the parent first requests managed cancellation
of execution `job` with the assignment's manifest digest. This fences a
late submit. Even a lost cancel reply proceeds to destroy. Once a claim
binds a child, only a matching Deleted checkpoint releases capacity.
A missing record, changed generation or unconfirmed destroy retains the
charge and the alarm retry.
The parent records entry into the open operation before calling Cellar.
An assignment binds only the first generation under `SANDBOXES`. After
a lost start reply, a live lease lets the alarm inspect the original
reservation. Recovery requires Cellar to report a ready child and a
running provider. The alarm records that allocation and checks authority
again before submission. It never starts a replacement to resolve a
reservation. Cleanup can bind the same generation after revocation.

An open intent can survive a crash before Cellar reserves a child.
ActionRun rechecks the job permit after persisting the intent. Each
activation serializes this last check and open against partial cleanup.
After durable revocation, a cancelled job cannot regain a permit. If
the open is still in flight, cleanup retries. Otherwise the parent can
release an unbound claim when the matching name is absent. This relies
on Cellar fencing retired activations and persisting the reservation
before any provider request. Sibling jobs retain catalog access.

A run ends as `cancelled` as soon as no host can continue it. That
happens when its approval is [replaced or removed](#change-approvals), or
when the repository has a newer owner. The ActionRun alarm ends a run that holds a permit. The
Repository ends the others when their lease expires or when they would
get the next free slot.

When the whole run has ended and the matching name is absent, ActionRun
closes its catalog permanently. It waits for Cellar to confirm that
every child has retired, then checks the name again. A failed checkpoint
or concurrent reservation keeps the claim pending.

A run that opens no claim within an hour ends as `timed_out`. After its
first claim only the run deadline counts, six hours after admission.
Neither outlives the signed approval, and a later renewal does not move them.
Opening a claim starts a 60-second lease capped by the job timeout and
the run deadline. The trusted assignment contains a hex Ed25519
public key. Each heartbeat or completion signs the domain, bound permit
including the exact ready allocation, sequence, absolute expiry in Unix
milliseconds and optional result. A renewal cannot outlive the signed
expiry, the 60-second window or the original deadlines.
Sequence numbers start at one and advance by one. A stale sequence,
changed assignment, expired lease or cancelled job cannot renew it.
The driver renews a running job in the last 30 seconds of each lease.
Cancellation removes its lease and alarm entry immediately. The host
watchdog still stops an unresponsive sandbox at the last signed deadline.
One ordered deadline key per leased job shares the Repository alarm.
Expiry queues cancellation and retirement while keeping the executor charge.
The durable job result is limited to 2 KiB.
Only a trusted executor may supply non-secret output data and workspace
digests. They stay in private Cell storage. Run detail exposes job states only.

The private ActionRun step read requires the exact attempt and a held
grant of a run that has not expired. It evaluates a zero-based step against
the frozen plan, prior job results and up to 32 KiB of caller observations.
A skipped step returns null. This read changes no state and grants no
execution authority. The executor must check the Repository lease before
dispatch, including while revocation is in transit to ActionRun.

### Private Actions runners

**Qualification only.** On Cellar 0.2.4, losing a running peer left
the API holding a sandbox in `deleting`. The [0.3.0 runner restart trial](../docs/architecture/crab-actions-runner.md#private-peer-interruption-and-recovery)
recovered on two VMs sharing one physical host. Keep the claim until
the original deletion is proven. Before deploying separate roles,
qualify cancellation, cold replay, peer interruption and runner loss on [independent API and runner VMs](../docs/architecture/crab-actions-runner.md#independent-api-and-runner-vms)
with `--api-host` and a pinned private SSH alias.

Use only trusted fleet members. The runner is a privileged Cellar peer
with access to repository data and the executor signing key. Jobs run
inside its sandbox. Keep the peer listener private and require mTLS.
Keep the engine socket off the remote API host and out of every job.

| Command | `cells.actions_executor.placement` | Listeners and execution |
| --- | --- | --- |
| `serve` | `"remote"` | Public application and private management. Routes through Cellar without local sandbox capacity. |
| `runner` | `"local"` | Private management and peer traffic only. Provides one or two sandbox slots. |
| `serve` | `"local"` | Combined server and executor. Requires a qualified engine. |

1. Complete [enrollment](#actions-executor-enrollment) on both peers.
   Use the same storage root, signed documents and executor identity.
   Give each peer its own `cells.data_dir`, `management_listen` and
   `cells.peer_advertise`. Install images only on local executors.
2. Set `placement = "remote"` inside the API's `[cells.actions_executor]`
   table. Set `placement = "local"` on the runner. Local is the default.
   The runner reads the standard server config but leaves `listen`
   unbound. Omit S3, S3 gateway and Hugging Face listener settings.
3. Start `crab-server --config runner.toml runner` on the executor.
   Run `crab-server --config runner.toml healthcheck` there to check
   readiness. Add `--liveness` to check the native runtime separately.
   Readiness alone cannot prove that capacity is available.
4. Start `crab-server --config api.toml serve` on the API host.
   Submit an approved workflow. Verify the expected job logs and
   terminal result, then check that `executor_jobs` is empty. Check
   [capacity](docs/limits.md#resource-and-lifecycle-limits) on each peer.

### Actions executor enrollment

Omit `cells.actions_executor` to disable execution. The first profile is
for operator-reviewed, non-secret jobs on dedicated Linux hosts. Each
workflow needs a signed approval of its own. A server reads up to 256
approvals from one directory and [follows its changes](#change-approvals)
while it runs. Events can start up to 16 workflows of a repository.

Build every participating server and runner from the same trusted
revision. After [building the UI](README.md#from-source), run from a
clean release checkout. Use a base configuration without enrollment to
inspect the binary before adding the executor settings.

```sh
GIT_SHA="$(git rev-parse HEAD)" cargo build -p crab-server --release --locked
./target/release/crab-server --config /path/to/server.toml cells runtime
```

Compare `build.source_revision` with the full commit in the trusted
release record. Docker builds must supply the same `GIT_SHA` build
argument. The embedded revision is a build input. Verify binary or
image provenance independently before installation.

A peer providing capacity needs a local Docker socket, runsc with a
[size for the disk of a job](#disk-space-for-jobs), a pinned unprivileged
runner image and the Cellar fence image. To give jobs more tools, use
[an own runner image](#tools-for-jobs).
Before enabling the executor, [verify both OCI archives and the action
inventory](../docs/architecture/crab-actions-runner.md#offline-release-catalog-verification)
with the independent Ed25519 release key. Use `--install-socket /var/run/docker.sock`
on a drained host to import the selected images and check their Docker IDs.
Hosts without a source checkout can use the
[standalone offline installer](../docs/architecture/crab-actions-runner.md#standalone-offline-installation).
Keep the verified receipt. The runner image must provide `/usr/bin/env`,
`/usr/bin/prlimit`, `/bin/bash`, `/bin/sh`, `/bin/sleep`,
`/probe/runtime/bin/node` and a writable `/tmp/job`. Its user must be
`65534:65534`, because jobs run as that user. Do not set an entrypoint. Crab
runs `/bin/sleep` to keep the sandbox for the longest job, and an entrypoint
would replace it. Checkout needs `/usr/bin/git`. For Node jobs install
the pinned setup-node distribution and Node 22.24.0 cache as in
[`install_inputs.sh`](tests/actions/install_inputs.sh) under `/probe`.
Use identical approvals, credentials, architecture
and image IDs on every participating peer. Drain claims before removing the
profile. Never give a job the Docker socket or host keys.

1. [Preview the manual workflow](docs/checks.md#preview-a-push-or-pull-request)
   on the default branch. Review the exact YAML, local calls, commit,
   inputs and jobs. Check in `unset` which secrets and variables the workflow
   expects, because they are empty in a run. Record `repository`,
   `owner_epoch`, `commit` and `plan_digest`. Preview does not reserve a run
   or publish Git roots.
   For a nondefault branch, submit through the
   [manual API](docs/checks.md#queue-a-manual-run-for-planning)
   with execution disabled, record the corresponding run fields and
   cancel the planning run.
2. For each workflow the deployment authority signs the exact bytes of one
   UTF-8 JSON object with Ed25519. Use only these fields.

   | Field | Required value |
   | --- | --- |
   | `profile` | `crab-steps-v8` |
   | `slots` | Optional integer, 1 or 2. Defaults to 1. Match [the configured capacity](#concurrent-jobs) on every peer. |
   | `catalog_sha256` | Lowercase SHA-256 of the exact signed catalog bytes |
   | `log_lines` | Optional list of up to 16 public, nonempty lines of at most 128 UTF-8 bytes each, without control characters. Logs redact all others. Defaults to empty. |
   | `log_text` | Optional boolean. `true` shows [all output](docs/checks.md#execution-logs) to everyone who can write to the repository. Cannot be combined with `log_lines`. Defaults to `false`. |
   | `network` | Optional list of up to 16 [servers that the jobs can reach](#network-access-for-jobs). Defaults to none. |
   | `actions` | Optional list of up to 16 private repositories whose [actions the jobs can use](#actions-of-private-repositories). Defaults to none. |
   | `runner_labels` | Optional list of up to 16 further [runner labels](#runner-labels). Defaults to none. |
   | `repository`, `owner_epoch` | Repository UUID and integer ownership epoch |
   | `plan_digest` | Reviewed 64-digit plan digest. For a trusted branch also [`any`](#approve-every-version-of-a-workflow). |
   | `commit` or `trusted_branch` | Exactly one source scope. Use the reviewed 40-digit lowercase Git ID for a single commit. |
   | `executor` | Lowercase hex Ed25519 public key for the runner, distinct from the issuer |
   | `image` | Immutable Docker ID of the runner image, `sha256:` plus 64 hex digits. The image that the server uses: the one of the catalog or [an own image](#tools-for-jobs). |
   | `fence_image` | Immutable Docker ID of the fence image in the catalog |
   | `expires_ms` | Absolute expiry in Unix milliseconds, no later than the catalog expiry |

   To authorize successive commits on a trusted branch, replace the
   `commit` field with an explicit scope such as
   `"trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml"}`.
   This trusts **all code pushed to that branch**, including changes to
   scripts and dependencies that the workflow runs. Use only with trusted
   writers. The grant follows the exact ref name even after branch
   recreation. It never grants a required check. The branch reference
   accepts no globs or tags. The signed plan still binds workflow contents, local calls,
   inputs, ref, event, matrix and action pins.

   For automatic execution, preview the push event instead with
   `{"event":"push","branch":"main"}`. Review the default branch
   at the returned commit. Sign its matching digest with
   `"trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","on_push":true}`.
   Only use this for a workflow present on the default branch. It selects
   one workflow and one branch. It cannot approve manual submissions, which
   need a second approval of the same workflow.
   Merging a pull request into that branch also starts the workflow, even
   if the commits come from a fork. A repository from before native Actions
   starts no automatic runs until you
   [prepare its state](docs/checks.md#queue-a-manual-run-for-planning).
   Omitting all automatic triggers leaves the branch policy manual. For a workflow
   with `paths` or `paths-ignore`, include a matching `changed_paths`
   list in the preview. Automatic runs derive the actual paths from Git.
   See
   [trusted branch pushes](docs/checks.md#trusted-branch-pushes).

   For [tag pushes](docs/checks.md#pushed-tags), sign a separate approval.
   **Every writer of a matching tag can select commits outside the branch.**
   Preview `{"event":"tag","tag":"v1.0.0"}`, review the source and sign
   its `plan_digest` with
   `"trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","tags":["v*"]}`.
   Keep the trusted branch for workflow identity. Use up to 16 positive
   patterns against short tag names. Each exact digest covers only the
   previewed tag name. Leave out branch, PR and schedule triggers.

   To test newly opened same-repository pull requests, preview
   `{"event":"pull_request","base":"main","activity":"opened"}`
   and sign its digest with
   `"trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","on_pull_request":true}`.
   Include matching paths in the preview when required.
   **This allows arbitrary code from every same-repository PR head.**
   Enable only where all branch writers are trusted to execute code.
   The selected workflow and called workflows must match the default
   branch. See [pull request openings](docs/checks.md#pull-request-openings).

   For a workflow with both `push` and `pull_request`, preview each
   event on the same branch and review both plans. Keep the PR digest
   in `plan_digest`. Set both `on_push` and `on_pull_request` to `true`
   and put the push digest in `trusted_branch.push_plan_digest`.
   This extra field is required only for the combined approval and is
   rejected for single-event approvals. All event digests must differ.
   A push-only approval keeps its push digest in `plan_digest`.

   To include updates, prepare the repository through the
   [Actions state endpoint](docs/checks.md#queue-a-manual-run-for-planning),
   then add `"include_updates":true` inside `trusted_branch` and sign the
   new document. This requires `on_pull_request`. It covers reopening,
   head changes and fresh comparisons against a changed default branch.
   Confirm the workflow's `types` filter allows the desired activities.
   Each default branch push and each new approval can request a new sandbox
   for every open, matching same-repository PR. Budget capacity before
   opting in.

   For a required workflow that also declares `merge_group`, use the
   **Merge queue preview** or submit `{"event":"merge_group","base":"main"}`
   to the same plan endpoint. Verify the jobs and sign the matching
   digest as `trusted_branch.merge_group_plan_digest`. Keep the PR digest
   in `plan_digest`. Queue enrollment requires both `on_pull_request` and
   `include_updates`. The executor checks the event-specific digest at
   admission and renewal. A PR-only approval cannot launch a candidate.
   See [queue checks](docs/checks.md#test-a-merge-queue-candidate-with-crab-actions).

   To [schedule a workflow](docs/checks.md#scheduled-runs), preview
   `{"event":"schedule"}` on the trusted branch. Review the commit and
   jobs. Copy the desired UTC lines from `times` into the signed scope,
   for example
   `"trusted_branch":{"reference":"refs/heads/main","path":".github/workflows/ci.yml","schedule":["30 5 * * 1-5"]}`.
   The file must also exist on the default branch. Sign the digest in
   `plan_digest` for a schedule alone. When the same approval includes a
   push or pull request, keep its existing digests and add the schedule
   digest as `trusted_branch.schedule_plan_digest`. Each workflow can have
   up to 16 distinct lines across its approvals. A renewal preserves a
   pending time on the same branch. Remove the line to stop future runs.

   Sign one document per workflow to run several. The automatic ones of a
   repository must name its current `owner_epoch` and the same branch. An event
   starts one run for each approved workflow that it matches. The runs share
   the executor slots and the repository queue.

3. Put each document into one directory as `NAME.json` and its detached
   64-byte signature beside it as `NAME.sig`. In `[cells.actions_executor]`
   name this directory and the trusted issuer's 64-digit hex public key.

   ```toml
   approvals = "/etc/crab/approvals"
   issuer = "..."
   ```

   Set `signing_key` to the private executor key path (PKCS#8 DER).
   Set `catalog` and `catalog_signature`
   to the release JSON and raw 64-byte signature paths. Pin `release_key`
   to the independent 64-digit hex public key and `server_source` to the
   deployed build's 40-digit lowercase Git commit from trusted build records.
   Keep the release and issuer private keys offline. Startup checks the
   catalog, its signature and that the three keys differ. A document that the
   server cannot use approves nothing, and the server log names the reason.
   Both placements reject an unknown or mismatched build revision
   before opening storage. Local executors also check Docker image IDs,
   OS and architecture. If the revisions differ, drain the deployment
   and install the matching binary, catalog and approvals together.
4. Push a new commit to the approved branch or, for manual execution,
   submit with a new submission ID. Check `run.enrollment` for the name of
   its approval and `executor_jobs` for active claims. The name is a SHA-256
   of all fields except `expires_ms`. Approval
   applies to every matching submission until expiry. A changed plan or
   ownership epoch requires fresh review. Commit-scoped approvals also
   require a new signature for each new commit. Replaying a submission
   keeps the original captured commit and approval decision.

The ActionRun alarm advances both granted jobs concurrently. It alternates
that work with pending retirements, saving the next turn before executor
I/O. A failed open leaves the sibling in progress. Partial retirement
excludes an in-flight open for the same job. A confirmed reservation can
proceed to open and submission in the same alarm. Each launch rechecks
the Repository grant, owner, signed policy, allocation and lease after
open and before submission.
The `crab-steps-v8` profile runs up to 48 steps in one workspace. It allows
jobs of up to 150 minutes on a [memory-4 sandbox](#concurrent-jobs).
Drain the previous fleet, provision fresh development Cells, preview the
workflow again and sign new approvals. The server refuses v7 signatures.

#### Change approvals

A server looks at its approvals every five seconds. It uses a change once two
looks in a row agree, without a restart. Make the same change on every peer.

| Change | Effect |
| --- | --- |
| A new approval | Its runs can start. Crab runs the last push that no approval covered. If the new one includes pull request updates, it also tests the open pull requests again. |
| The same document with another `expires_ms` | Unfinished runs and results stay valid. |
| Any other change of a document, or its removal | Unfinished runs of the old approval end as `cancelled` and lose their sandboxes. The runs of other approvals stay. |

To change a workflow without a gap:

1. Push the new version to another branch and
   [preview it there](docs/checks.md#preview-a-push-or-pull-request) for the
   events of the trusted branch.
2. Sign an approval for these plans and add it beside the current one. Both can
   name the same workflow.
3. Merge the change. Its push already runs under the new approval.
4. Remove the old approval.

A push without an approval of its plan starts no run. Crab
[lists it](docs/checks.md#find-out-why-no-run-started) as `unapproved` and runs
it once an approval covers it, if its commit is still the tip of the branch.
A push that replaced commits of the branch needs another push instead.

A push starts nothing and is not listed if no current approval names its
workflow file. The server log warns about an approval that has expired when the
server reads it.

A Kubernetes ConfigMap can hold the directory. Mount it without `subPath`,
because Kubernetes does not update such a mount.

#### Approve every version of a workflow

A plan digest covers one version of a workflow, so each edit of the file needs a
new signature. For a workflow that changes often, a trusted branch can approve
all versions of one file instead. Use `any` in place of a digest:

| Field | Approves with `any` |
| --- | --- |
| `plan_digest` | The only event, or pull requests if enabled, otherwise pushes |
| `trusted_branch.push_plan_digest` | Its pushes, if it also covers pull requests |
| `trusted_branch.merge_group_plan_digest` | Its merge queue candidates |
| `trusted_branch.schedule_plan_digest` | Its schedule, if the approval also covers pushes or pull requests |

**Whoever can change this file on the trusted branch then decides which jobs run
and which steps they have.** A manual run can also use any inputs. The approval
still fixes the file, the branch, the events, the servers that jobs can reach,
the runner image and its labels, and the visible log text. A pull request still
runs the version of its base branch, not its own.

#### Tools for jobs

The [AMD64 staging image](../RELEASING.md#crab-actions-staging-media)
includes Rust, C/C++, Node, Python, Git, Chromium and dependencies for Crab CI.
Each sandbox starts with its own writable view of the image's Cargo and npm
stores. Rebuild and reapprove the image when those inputs change.

The Debian smoke image has Git and Node. To add a compiler to it:

```dockerfile
ARG RUNNER
FROM ${RUNNER}
USER 0
RUN apt-get update && apt-get install --yes --no-install-recommends build-essential
USER 65534:65534
```

1. Build it on a host that has the released image. `RUNNER` is the `image` of the
   verified receipt.

   ```sh
   docker build --provenance=false --build-arg RUNNER=sha256:... --tag crab-runner-tools .
   docker image inspect --format '{{.Id}}' crab-runner-tools
   ```

2. Copy it to each peer with sandboxes, for example with `docker save` and
   `docker load`, and check that the ID is the same there.
3. Set `image` in `[cells.actions_executor]` to this ID on every peer. Name it
   in every approval, sign them again and restart the peers.

Jobs cannot install packages, so install every tool while you build the image.
Steps start with the variables that its `ENV` instructions set, for example a
longer `PATH`. Only `HOME` and `TMPDIR` belong to the job.
**Crab trusts this image.** Its Node runtime reports the results of the steps, so
a changed one could report a failed job as successful. Keep `/probe` as released.
A server with sandboxes does not start if the image sets an entrypoint or another
user. Rebuild the image for each release.

#### Runner labels

A server has one runner image. Both `ubuntu-latest` and `ubuntu-24.04` select
that image. Only the AMD64 CI candidate here uses Ubuntu 24.04. To run jobs
with other labels, name up to 16 labels in the workflow approval:

```json
"runner_labels": ["ubuntu-22.04", "self-hosted"]
```

The preview of a plan lists the labels that it needs as `runner_labels`. The
image, processors, memory and disk of a job stay the same, so first check that
its commands work there. Crab refuses labels for Windows and macOS.

#### Network access for jobs

A sandbox has no network. To let the jobs of a workflow download their
dependencies, name each server in the approval of the workflow.

```json
"network": [
  {"host": "registry.npmjs.org"},
  {"host": "npm.example.com", "port": 8443, "address": "10.1.2.3"}
]
```

| Field | Value |
| --- | --- |
| `host` | Full host name in lowercase, without wildcards. GitHub's hosts are refused. |
| `port` | Defaults to 443. The server must use TLS. |
| `address` | IP address of a private server. Without it, `host` must resolve to a public address. |

Jobs use an HTTPS proxy in their sandbox. It passes each request to
`crab-server`, which opens the connection from the Docker host. The firewall
and resolver of that host apply. Crab compares the host, the port and the
server name in the TLS handshake with the approval. It cannot see what a
connection carries, so every approved server can receive whatever the job can
read. Approve a mirror only if it does not fetch from GitHub on demand.

The server log names the first 16 refused or failed connections of each job.

#### Actions of private repositories

Jobs can use [actions of other repositories](docs/checks.md#actions-of-other-repositories)
on this server. To let the jobs of a workflow use those of private ones, name up
to 16 repository IDs in the approval of the workflow:

```json
"actions": ["0199a7c4-5d2e-7c31-9b0a-6f1d2e3c4b5a"]
```

The preview of a plan lists the actions that it uses, with these IDs, as
`shared_actions`. It shows a private repository only to people who can read it.

**The jobs can then copy these repositories into artifacts and logs for everyone
who can read the repository of the workflow.**

A plan digest covers the exact commit of each action. With `any`, whoever can
move the tag or branch behind an action also decides what the jobs run.

#### Disk space for jobs

The disk of a job holds its checkout, dependencies, build output and temporary
files. Its size is part of the `runsc` registration on each peer that provides
capacity. Register at least 64 GiB per job on a dedicated host.

```sh
sudo runsc install -- --overlay2=root:self,size=68719476736
sudo systemctl reload docker
docker info --format '{{json .Runtimes.runsc.Args}}'
```

Expect exactly one root overlay argument. Startup and each new sandbox
require free bytes at Docker's data root for the registered quota times all
local slots. Keep Docker and its containerd snapshot store on the same
filesystem. Provision extra space for active writes, images and server data.
The free-space check cannot reserve blocks against other writers.

#### Concurrent jobs

One slot is the default. To allow two independent jobs to overlap,
drain the deployment, include `"slots":2` in every approval before signing
and set `slots = 2` in `[cells.actions_executor]` on every peer.
A server ignores an approval with another number. Each slot reserves one
`memory-4` sandbox.

| Slots | Docker CPUs | Reserved memory | Minimum effective memory | Minimum resident Cells |
| --- | --- | --- | --- | --- |
| 1 | 4 | 20 GiB | 26,880 MiB | 25 |
| 2 | 8 | 40 GiB | 52,480 MiB | 27 |

All repositories of a server share its slots. A job that finds none free
waits, and its time limit starts only when it gets one. The next free slot
goes to the job that has waited longest. A run still ends if it cannot start
within an hour.

With remote placement, each API peer runs at most `slots` jobs at a time and
knows only its own. If two API peers share one runner, a job can fail because
the runner has no capacity.

A run and its job each take one resident Cell and keep it until the job
ends. Repositories that receive a push keep up to a quarter of all Cells
until it is complete. At the minimum only a few remain for other work, so the
server loads those Cells again and again. Give a server with several active
repositories more memory. With 28 GiB and one slot the memory budget allows 96 Cells.

Run `cells capacity --json` and check `admission.actions_slots`, the CPU,
memory and overlay reservations in `admission.actions` and
`admission.max_active_cells` after descriptor limits. Remote API peers
reserve zero local slots. The Docker host and local server must each
leave 1 GiB below Cellar's 80% memory watermark after reservations.
Provision extra headroom for the host, daemon and load.
Startup and each sandbox start check Docker's CPU count, memory, the registered
`runsc` overlay and both signed image IDs and platforms. These three
local Docker reads run concurrently with a three-second timeout each.
If a host loses capacity after enrollment, restore its registration or
verified images. A pre-start refusal can retry on the original lease.
It cannot block cancellation or destruction. A failure after provider
submission still requires reconciliation. The executor never retries
an ambiguous create.

The job command sets both guest process limits to 400 with
`prlimit --nproc=400:400` before launching the collector. The unprivileged
job and its steps inherit the limit. A missing or failing `prlimit`
prevents workflow code from starting. Keep the 1,024-task host cgroup
limit. It also charges gVisor threads and helper processes. See the
[PID pressure trials](../docs/architecture/crab-actions-runner.md#guest-and-host-process-limits).

Cellar reserves one encrypted output spool per configured host slot.
Each holds at most 8 MiB of ciphertext and 4,096 frames. An exited
container can release compute while its unread output still occupies
a slot. Retire the child and release all readers to return that slot.

Only an explicit Cellar capacity refusal before execution submission
allows another launch attempt. The ActionRun keeps the original staged
command and expiry, then rechecks Repository authority on the next
dispatch alarm. It consumes the retry permission durably before calling
Cellar. An uncertain reply leaves the job in observation and cleanup.
The retry does not repeat checkout, transfer artifacts or renew the lease.

The standalone `basic` pressure probe has its own smaller limits.
This profile still needs disk and PID qualification.

#### Step execution

The parent evaluates each step with the latest
observations and rechecks the grant before releasing the next instruction.
The shell receives a clean environment plus evaluated workflow values.
If an expression in `env`, `if`, `run` or `with` fails, only that step
fails, with the reason in its log.
A skipped named step records a skipped outcome. A later successful cleanup
cannot reverse an earlier failure. The collector and commands share
the sandbox filesystem and user. Treat every step as trusted, including
code it loads from the checkout. Observations are unsuitable as proof
against an adversarial workflow.

An alarm drives the jobs of a run every three seconds. Each alarm costs
requests to object storage, so its turn goes on while a job moves: it reads
output, records pages and releases the next step without another alarm. After
progress it looks again within 100 ms, then after twice that time and so on,
until the next alarm takes over. A short step is therefore recorded soon after
it ends, and a long one costs one look every three seconds.

- A leading `actions/checkout` with contents read permission installs
  the approved commit. The server that runs the sandbox builds a pack from
  the retained commit and its tree and writes it to the disk of the job. Git
  verifies each object there. `fetch-depth` adds history, and `0` also adds
  all branches and tags. Full checkout includes the previous branch tip,
  PR base or queue prefix from the event, even after a ref moves. An
  unavailable comparison, shallow boundary or missing reachable object
  fails checkout. Private ref names and credentials stay outside the job.
  A commit can have 100,000 files and folders, 64 MiB per file and a 256 MiB
  pack. A longer history can have 400,000 objects. Symbolic links stay links
  and submodules are left out. Checkout leaves LFS and Xet pointers intact.
- `actions/setup-node` with `node-version: 22` runs the installed
  JavaScript action offline. The next shell uses its selected Node binary.
- The two [native artifact actions](docs/checks.md#workflow-artifacts)
  use the parent for repository storage. The sandbox receives only bounded
  chunks and step outputs. Sign the updated plan digest before enabling
  these actions. Only upload files suitable for all repository readers.
- Use `with.path` to put the leading checkout under the workspace.
  Later checkouts remain unsupported. Nested directories count toward
  the workspace depth and entry limits.
- Each shell starts in the workspace or its resolved `working-directory`.
  The collector checks the directory before launch and the child inherits
  it. A missing directory fails the step. Paths, precedence and shell
  options are in the [workflow guide](docs/checks.md#run-directories).

Cellar 0.3.0 limits `container.exec_output` to 64 KiB. Uploads use
64 KiB reads. Restores send up to 128 KiB per command through bounded
arguments. The parent assembles and verifies a complete stored ZIP under
transfer admission. Budget 16 MiB of file data plus up to 128 KiB of ZIP
overhead per archive, with additional memory for copies during assembly.
The collector visits at most 2,048 paths and selects up to 1,024 files.
Its JSON inventory must fit in 64 KiB. The parent selects names under one root before requesting hashes
and file bytes. Selected names total at most 16 KiB. A nonempty selection
requires two sandbox calls for inventory and hashes, then one per 64 KiB
of content. Files in the job temporary directory live separately from
step instructions, lease messages and staged chunks.
The object-store fixture measured one PUT and one verification GET per
new ZIP, one GET per restore or browser download, and one DELETE per
collection attempt. No LIST or per-file object request is needed. Retries,
billing and Cell metadata add separate work.

The ActionRun persists the reservation before writing the ZIP and seals
it before exposing it. After retirement its alarm collects unfinished
uploads and expired ZIPs, independently of log expiry. Failed deletion
or a lost reply leaves the key for retry. Ownership changes block cleanup
until the original ownership record can be reconciled.

Opening, checkout and collection count toward the 60-second lease.
The parent asks for the commit until its host has written it. During other
transfers it rechecks authority before every eight chunks, and always before
launch. With at most 30 seconds left it can renew after an answer of the
host, up to four times across retries. A commit that needs longer fails the
job with a reason. Only the fixed staging helpers run before the host guard
is armed.

After submission, renewal with at most 30 seconds left requires the
parent to observe a running, uncancelled execution. It signs the next
sequence, waits for the Repository to commit the expiry, then delivers
that signed expiry to the matching sandbox. A retry reads the committed
sequence and resends any unconfirmed expiry. Renewal cannot extend the
original job, run or approval deadlines. A missing submit reply
alone cannot authorize renewal.

The collector checks its local deadline every 200 ms during a command.
It uses the later of wall time and startup wall time plus monotonic elapsed
time. A valid renewal must arrive before the five-second collection margin.
Expiry or invalid evidence stops every process of the job and prevents a
success report.

Each command leads its own session, so the collector can also find a
background process that changed its group. A step that reaches its own time
limit loses its session and fails. Processes that a finished step leaves
behind serve the next steps and end with the job. Once the main process of
a step has exited, the collector waits up to five seconds for its output.

Before submission, the worker host independently verifies the signed
deadline, child scope, Cellar labels, running container and runner image.
It binds a monotonic timer to that full container ID. Without renewal
the host sends SIGKILL through the local engine, including when the
collector stalls or descendants change process groups. The parent asks
Cellar to persist cancellation and route it to the execution host. Once
Cellar records deletion intent, the host closes renewal and signals the
bound container before provider teardown. Retirement still requires the
matching catalog tombstone.

Each active container also has a separate local guard process. The worker
starts the same executable through `/proc/self/exe` in a new process
group with an empty environment. A private pipe carries only the full
container ID and a disarm byte. The guard must acknowledge startup before
submission. Worker death closes the pipe. The surviving guard then requests
SIGKILL for that ID and retries engine failures every three seconds.
It never deletes a container, renews a lease or changes the ledger.
If the guard exits first, the worker refuses further renewals and
requests a stop for the bound container immediately. The worker checks
the original guard identity before disarming a timer. A late process
exit cannot disarm the next lease.
Reserve one process per active allocation. Keep clocks synchronized.
Stopping the entire service control group can also stop its guards.
Simultaneous loss of both processes or the host requires external fencing.
After a worker crash, the Repository lease and normal retirement path
still decide the job outcome. No command is resubmitted.
The [process recovery trials](../docs/architecture/crab-actions-runner.md#power-loss-and-storage-isolation)
cover a reboot with intact disks and loss of the storage connection
on one host. A [separate trial](../docs/architecture/crab-actions-runner.md#restore-a-completed-run-from-object-storage)
restores completed jobs, log pages and artifact downloads into an empty
Cellar directory. [Replacement after disk loss](../docs/architecture/crab-actions-runner.md#replacement-after-disk-loss)
requires external fencing. The probe can preserve the peer address or
change it with `--new-peer` while retaining the same signed executor
approval. Automatic takeover remains unqualified.

[Job logs](docs/checks.md#execution-logs) stream one page when either
pipe reaches 256 complete lines or both hold about 31 KiB of text. The
final page includes both remaining streams. A job stores up to 64 pages.
In a longer step the final page keeps approved lines and the newest
others, and says how many it left out. Each pipe accepts 4 MiB per step.
The job shares 16 MiB across all steps and both pipes. Crossing either
limit fails the step. Managed evidence has a separate 3 MiB and
2,048 frame ceiling per job, counted before acknowledgement. Crossing it
fails collection. Earlier pages stay available as incomplete evidence.
These limits do not bound Cellar's host-wide spool.

Without `log_text` the collector sends only byte counts, times and indexes
into the approved lines. Other lines become `[redacted]`. The observed
line order and counts remain visible. With `log_text` it sends the text
and hides only the values that a step names with `add-mask`. Keep secrets
out of the job in both cases, including approved literals.

Use fresh development Cells for the object-backed log format. The
ActionRun manifest references immutable pages under `actions/logs/v1/`
in repository storage. Back up and restore both roots together. A
missing page causes a read error. The log deadline is independent of
source and artifact retention. Leave deletion to the ActionRun alarm,
which also releases storage charges. See the
[request budget](../docs/architecture/crab-actions-runner.md#execution-logs)
for storage operations and limits.

Use [step command files](docs/checks.md#step-command-files) only for
non-secret data. Each file accepts at most 16 KiB of UTF-8. A malformed
entry, a symbolic link or an attempt to update `GITHUB_*`, `RUNNER_*` or
`NODE_OPTIONS` through `GITHUB_ENV` fails the step and discards what it
tried to pass on. Search paths stay in the sandbox and expire with the job.

The [native artifact pin](src/actions/plan/catalog.rs) includes the
collector source. Before changing it, drain affected jobs and retain
the original deployment for reruns that still need that pin. A new
deployment rejects reruns if the saved implementation digest differs.

The collector reads workspace files only if the next step or the job
outputs use `hashFiles`. Each literal pattern gives it a start directory and
a path ending. A computed pattern needs every file. A linked file counts as
its target's content. The walk skips Git metadata and linked directories.

| Evidence | Limit |
| --- | --- |
| One inventory | 262,144 visited entries, 160 matching files, 52 MiB of content |
| One observation | 32 KiB |
| Step outcomes, outputs, environment and runner data of a job | 16 KiB |
| Job outputs | 2 KiB |

Without complete evidence only the `hashFiles` call fails. Job outputs are
evaluated when the job ends, and its file digests are then discarded.
The server checkpoints each managed frame before acknowledgement
and signs the result only after observing termination and a drained cursor.
Invalid or missing evidence cannot report success. Lease loss triggers cleanup.

### Actions source cleanup

The private source cleanup command fences one finished manual run after
its retention deadline. It keeps the original admission and a permanent
deletion receipt. Retry a deleting run by its original ID to reconcile
the Capsule plan.

Terminal delivery writes an ordered expiry key in the Repository. The
shared alarm compares that deadline with pending Actions deliveries,
issue transfers, SQL and Agent work.
It rearms one due cleanup for an hour later before sending its run key
to the server's bounded channel. A single worker starts after repository
verification, rechecks the current owner and runs the same publication
as the private route. A full channel or lost delivery leaves the durable
retry in place. Confirmation removes the current wake in the same
transaction as the tombstone. There is no periodic repository scan.
A run without a job to start never takes a concurrency group. It ends as
`skipped`, or as `invalid_workflow` if its own values break an expression.
The first committed terminal state survives retries.
The run retries its receipt until the Repository releases its queue charge.
Only the current owner can clear the group. No execution class is registered.

Prepare existing repositories through the private
[`actions-state` route](docs/checks.md#queue-a-manual-run-for-planning).
Deploy the class and namespace together on all peers before dispatch.
Use fresh development Cells for this revision. The unreleased Repository
ledger and run entries now include capacity state. Frozen plans include
ready matrix ranges and their digest changes with that representation.

### Crab Agent qualification matrix

Crab Agent is an opt-in development pilot. Omit `agent_profiles` to
disable new use. Keep the signed sandbox executor separate from CI.

| Operation | Local evidence | Remaining release gate |
| --- | --- | --- |
| [Ask](docs/repository-apis.md#run-a-private-ask-conversation) | macOS and Linux ARM64 with Node 24, one [live synthetic DeepSeek conversation](../packages/agent-worker/README.md#verify-a-server-conversation-in-chromium) on macOS | Approved live task corpus, retention and rates |
| [Develop from an Ask answer](docs/repository-apis.md#develop-from-an-ask-answer) | macOS ARM64 with Pi and a loopback provider, one archived answer, separate admission, deletion and draft recovery in Chromium | Live provider and cross-host recovery |
| [Edit and publish](docs/repository-apis.md#review-private-text-changes) | Git and PR receipt checks after lost replies on macOS ARM64, independent required Actions runs on Linux ARM64 | Representative changes on signed release media |
| [Implement an issue](#verify-a-rust-and-react-fix) | Rust and React form with [live DeepSeek recovery and streamed Markdown](../docs/architecture/crab-agent.md#streaming-answers-and-checkpoints), cold recovery and independent checks. [Complete Crab tree](#repair-a-committed-crab-checkout) with embedded Chromium and lost branch and draft replies | Signed offline repair build and live Develop on a representative repository |
| [Ask about changes](docs/repository-apis.md#attach-a-source) | [Chromium and Pi](../docs/architecture/crab-agent.md#phase-4--pr-feedback-failed-checks-and-ui-previews), 98 changed paths and 2,400 unchanged files, base movement during preview rejected | Representative production repositories and fleet load |
| [Investigate failure](../docs/architecture/crab-agent.md#phase-4--pr-feedback-failed-checks-and-ui-previews) | Rendered page, wrong merge rejected, separate repair and recheck. Chromium with fixture responses for selected lines | Selected lines through the signed Actions runner, live provider and fleet contention |
| [Run commands](#agent-command-qualification) | Linux ARM64, signed offline image, one slot, synthetic repository | Non-root installation, concurrent CI, runner host failure |
| [Check out Crab](#check-the-committed-crab-tree) | Server pack, 128 MiB refusal and 512 MiB offline checkout with Python tests on Linux ARM64 | Full Rust and UI build through signed dispatch |
| [Worker installation](#install-the-agent-worker-offline) | Signed fixtures, offline install, non-root Pi check and side-by-side restore on Debian 13 ARM64 | Approved release and coordinated server upgrade |
| [Source preview restore](#restore-a-private-source-preview) | Versioned RustFS root, cold caches, two writers, one process with object durability and three with fleet durability on macOS ARM64 | Independent failure domains |
| [Develop restore](#restore-a-waiting-develop-conversation) | Same topologies, encrypted history, saved edit, browser approval, [unconfirmed branch and draft at backup](#restore-an-unconfirmed-publication), cold replay, cleanup and a [stopped build change](#restore-develop-on-a-different-build) with a waiting session on one or three local processes | Active guest, release upgrades and independent hosts |
| [Profile change](#recover-after-a-profile-change) | One or three local peers refused old grants, reported pending work and recovered a fresh copy with the original build | Signed upgrades, active sandbox and independent hosts |
| [Process death during inference](#lose-a-model-response-during-develop) | One and three local processes killed after a saved edit, loopback provider, Chromium and a cold restore | Live provider, independent hosts and active sandbox |
| [Conversation recovery](../docs/architecture/crab-agent.md#phase-1--repository-questions-and-durable-conversations) | Local peer handoff, interrupted tool read, damaged history, clarification across restart and a lost reply | Independent hosts and partitions |
| [Browser tests](#offline-agent-browser-trial) | Signed Linux ARM64 fixture, Rust, React, Chromium and a guest-local screenshot | Representative Crab build, approved production image |
| [Interactive previews](docs/repository-apis.md#inspect-a-running-html-change) | [Saved HTML](../packages/ui/docs/previews.md#preview-agent-changes), opt-in offline Chromium, click, close and 404 on Linux ARM64 | Representative app, guest loss during viewing and fleet revocation |

**Private Agent state.** Deploy the class and binding on every peer.
New Repository Cells have an empty queue. For an existing repository,
run `crab-server cells prepare-agent-state --owner OWNER --name NAME` on
the private management network. Replace `OWNER` and `NAME` with its owner
and name. The command reads `/internal/repositories/{owner}/{name}/agent-state`
and prepares the queue only if needed. Expect `{"state":"ready"}`.
Preparation alone allows no Agent submissions. The
[Ask source preview](docs/repository-apis.md#preview-crab-agent-sources)
also requires an explicit operator profile. Enabling it sends no model
traffic and allocates no sandbox.

Before enabling [repository profile selection](docs/repository-apis.md#restrict-agent-profiles),
[drain existing sessions](#drain-the-agent-pilot) and update every peer.
The first selection moves the queue to format 2. A format 1 peer cannot
operate that queue safely. Rollback requires restoring a matching complete
backup and reconciling publication and spending. Sessions predating the
per-session profile digest lose their grants on the first selection.
The Repository retains a private receipt for each accepted selection
with the administrator, time, ownership epoch, previous revision, request
ID and allowed profile digests. Profile selection never lifts a drain.

The [Repository queue](src/cells/repository/agents.rs) holds up to four
submissions. Only a start can initialize an [AgentSession](src/cells/agents/mod.rs).
The sender records a 30-second retry before delivery and drops the temporary
input on a matching acknowledgement within ten minutes. Only then
does the slot last through the configured [conversation lifetime](docs/repository-apis.md#run-a-private-ask-conversation),
measured from the original submission. A late acknowledgement cannot
extend a slot. Ownership reports discard older pending starts. Expiry removes the
turn content and the [private journal](src/cells/agents/journal.rs), leaving
digests for replay and scope checks. Repository spend survives expiry and
cancellation. The journal fences worker attempts and saves complete decisions
and observations before Pi receives them. See the
[native tests](src/cells/agent_session_tests.rs).

Each Pi claim has a 60-second lease. The worker normally renews every
16 seconds. The session arms one check halfway through the lease so
Cellar's minute-based discovery can find a cold session before expiry.
Renewal moves the check forward. If the check fires while the lease
remains valid, it rearms for the original expiry without dispatching work.
Only an expired lease allows another worker to claim an abandoned turn.
The replacement has ten minutes from lease expiry to claim work. The
alarm and claim check the same limit. An overdue turn stops waking
workers until explicit resume. A pending provider debit without a
decision still blocks resume.
See [worker recovery metrics](deploy/operations.md#monitor-crab-agent).

The [page index](src/cells/agents/archive.rs) reserves an exact sequence
range and digest before a private object write. The [reader](src/api/agents/payload.rs)
authenticates each page against the session, actor, ownership epoch,
deadline and index entry. Keep `agents/private/v1/` under each repository
storage root in backups alongside the corresponding Cellar state. Restoring
history requires the same `auth.state_key_file` on every peer.

Deletion and expiry retain a private list of object keys in the Cell.
Cleanup waits for command retirement and removal of the Develop source ref.
An unsealed upload gets a one-minute grace period from reservation. Each
alarm attempts up to eight exact deletes and schedules a 30-second retry
before storage I/O. A missing object counts as deleted. The Repository
retains one of four slots from the first upload until the session confirms
cleanup. Revocation alone cannot release that slot. Keep the repository
storage reachable until cleanup completes, including after profile removal.

For paid organization profiles, the [Organization ledger](src/cells/organization/agent_budget.rs)
serializes the organization and actor balances across repositories. A hold
and its settlement add two Organization commands per confirmed decision,
with no idle polling. The ledger keeps one total, one counter per actor and
one small receipt per session. Preserve these records in backups. A policy
change cannot reset spend. The [concurrency test](src/cells/organization/agent_budget_tests.rs)
covers conflicting policy versions and exact settlement. A
[settlement interruption](docs/repository-apis.md#run-a-private-ask-conversation)
allows the author to resume within the attempt limit. Replay sends the
same decision number and recorded cost to each applicable ledger before
releasing the saved response to Pi.

Older peers cannot decode the new `reservation_unconfirmed` and
`settlement_unconfirmed` journal entries. Update all peers together
before admitting work. Before rolling back to a build without these
reasons, [drain the pilot](#drain-the-agent-pilot) on the current build.

The optional [text editing trial](docs/repository-apis.md#review-private-text-changes)
uses `refs/crab/merge-queue/agent-sessions/<session>/source`. This nonnumeric
child is inside an existing server-only hierarchy. Ordinary pushes cannot
create it. Decimal merge candidates remain visible. Keep all hidden refs
and publication plans in full-root backups. Agent retirement uses the
Repository alarm and maintenance queue even after profile removal. An
unconfirmed cleanup retains one of four capture slots until reconciled.

### Install the Agent worker offline

The [packager](../scripts/release/agent_worker.py) targets Linux
ARM64 and Node 24.15.0. The builder needs Git, Python 3.9 or later,
npm and the pinned Node archive. The serving host needs Python, OpenSSL 3
and `/usr/bin/bwrap` with namespace creation available to the service
account. Keep the installer and release public key independent of the
media. Never place signing keys on a serving host.

The server image build copies the embedded script and lock into its
Rust builder. The operator supplies the signed runtime separately.
Keep Agent execution disabled on hosts without the required isolation.

1. From the reviewed server source revision on the builder, populate the
   npm cache and stage the media. Set `NODE_ARCHIVE` to the verified
   `node-v24.15.0-linux-arm64.tar.xz` archive and `MEDIA` to a new directory
   outside the checkout.

   ```sh
   npm ci --prefix packages/agent-worker --ignore-scripts
   python3 -IB scripts/release/agent_worker.py prepare \
     --source "$(git rev-parse HEAD)" --node "$NODE_ARCHIVE" --output "$MEDIA"
   ```

   Preparation reads the four input blobs directly from the named Git
   commit. It ignores uncommitted changes. A missing file or a tree ID
   in place of a commit stops preparation.
2. Compare this build with the candidate and follow the
   [offline signing procedure](../RELEASING.md#crab-agent-staging-media).
   Set `MEDIA` on the destination to the signed distribution directory
   containing `worker.json`, `worker.tar` and the detached `worker.sig`.
3. On each Linux ARM64 host set `SOURCE` to the independently approved
   40-character server revision, `PUBLIC_KEY` to its trusted PEM public
   key and `WORKER` to a new path in an operator-owned directory.
   Run the trusted installer from the matching release source.

   ```sh
   python3 -IB scripts/release/agent_worker.py install \
     --source "$SOURCE" --media "$MEDIA" --key "$PUBLIC_KEY" --output "$WORKER"
   ```

4. Keep the worker and its parents under operator ownership. Mount the
   worker read-only. Run this preflight **as the non-root serving account**
   in the same service environment before enabling an execution profile.
   Use the absolute versioned path, without symlinks. The account needs
   read access to the trusted public key, installer, `worker.json` and
   `worker.sig`. The archive can remain offline.

   ```sh
   python3 -IB scripts/release/agent_worker.py check \
     --source "$SOURCE" --media "$MEDIA" --key "$PUBLIC_KEY" --worker "$WORKER"
   ```

5. Expect `"isolated_pi": "passed"` and compare the reported source, protocol
   and archive SHA-256 across peers. Use the checked `$WORKER/node` and
   `$WORKER` as `node` and `worker_directory`. The preflight reads the
   installed files once to reproduce the signed archive digest in memory,
   then runs a synthetic tool exchange in Bubblewrap. It makes no model,
   repository or storage request. Run it after installation or restore,
   outside the request path. The server does not run the installer.

A failure blocks rollout of that worker. Check service ownership, parent
permissions and namespace policy. For a digest mismatch, reinstall from
trusted media in a new directory. Keep the previous server and its matching
worker available until [drain](#drain-the-agent-pilot) completes. A passing
worker check alone cannot establish that a previous server binary may
reopen a changed Cellar root.

### Agent worker startup check

Before opening listeners, [Crab Server](src/server/mod.rs) checks each
distinct pair of `node` and `worker_directory` paths configured for
execution. The [probe](src/api/agents/worker.rs) uses the production
launcher and embedded worker, verifies a synthetic request and answer
and requires a clean exit. It reads no credential or repository data
and sends no provider request. Source-only and disabled deployments
skip the probe. At most four probes run at a time with a shared
20-second deadline.

A failed or unfinished probe excludes every execution profile using that
installation for the lifetime of this process. The server logs the count
of affected installations. An author with no available execution profile
loses the Agents tab. An explicitly configured source-only profile can
still serve bounded reads. Check the launcher, read-only mount, Node
permissions and lockfile, repeat the [signed installation check](#install-the-agent-worker-offline)
and restart the affected peers before opening admission. The server
probe does not verify release signatures or approve provider rates.

### Agent command qualification

Use a dedicated Linux node and disposable daemon. Keep commands off in
production pending runner loss, revocation and fleet qualification. The optional
`AGENT_SANDBOXES` binding targets `AgentSandbox`. A node with
`cells.agent_executor` rejects `cells.actions_executor`. Use one homogeneous
test deployment with its own assignment key. Do not share a daemon or
placement pool with CI.

The local pool reserves one compute-2 slot, two CPUs and 4 GiB of memory.
Apply the Actions runsc overlay and capacity checks. The signed runner image
must have user `65534:65534`, no entrypoint, a writable `/tmp/job` in its
root overlay, Python 3, Git, prlimit, env, sleep and standard shell tools.
Create `/tmp/job` when building the image. An empty `/tmp` can become a
separate tmpfs under runsc. The guest refuses that layout.
The guest is part of each sandbox-enabled profile digest. The model gateway
is part of every execution profile digest, including Ask. Drain affected
sessions before upgrading either component and reapprove the new digests
in repositories that restrict profiles.
Use a separate approved Cellar fence image. Include no credentials or
network helpers. The operator approves the contents of both local image IDs.

The release authority signs the complete UTF-8 JSON file with Ed25519.
Use these exact fields, replacing each example with the approved value.
Use `linux/amd64` or `linux/arm64` for the local platform, Unix seconds for
expiry and the full 40-character build commit for source.

```json
{"schema":"crab.agent.v1","source":"COMMIT","platform":"linux/arm64","expires":0,"image":"sha256:RUNNER","fence_image":"sha256:FENCE"}
```

Add the following table to the server configuration. Supply a lowercase
hex release verification key, the raw detached signature and an independent
PKCS#8 DER executor signing key. Pin the same catalog in the
[execution profile](docs/repository-apis.md#run-an-offline-command).

```toml
[cells.agent_executor]
server_source = "COMMIT"
release_key = "PUBLIC_KEY_HEX"
catalog = "/etc/crab/agent.json"
catalog_signature = "/etc/crab/agent.sig"
signing_key = "/etc/crab/agent-executor.der"
```

The [session alarm](src/cells/agents/command.rs) persists the command
identity before opening a generation. It checks the current login, grant,
policy, ownership and deadline before signing a source lease for at most
15 seconds. The [host](src/cells/watchdog.rs) checks the lease, exact
container, image, catalog and private source. The guest receives a
depth-one pack and a copy of the acknowledged manifest. Cellar retains
the execution ID and output cursor. A lost reply triggers observation.
Retirement consumes the original allocation and requires its tombstone
before the worker can read the saved result. An ambiguous execution after
retirement records `command_unknown` and pauses the turn in the same
transaction. Only the author can explicitly resume. A missing execution
host before dispatch returns `command_interrupted` without a local launch.

Budget one fresh checkout per command. Each tree and pack operation has
an 8,192-request and 1 GiB fetched-byte ceiling. A failed transfer can
require a new pack. Count separate source-root and authorization reads,
one active alarm roughly per second, a worker poll every two seconds,
frame acknowledgments and cleanup retries. Idle sessions do not poll
the daemon. Actual store request counts and host pressure under load
remain qualification gates.

The optional [command limit](docs/repository-apis.md#run-an-offline-command)
changes slot occupancy. At the default 30 seconds, budget roughly 90
alarm passes and 45 receipt polls including checkout and observation.
At 480 seconds, budget 540 passes and 270 polls. These estimates exclude
retirement retries. Long commands share the session deadline and short
renewable source leases. The worker attempt still ends after ten minutes. A replay cannot extend the saved deadline.

The guest checks free space before Git copies the pack, then again with
Git's objects and index in place. It charges 4 KiB per entry plus each
blob rounded up to 4 KiB, counting repeats. The estimate plus 8 MiB of
headroom must fit both free space and a 256 MiB ceiling. Reserve extra
[disk for build output](#disk-space-for-jobs). A larger overlay cannot
raise the expansion ceiling.

To test the [guest](src/cells/agents/guest.py) alone, use a disposable
daemon configured with a 128 or 512 MiB runsc root overlay. From the
repository root substitute a local runner image ID with a writable
`/tmp/job`. The default trial supplies only synthetic packs.

```sh
python3 server/tests/qualify_agent_guest.py sha256:IMAGE_ID
```

Add `--long-command` to include a 31-second sleep under a 90-second
limit. Expect a failing test, a successful 20 KiB plain replacement, refusal
one byte over that limit, a byte-verified 64 KiB compressed replacement,
refused length, stream and UTF-8 errors, two successful reconstructions, the original failure
on a clean base, refused checkouts, selective capture, refused links and
oversized outputs, timeout, truncated output and zero
remaining trial containers. This probe bypasses enrollment and exercises
no model or server requests.

#### Check the committed Crab tree

**This trial copies the entire committed tree into a private pack.**
Use a fresh, private output path on a trusted machine and a disposable
daemon. Only run the guest on a reviewed checkout. Keep the pack out
of logs and release media. Remove it after the trial.

1. From the repository root, build the embedded UI. Set
   `CRAB_AGENT_CHECKOUT` to an absolute output path that does not yet
   exist. Run the [export test](src/cells/checkout_tests.rs).

   ```sh
   cargo test -p crab-server --lib --locked agent_checkout_exports_the_crab_tree_for_the_guest -- --ignored --nocapture
   ```

2. The test pushes a parentless commit with the current HEAD tree through
   local Crab Server Git receive. Check the reported tree ID against
   `git rev-parse HEAD^{tree}`. Transfer only `source.pack` and `source.json`
   to a private directory on the trial host if it differs.
3. With the same guest script and runner image, run the following command
   on each overlay size. Substitute the directory holding both files.

   ```sh
   python3 server/tests/qualify_agent_guest.py sha256:IMAGE_ID --checkout DIRECTORY
   ```

4. Expect a disk refusal at 128 MiB for the current Crab tree. At 512 MiB
   expect the guest to verify the Git bytes and modes, run the Agent
   session qualification unit tests and leave no trial containers.

#### Build the committed UI and check Crab Server offline

Use the [private export](#check-the-committed-crab-tree) above on a
disposable Linux daemon with a [16 GiB root overlay](#disk-space-for-jobs).
Use a tree containing the reviewed [guest program](tests/agent_build.py).
The build gets two CPUs, 4 GiB of memory, no swap and no network. Both
passes share a 480-second command limit. The checkout probe runs first
in its own guest. Each build verifies the index and raw working files
against its own committed tree before installation. The checkout probe
cannot attest to files in the next guest. This measures the image and
command budget independently of signed enrollment, model calls and the
live session deadline.

1. On a trusted staging host, use a reviewed checkout at the exported
   revision. Set `BASE` to a locally approved Rust Bookworm image with
   rustup, Git, Python 3 and prlimit. Set `NODE` to the verified Node
   24.15.0 Linux archive for the runner architecture. Use fresh caches.
   **Never copy a developer home, npm settings, Cargo credentials or
   workspace sources into the image context.** Use only locked public
   registry dependencies and the approved public Cellar Git revision.
   Fetch anonymously in a fresh account without URL rewrites or secrets.
2. From the repository root, prepare separate dependency inputs. Use the
   runner OS and architecture for npm. These commands require registry
   access on the staging host.

   ```sh
   stage=$(mktemp -d)
   mkdir -p "$stage/node" "$stage/npm" "$stage/cargo/registry" "$stage/cargo/git" "$stage/input"
   tar -xJf "$NODE" -C "$stage/node" --strip-components=1
   cp packages/ui/{package.json,package-lock.json,.npmrc} "$stage/input/"
   PATH="$stage/node/bin:$PATH" npm ci --prefix "$stage/input" --ignore-scripts \
     --cache "$stage/npm-cache" --no-audit --no-fund
   CARGO_HOME="$stage/cargo-home" cargo fetch --locked
   mv "$stage/npm-cache/_cacache" "$stage/npm/"
   mv "$stage/cargo-home/registry/"{cache,index} "$stage/cargo/registry/"
   mv "$stage/cargo-home/git/db" "$stage/cargo/git/"
   ```

3. Send only the three selected directories to the isolated builder.
   The [recipe](tests/AgentBuild.Dockerfile) exposes native tools on
   the guest path. Each container writes to a disposable copy of the
   image caches.

   ```sh
   cp server/tests/AgentBuild.Dockerfile "$stage/Dockerfile"
   tar -C "$stage" -cf - Dockerfile node npm cargo | docker build --network=none \
     --pull=false --build-arg BASE="$BASE" -t crab-agent-build -
   image=$(docker image inspect --format '{{.Id}}' crab-agent-build)
   python3 server/tests/qualify_agent_guest.py "$image" --checkout "$CRAB_AGENT_CHECKOUT" --build ui
   python3 server/tests/qualify_agent_guest.py "$image" --checkout "$CRAB_AGENT_CHECKOUT" --build server
   ```

4. For a prepared server image, run the [dependency build](tests/prepare_agent_build.py)
   from the same reviewed checkout. This step requires Python 3.11+
   and the local runsc daemon. Allow up to 90 minutes and 5 GiB of
   additional swap **only on the disposable image builder**. The builder
   substitutes empty local Rust targets, runs a locked offline check
   and removes local packages before exporting the dependency layer.
   Rebuild it for a new toolchain, architecture or dependency graph.

   ```sh
   mkdir "$stage/check"
   python3 server/tests/prepare_agent_build.py "$image" "$stage/check/target.tar"
   cp server/tests/AgentCheck.Dockerfile "$stage/check/Dockerfile"
   docker build --network=none --pull=false --build-arg BASE=crab-agent-build \
     -t crab-agent-check "$stage/check"
   prepared=$(docker image inspect --format '{{.Id}}' crab-agent-check)
   python3 server/tests/qualify_agent_guest.py "$prepared" --checkout "$CRAB_AGENT_CHECKOUT" --build server
   ```

5. Check the reported tree ID, exit and stage timings in seconds.
   `ui` performs an offline install and two builds, validating every
   emitted asset against the new manifest each time. `server` starts
   from a new checkout, builds the UI once and runs
   `cargo check --offline --locked -j1 -p crab-server` twice with debug
   information and incremental compilation disabled. Both checks require
   the server build script's digest of this run's UI manifest. Only the
   second check can reuse local crate outputs. A timeout, missing step,
   failed process or incomplete receipt fails the trial. Verify zero
   remaining containers before removing the private export and staging area.

#### Verify the linked server

Use the same private staging area and base toolchain. Prepare compiled
dependencies in a separate layer. The builder needs enough time and disk
to link all dependencies. Keep the 480-second limit for the guest.
From the repository root on the disposable host, run

```sh
mkdir "$stage/binary"
python3 server/tests/prepare_agent_build.py "$image" "$stage/binary/target.tar" --binary
cp server/tests/AgentCheck.Dockerfile "$stage/binary/Dockerfile"
docker build --network=none --pull=false --build-arg BASE=crab-agent-build \
  -t crab-agent-build-probe "$stage/binary"
prepared=$(docker image inspect --format '{{.Id}}' crab-agent-build-probe)
python3 server/tests/qualify_agent_guest.py "$prepared" --checkout "$CRAB_AGENT_CHECKOUT" --build binary
```

The guest rejects a preinstalled server, installs the locked UI packages
offline, verifies the assets and runs a single locked offline Cargo build.
It runs the new server with the example config and `cells runtime` to
compare the embedded manifest digest and the parentless checkout commit.
Expect five receipts in order, `install`, `cold`, `assets`, `build` and
`runtime`. Only counts, timings and exit codes enter the report.
This direct check isolates failures before signed dispatch.

#### Exercise the signed command path

For the full signed trial on a disposable Linux host, build the embedded
UI and install the [worker dependencies](../packages/agent-worker/README.md#run-the-server-integration-tests).
Use a local base image ID in `BASE`. Provide the approved Cellar nftables
image under the local tag `crab-agent-probe-fence`. The test generates
disposable keys, signs both image IDs, and uses a loopback model. The
test host needs the Docker socket and permission to create namespaces with
`/usr/bin/bwrap`. Verify the service account can traverse every parent
directory of Node and the worker dependencies after dropping capabilities.
A private home directory can prevent startup even when the server itself
can read the files. Keep the provider credential outside those directories.
Use one reliable time source. Competing hypervisor and guest clock corrections
can break lease continuity. If a status read returns 503, check for
`node_lease_watchdog_fence` and compare wall time with monotonic time.
Restore stable clock synchronization and verify ownership before recovery.
Preserve the lease deadline and inspect existing allocations before retrying.
Run from the repository root with an empty daemon.

```sh
docker build --network=none --pull=false --build-arg BASE="$BASE" -t crab-agent-probe - < server/tests/Agent.Dockerfile
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib -- signed_agent_sandbox_reconstructs_after_each_command --ignored --test-threads=1 --nocapture
```

Expect exits 7, 0 and 0 at revisions 0, 1 and 1, the original branch tip,
the request totals and an empty host inventory after shutdown.

For lifecycle and resource measurements, run the same test through the
[monitor](tests/qualify_agent_session.py). Replace `BINARY` with the
library test executable printed by Cargo. Use a Linux host with Docker's
systemd cgroup v2 driver and readable CPU, peak memory and I/O counters.

```sh
python3 server/tests/qualify_agent_session.py BINARY
python3 server/tests/qualify_agent_session.py BINARY --scenario import
python3 server/tests/qualify_agent_session.py BINARY --scenario revoke
python3 server/tests/qualify_agent_session.py BINARY --scenario loss
python3 server/tests/qualify_agent_session.py BINARY --scenario browser
python3 server/tests/qualify_agent_session.py BINARY --scenario required
```

For the full build, use the [prepared binary layer](#verify-the-linked-server)
and a clean, reviewed Git checkout of the revision used to compile
`BINARY`. This trial pushes the entire committed tree to a private local
repository, without its history. Keep the 16 GiB runsc overlay. Run from
the repository root after the other trials have released the daemon.

```sh
python3 server/tests/qualify_agent_session.py BINARY --scenario build
```

Expect one signed guest, a matching tree ID before the build, the same
five validated receipts at revision zero, two loopback model calls and
no branch change. This trial uses a 30-minute conversation so a completed
build remains available for review. The guest still has 480 seconds.
The 750-second monitor includes native receive, startup, command execution
and cleanup. It never extends the guest command limit.
To exercise the refusal path without Docker, run the following with the
same UI and Pi dependencies. Expect an interrupted command without an
exit code, an unchanged main branch and no Agent branch.

```sh
cargo test -p crab-server --locked --lib qualify_committed_build_without_executor -- --ignored --test-threads=1
```

Run these trials serially. The repair trial requires three distinct guests.
The first repair sleeps for 31 seconds under a 90-second profile to exercise
lease renewal and the timeout in the signed command.
The import trial seals the initial prompt before either command and uses
`tr`, `cp` and `cmp` in two guests. Expect two captured
paths, one [imported file](docs/repository-apis.md#import-generated-text)
in the next checkout and a draft PR containing only that file after approval.
The revocation trial waits for a command to start, cancels the session and
then repeats with a fresh session and a Write grant downgrade. The loss
trial kills the exact guest running the synthetic command. Expect one
model call, one guest and a resumable interruption.

Allow the full 90-second observation window after loss. A stopped guest
can remain in the daemon until the allocation is retired. Only the
author can resume the interrupted turn after retirement.

For `browser`, first build the [offline browser image](#offline-agent-browser-trial).
Expect two command guests with exits 7 and 0, four files in review, a
third interactive guest and a recovered draft after approval.

Use a fresh Actions host for `required`. Install the [Linux probe images](../docs/architecture/crab-actions-runner.md#live-linux-cellar-probe)
and the [Pi and Chromium test dependencies](../packages/agent-worker/README.md#run-the-server-integration-tests).
The fixture signs its own workflow approval and leaves Agent commands off.
Expect three `ActionSandbox` guests. The advisory run registers the
workflow. Requiring it starts a fresh run whose failure blocks merge.
Chromium opens the rendered failure, approves a separate repair and
recovers both publication replies. Only the successful run on the
updated PR allows the original merge.

The monitor checks nonoverlapping start-to-destroy intervals and compares
container, network and volume inventories. It samples counters
every 100 ms. These are lower bounds. Block counters do not measure guest
filesystem usage. See the [observed limits](../docs/architecture/crab-agent.md#phase-2--isolated-coding-and-test-execution).

### Offline Agent browser trial

This fixture tests a small Rust program and a React component inside
gVisor. It compiles and executes repository code. Only run it on the
disposable Agent host. Never run [render.cjs](tests/agent_browser/render.cjs)
on the host. The browser has no external network, incoming port, Crab
cookies or host storage. The regression test keeps PNGs inside the guest.
The separate review guest sends bounded JPEGs to the session author.

For [interactive review](docs/repository-apis.md#inspect-a-running-html-change)
add `"browser_preview":true` to the Agent catalog **before signing**. Set
`browser_preview = true` on the execution profile and pin the new digest.
Both flags default to false. Drain the old profile before replacing the
bundle. The guest needs Node at `/usr/local/bin/node`, Playwright Core at
`/opt/node_modules/playwright-core` and Chromium at `/opt/chrome/headless_shell`.
Use the same locked Playwright build with its installed browser on the
test host for the embedded UI driver.

1. Use the Linux test setup above with its own fence image. Set `BASE`
   to an approved local Rust 1.98.1 Bookworm image ID and `STAGE` to an
   empty absolute staging directory. Keep the build context separate
   from the checkout.
2. Stage only these reviewed, platform-matched inputs. Use the Chromium
   headless shell installed by the locked UI Playwright version.

   | Path under `STAGE` | Input |
   | --- | --- |
   | `node` | Linux Node 24 executable |
   | `chrome/` | Headless shell distribution with `headless_shell` at its root |
   | `playwright-core/` | Installed UI package of that name |
   | `debs/` | Signed distribution's offline dependency set for Chromium on the base |

   The ARM64 run staged the dependency closure of `libnspr4 libnss3 libatk1.0-0 libdbus-1-3 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libxkbcommon0 libasound2 libatspi2.0-0`
   from a clean matching base using `apt-get install --download-only --no-install-recommends`.
3. Bundle the locked React runtime from the repository root and build offline.

   ```sh
   cp server/tests/agent_browser/{Dockerfile,render.cjs} "$STAGE/"
   (cd packages/ui && node_modules/.bin/esbuild --bundle --minify --outfile="$STAGE/react.js" <<'JS'
   import React from "react";
   import {createRoot} from "react-dom/client";
   import {flushSync} from "react-dom";
   Object.assign(window,{React,createRoot,flushSync});
   JS
   )
   docker build --network=none --pull=false --build-arg BASE="$BASE" -t crab-agent-browser-probe "$STAGE"
   ```

4. Check the local image ID before the [monitored trial](#agent-command-qualification)
   signs its temporary catalog. The first render must show two failures.
   The repaired view must show one failure and pass separate zero, one
   and two checks. A third guest opens the edited HTML with the saved
   script. The UI checks the blue image, clicks, checks the green image,
   closes the preview and expects 404. After losing the publication reply,
   reload and verify the same draft and the unchanged original branch.

For a synthetic check of the [offline resource policy](src/cells/agents/preview.cjs)
without Docker, run `node --test server/tests/agent_browser/preview.test.cjs`
from the repository root with the UI Playwright browser installed.

The offline browser profile digest includes the entry page policy. Drain
browser-enabled sessions and reapprove changed digests before upgrading.
To check selection after a branch move, build the UI and install the
[worker dependencies](../packages/agent-worker/README.md#run-the-server-integration-tests).
From the repository root run the following test. It uses a loopback model
and stops at admission without a runner.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib pi_preview_admits_an_unchanged_page_only_from_the_retained_workspace -- --ignored --nocapture
```

Expect Chromium to see a refusal for the new tip's page, then a 202 for
the original page. The approved files and review digest stay unchanged.

### Restore a private source preview

Use the [process trial](tests/qualify_agent_restore.py) to check the
[complete-root procedure](deploy/operations.md#replace-a-version-or-restore-a-deployment)
on a disposable local RustFS instance. It uses an OIDC fixture, a private
repository and a source-only profile. No API key, model call or sandbox is
required. Use a scratch directory with at least 8 GiB free for the backup
check. Set `TMPDIR` to that directory.

1. Install the Crab CLI, Git, RustFS, Caddy, OpenSSL 3 and Node. Use a Python
   3.11 or later virtual environment. From the repository root, set
   `PLAYWRIGHT_BROWSERS_PATH` to an absolute directory for Chromium and run

   ```sh
   python -m pip install -r server/tests/process-requirements.txt
   npm ci --prefix packages/ui
   (cd packages/ui && npx playwright install chromium)
   npm run build --prefix packages/ui
   cargo build --locked -p crab-server --bin crab-server
   python server/tests/qualify_agent_restore.py \
     --crab "$(command -v crab)" --binary target/debug/crab-server
   ```

   The default uses one process with object durability. Repeat the last
   command with `--fleet` for three processes with fleet durability on the
   same host. Each peer uses a separate local data directory.

2. Check the JSON output for the one-file and 1,200-folder repositories.
   It records verified object counts, bytes, copy time, storage requests
   and time from shutdown request to the first verified Agent read. The trial
   closes admission, stops every peer, copies current object versions and
   restarts each peer with an empty cache. Their storage endpoint permits
   only the copied bucket. The trial reuses the same signing and state keys.
3. Expect the original submission, expiry, drain version and tool limit to
   survive. The first read uses one of two attempts. After restore the next
   read uses the second. A third returns 429 and leaves `tool_calls` at two.
   Every peer must report the same admission state. A second
   writer cannot read the submission or the session.
   Chromium opens the pinned citation and the newer branch tip.
   The trial cancels the old session, resumes admission, then drains and
   disables the profile while checking that Git remains readable.

This deliberately preserves an active session across downtime. For an
upgrade that changes execution profiles, follow the drain procedure below.

### Restore a waiting Develop conversation

Use the [source preview setup](#restore-a-private-source-preview) with
Node 24 and the [worker launcher](src/api/agents/worker.rs). The launcher
uses `sandbox-exec` on macOS or Bubblewrap on Linux.
For a single-build restore, use the same revision for the CLI, server and
test peer. From the repository root, prepare the worker and build the test peer.

```sh
npm ci --prefix packages/agent-worker --ignore-scripts
RUST_MIN_STACK=8388608 cargo test --locked -p crab-server --lib --no-run
```

Set `TEST_PEER` to the executable printed for `src/lib.rs`. Only this
[test entry point](src/api/agents/tests.rs) accepts the loopback model
fixture. It requires the disposable profile and synthetic credential.
Never supply a provider key. Use `--fleet` to repeat with three local peers.

```sh
python server/tests/qualify_agent_restore.py \
  --crab "$(command -v crab)" --binary target/debug/crab-server \
  --develop-peer "$TEST_PEER"
```

1. The regular binary starts with a non-worker executable, then with the
   local Node installation. Verify Git access throughout and the Agents
   tab only on the healthy installation. The test peer takes over before
   any model request. Pi reads a file larger than the 4 KiB argument
   limit and replaces one passage using `find` in `edit_files`. Expect the
   prompt and workspace read on separate sealed pages. Pi asks the
   author to choose. The trial drains admission and restores a stopped
   root. Expect the original history, usage, deadline, source pin and
   edit to survive. Compare the author's saved read with the tool result,
   including its path, text, workspace revision and file version. Verify
   the saved edit paths and count. The read, edit and clarification cost
   three tool attempts. Another writer must receive
   404 for the transcript and changes.
2. [Chromium](tests/agent_develop.mjs) answers the question and approves
   publication. The browser loses the successful reply. All peers restart
   with empty caches before a fresh browser reads the commit and draft.
   Expect four attempts in **Limits**, including the proposal. Repeating
   the approval must return the same results. Only five requests should
   reach the [scripted model](tests/agent_develop.py) in total.
3. Deleting the conversation must retire the pin and private history on
   the restored root. The original backup still contains private data.
   After disablement, expect an unchanged main branch, the reviewed file
   on one new branch and the original draft PR.

### Repair a committed Crab checkout

Use a reviewed checkout on a trusted machine. This [local trial](src/api/agents/qualification_tests.rs)
copies the committed tree to a disposable private Git remote without
history. No working files are published. The model is always a loopback
fixture. No provider key or external repository is needed.

Build the embedded UI and install the [pinned worker](../packages/agent-worker/README.md)
and Playwright Chromium. Run from the repository root.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked -- \
  --ignored --exact api::agents::tests::qualification::qualify_committed_crab_change_in_chromium \
  --test-threads=1 --nocapture
```

The disposable base marks a complete 4096-byte body as truncated and
omits the regression tests. Chromium opens the issue, selects **Implement
with Agent**, reviews both files and approves one digest. The test runs
three independent repositories with five tool calls each. No model output
runs on the host.

| Publication reply | Expected after clearing browser storage and checking the receipt |
| --- | --- |
| Normal delivery | The draft link survives reload without a receipt check. |
| Lost after branch creation | The original commit appears. Only explicit approval with the same ID can open the draft. |
| Lost after draft creation | The existing draft appears without another publication request. |

Each trial must leave one draft after session deletion and a fetched
commit whose only parent is the disposable base. Compare each reported
tree with `git rev-parse HEAD^{tree}`. The original branch stays unchanged.

#### Require a signed build before review

Use the same reviewed checkout, Pi worker and Chromium on the dedicated
Linux host from the [signed build trial](#exercise-the-signed-command-path).
Prepare its binary image and empty daemon first. Replace `BINARY` with the
Linux library test executable for this revision. From the repository root run

```sh
python3 server/tests/qualify_agent_session.py BINARY --scenario issue
```

This trial uses normal publication delivery. Expect seven tool calls and
two distinct guests. The first must report
`excerpt clipped` and exit 7 at revision zero. A compiler failure stops the
trial. The second [checks the guest files](tests/verify_agent_tree.py)
against the original Git tree before running any build tools. Unexpected
files, changed bytes, modes or link targets stop the trial even when the
index matches. It then runs the excerpt tests and UI suite, builds the
embedded UI and links Crab Server. Its runtime must report the pinned
source and built UI digest.
Each command has 480 seconds within the same ten-minute worker turn.

Chromium checks both command receipts before approving the change. The
monitor requires the two guests to run sequentially and the original
daemon inventory to be restored. The loopback model never receives
provider credentials. A passing guest build cannot satisfy a required PR
check. Run the independent Actions trial separately.

### Verify a Rust and React fix

For a single session without a restore, start with the
[synthetic Develop trial](../packages/agent-worker/README.md#verify-a-synthetic-develop-change).
It checks the metered decisions, browser approval and Git tree. The
restore procedure below always uses a loopback model.

Use the [Develop setup](#restore-a-waiting-develop-conversation) and
a Rust 2024 compiler available through `rustup which rustc`. Run from the
repository root. Allow about 25 minutes for two real session expiries.

```sh
python server/tests/qualify_agent_restore.py \
  --crab "$(command -v crab)" --binary target/debug/crab-server \
  --develop-peer "$TEST_PEER" --validation
```

The [driver](tests/agent_validation.py) checks every file name and byte
against the fixed synthetic fixture before compiling. It copies only
those inputs into a fresh temporary directory with a separate home
and no Git or provider credentials. Never use this local runner for
unverified model output. Repository commands require the
[signed guest](#agent-command-qualification).

1. Expect `validation` at `base` to report Rust exit 101 and no alert.
   The [browser](tests/agent_validation.mjs) submits a blank name to a
   loopback server that invokes the Rust validator. The form hides the
   HTTP 422 response.
2. Chromium opens **Implement with Agent** on issue 1 and sends exactly
   16 KiB of text that fills the 30 KiB JSON string limit. Verify the
   original prompt on replay before and after recovery. Expect `streamed_tool`
   with elapsed milliseconds from releasing the first decision to seeing
   one tool call through the HTTPS proxy. The fixture holds back the next
   decision until the activity appears without a second event request.
   The local model reads the pinned Rust and React files and the selected issue. It
   submits both changes and a regression test in one edit. Expect
   `review` to report Rust exit 0, an alert and a successful valid save.
3. Restore the stopped root, answer the question and approve the three
   reviewed files. Recover the lost reply in a fresh browser. Expect
   seven calls to the loopback provider in total. Leave the session idle
   until `expired`. Verify that the private pages, source pin and slot are
   gone and that the draft survives profile removal.
4. The owner requires the validation check and marks the draft ready.
   A separate writer reports an injected failure on the PR head and
   success on the base. The owner checks that merge returns 409.
   After testing the fetched bytes at `published`, the writer reports
   success on that head. Expect `ready` with `can_merge` true. The trial
   leaves the PR open and the original branch unchanged.

Repeat with each [publication interruption](#restore-an-unconfirmed-publication).
These variants use explicit deletion after recovery. Add `--fleet` for three
local peers. The trial uses ordinary commit statuses. See the separate
[Actions trial](../docs/architecture/crab-agent.md#phase-3--reviewed-publication-and-issue-implementation)
for a required workflow in a Linux guest.

### Restore Develop on a different build

1. Before rebuilding, save the earlier test executable outside the build
   directory. Set `PREVIOUS_PEER` to its absolute path. Keep both test
   executables unchanged throughout the trial. Each must support
   `api::agents::tests::restore_peer` and the same worker and execution profile.
   Check the [profile digest](src/api/agents/profile.rs) inputs first.
   Even a formatting change to a file included in the digest changes
   the profile. Replaying the original submission then returns 409.
   Both peers must use the same workspace rules. The changes for targeted
   edits, [paged reviews](docs/repository-apis.md#load-the-complete-review),
   [workspace path paging](docs/repository-apis.md#inspect-workspace-paths)
   and [compressed workspace edits](docs/repository-apis.md#edit-a-passage)
   each changed the digest. Before crossing any of these changes,
   [drain the pilot](#drain-the-agent-pilot) and retire existing Ask and
   Develop sessions on the old build. Repositories with an explicit
   [profile selection](docs/repository-apis.md#restrict-agent-profiles)
   require administrator approval of the updated profiles.
2. Repeat the [waiting conversation](#restore-a-waiting-develop-conversation)
   with `--upgrade-from-peer "$PREVIOUS_PEER"` and the new
   `--develop-peer "$TEST_PEER"`. The earlier build runs until every
   writer stops for backup. The new build opens the copied root and
   handles publication recovery. Both share one local model call counter.
3. Check `upgrade_preparation` for storage traffic. If the restored
   discussion index is outdated, the drill runs the private
   [search rebuild](#preparation-commands) on the copy and checks
   the ready generation through every listener. A saved proposal can
   be readable while draft creation still returns
   `503 discussion_index_unavailable`.
4. Record both revisions and the two SHA-256 values in `peer_builds`.
   Identical executables fail before setup. Expect `changed_peer` to be
   true for both repository sizes. Repeat with `--fleet` for three peers
   and with [interrupted publication](#restore-an-unconfirmed-publication)
   for each outstanding receipt.

This checks the Agent state across a coordinated stop. The setup and
disablement binary, CLI and worker stay fixed. A successful trial does
not qualify a rolling deployment, a profile change or signed release media.

### Recover after a profile change

Use this rehearsal only on the disposable local fixture. For a deployment,
[drain the pilot](#drain-the-agent-pilot) before changing an execution
profile. An old grant cannot authorize a new tool set under the same ID.

1. Follow [the stopped upgrade setup](#restore-develop-on-a-different-build)
   with two builds that have different execution profile digests. Both must
   support the fixture worker and the same local command protocol. Use
   a setup `--binary` with the same discussion index format as the original
   peer. It must still handle PR updates after profile removal.
2. Add `--expect-profile-change` to the command with `--upgrade-from-peer`.
   Repeat with `--interrupt-after branch` and `--interrupt-after draft` to
   exercise an approval missing a receipt. Use `--crash-during-model`
   separately to test a lost response and outstanding charge. Add
   `--fleet` for three local peers.
3. Check `profile_refused`. The new build must offer the fixture profile
   under a different catalog fingerprint. The author can look up the
   original submission ID. Resubmission returns 409. Private history,
   workspace reads and further actions return 404. Chromium must show
   lost access. The model count and public Git and PR state stay fixed.
   Despite the empty conversation list, the [drain check](#drain-the-agent-pilot)
   must report pending resources on every listener and exit 1.
4. Check `rollback_backup` and `restored_original`. The drill stops the
   replacement, copies the original versions into another bucket, and
   verifies both inventories agree. The original build opens this fresh
   copy with empty caches. It must recover the original question or approval,
   verify one published branch and draft, then retire the session. After
   process loss, expect no publication, no repeat request and the original
   unconfirmed charge.

Budget for two complete root copies plus the source. Each copy has its
own storage request counters. The previous build never opens the root
that the replacement wrote.

### Lose a model response during Develop

Add `--crash-during-model` to the [Develop drill](#restore-a-waiting-develop-conversation).
Use its disposable local processes and synthetic provider. The fixture
sends SIGKILL to its serving processes when the provider receives the
third request, after the read and edit. It checks that the old process
groups disappear and the provider sees the connection close. This does
not test an active sandbox.

After restart, expect an interrupted turn with the saved edit and no
automatic retry. The fixture also restores the stopped root into empty
caches. In Chromium, verify that **Limits** shows two tool attempts,
four microdollars recorded and up to 239 unconfirmed. A resume attempt
must return 409.
The repository debit stays at 243 microdollars after deletion and
profile removal. No Agent branch or pull request should exist.

### Restore an unconfirmed publication

Repeat the [Develop drill](#restore-a-waiting-develop-conversation)
with each option below. The test peer interrupts delivery of one receipt
after its owner commits. The backup starts after every peer has stopped.
Use the same profile, signing keys and state keys on the replacement.

| Option | Expected public state at backup | Expected result of **Check publication** |
| --- | --- | --- |
| `--interrupt-after branch` | One commit on the Agent branch, no draft | The original commit. The author can review again and select **Retry draft PR**. |
| `--interrupt-after draft` | One commit and one draft | The original commit and draft. No retry required. |

The management count `publishing` must stay at one while the outcome
is unresolved. Cancellation must fail with 409. Have the author check
the approved publication before deleting the conversation or retiring
the profile. Checking cannot create a missing draft. After recovery,
verify `publishing` is zero and check the branch tip and draft number
again after a cold restart.

In a same-build drill, expect the first `publication_metrics` report to
show one missing receipt for the interrupted operation across all peers.
After restart the [local counters](deploy/operations.md#monitor-crab-agent)
return to zero while `publishing` remains one. Checking and recovering the
original approval should keep the counters at zero.

This test uses a stopped backup and local peers. It does not simulate
a failed physical host or interrupt a live guest or provider request.

### Drain the agent pilot

Keep the original profile and bundle on every peer until recovery finishes.
Use the private management listener to close admission on the Repository
Cell. The decision applies across ingress hosts and survives restarts.

1. Read `GET /internal/repositories/{owner}/{name}/agent-admission`.
   A null `admission` means the queue needs preparation. Otherwise copy
   `repository`, `owner_epoch` and `admission.version` into a `PUT` to the
   same path. Replace all three example values.

   ```json
   {"repository":"01941d40-a8b2-74ee-b639-8d0671d97033","owner_epoch":1,"version":0,"draining":true}
   ```

2. Expect 204. After a lost response or 409, read again and verify the
   target UUID, epoch and `admission.draining`. New submissions return 503.
   Existing conversations retain their original permissions and expiry.
   Exact submission retries still resolve to their original session.
3. Ask authors to recover approved publications and verify the branch
   commit and draft PR number. Delete finished conversations. Cancel
   outstanding turns and check for unconfirmed usage before rotating keys.

   Compare `admission.spend_epoch` with `owner_epoch` before interpreting
   costs. The report reads one repository counter for the reported epoch
   and the existing queue of up to four entries. `debited_microusd`
   includes recorded charges and reservations. `open_reservations_microusd`
   counts only holds still attached to queue entries. Expiry and deletion
   remove those entries without refunding uncertain charges. Reconcile
   with provider records before deleting a session. These values exclude
   other repositories sharing an organization budget.

4. Allow the longest configured session lifetime from the last admission
   (ten minutes by default), plus cleanup time. Recheck `last_expiry_ms`
   after pending starts settle. Allow the maintenance queue to retire private source refs
   and the session alarms to delete archived pages. Check that
   `occupied_slots`, `source_pins` and `private_histories` reach zero.
   The report counts sessions and outstanding work without revealing
   authors or conversation contents.

   Run the [drain check](deploy/check_agent_drain.py) from the repository
   root for each affected repository. Use Python 3.11 or newer and an
   authorized management client certificate. Replace the example UUID,
   ownership epoch and **post-drain** version with the values confirmed
   in step 2. Supply every private API listener directly using a name
   covered by its TLS certificate. A load balancer can hide a stale peer.

   ```sh
   python3 server/deploy/check_agent_drain.py team/project \
     --repository 01941d40-a8b2-74ee-b639-8d0671d97033 --owner-epoch 1 --version 1 \
     --peer api-a.internal:8789 --peer api-b.internal:8789 \
     --ca peer-ca.crt --cert operator.crt --key operator.key
   ```

   The check sends one GET per listener without retries or background
   polling. Expect exit 0 and `queue_drained: true` only when the supplied
   listeners agree on the closed version, identity, spend epoch and debit,
   with no queue, publication, retention or reservation work outstanding.
   Inspect the per-peer report on failure. A retained debit can be nonzero
   even after the queue empties. Reconcile charges separately.

   A missing session alone does not prove retirement. Keep the cleanup
   service running and preserve its source plans and receipts. Keep the
   same sandbox deployment and executor available through retirement.
   Confirm the daemon has no remaining AgentSandbox children before removal.
5. Back up the complete storage root. Remove the profile on all peers
   together. Verify the private repository no longer advertises Agents
   and a new submission cannot start. Keep ordinary branch and PR history.
   To resume admission after maintenance, repeat the read and update with
   the current version and `draining` set to false.

The private readiness query confirms the queue format only. The drain
check observes the supplied listeners sequentially. It cannot discover
missing peers, prevent a subsequent reopen or prove that provider charges
and sandbox allocations are settled. The pilot has no supported rolling upgrade.

`cells/schema.sql` owns the canonical repository domain tables.
`cells/repository/search/index/schema.sql` owns the derived discussion index.

- Explicit repository initialization creates both schemas for an empty cell.
  Initialization creates the index directly, including replay receipts.
- No historical DDL upgrade chain or lazy table creation runs during serving.
- Existing native cells prepare the derived index through the private
  management command. See [Preparation](#preparation).
- Serving a catalog-ready repository without that schema fails. It does not
  recreate an empty collaboration database.
- Serving nodes initialize a pending repository through their Cellar runtime
  before marking the catalog ready. Offline CLI commands run a maintenance
  node in bucket mode and wait for its lease to expire after shutdown.

### Request path

- `cells/client.rs` sends bounded typed requests through native ingress. It
  checks the operation's class and the read receipt's target before routing.
- Its private admission interface keeps the SDK execution graph outside handler
  thread-safety proofs.
- Runtime metrics use a sampled callback at the same composition boundary.
  Request cancellation, native drain and metric values stay owned by the SDK.
- `cells/application/mod.rs` shares transaction, replay and output handling. Each
  native class owns its schema and operation dispatch.
- The bounded envelope is buffered before owner dispatch, so Cellar can safely
  retry stale routes. It is not forwarded as a non-replayable upload stream.
- Successful HTTP output uses the SDK output gate, including its ownership and
  durability checks.
- Transport requests and replies use bounded JSON.
- Named public repository requests confirm the Repository Cell owner before
  dispatch. A small one can go to a recent owner at once, which then
  [confirms it](docs/cellar-architecture.md#end-to-end-read-and-write-path).
  Concurrent public Iceberg SQL requests for one repository
  can share a lookup only if all joined before the Cellar call started.
  Never cache a proof across calls. Forwarded requests and explicit
  revalidation each perform their own lookup.
- An ownership proof names a node and an epoch, so it does not wait for the
  output gate. A gated answer waits for the newest commit of its Cell, and
  requests for a busy repository would then wait for each other's pushes. A
  Cell in the asking process hands its proof over directly. For a repository
  that a peer owned last, the ingress asks that peer over private mTLS. If the
  peer does not answer within a second, Cellar routes the lookup.
- A proof stays sound without the gate. Cellar admits each lookup only under a
  live node lease, and the handler checks its activation before it answers.
  Every later commit is still fenced by the epoch.
- Ingress validates the public Host. Private mTLS forwarding carries
  the checked request, expected UUID, and owner epoch. The receiving router
  repeats authorization, checks browser Origin against the ingress authority,
  and streams the public request and response bodies.

### Cell operation IDs

**Replace all nodes together.** Follow the [coordinated replacement procedure](deploy/operations.md#replace-a-version-or-restore-a-deployment).
Drain requests and resolve outstanding retries before the switch. Peers
using the old numeric IDs cannot dispatch the new requests. A mutation
receipt digest includes the wire ID, so retrying a recorded command with
its old request identity and a new ID can return `RequestConflict`.

To add an operation, implement `Read` or `Mutation` and add a stable name
to the class's [dispatch table](src/cells/repository/dispatch.rs), for
example `reports::Find => "repository.reports.find",`. Actions and Catalog
use `register!` alongside their target and partition checks. AgentSession
checks the session key before dispatch. Billing advances its revision only
after a successful mutation. Handlers
cannot assign numeric IDs.

[Registration](src/cells/operation.rs) hashes the UTF-8 name at compile
time with 32-bit FNV-1a, keeping the low 30 bits and setting bit 31.
This excludes the control IDs 0 and `u32::MAX`. A duplicate within one
class and operation kind fails compilation. Choose a different name for
the new operation if it collides. Keep published names stable across Rust
renames and moves. The [replay test](src/cells/operation_tests.rs)
exercises a read and a mutation that share the same number.

### Receipts and retries

- A mutation receipt stores the payload digest and the outcome. It commits in
  the same transaction as the application writes.
- A rejection rolls the application writes back in a nested SDK transaction.
  The receipt is kept.
- An identical retry recovers the original decision. A conflicting payload
  fails.
- Receipts expire after the request expiry plus a 24-hour retention window.
  Later mutations prune them in bounded steps.
- The push log's `Append` keeps no such receipt, because it would add several
  database pages to every push. The log knows the request and the transaction of
  each push for an hour, and `Append` recognizes a repetition by them. If the refs
  of a push have moved on since, a repetition commits nothing.
- The typed client retries one unavailable mutation response. The retry uses
  the identical serialized request and receipt identity, within the original
  30-second deadline. This recovers an ambiguous peer disconnect during handoff
  without duplicating application writes.
- A second failure stays pending. Admission closure and terminal request errors
  do not trigger replay.
- The Actions repository run lookup and ActionRun inspection may each
  repeat one identical read after a one-second delay. This applies only
  to HTTP 500 or 503 without `x-cellule-overload` or `Retry-After`. Admission
  must remain open. Both attempts share the original 30-second budget
  and the same minimum revision. A second refusal reaches the caller.
- Cellar marks a pre-dispatch Cell refusal with HTTP 503 and
  `x-cellule-overload: cell`. Except for the two Actions reads above, the
  client waits one second before one identical retry within the original
  deadline. This consumes the same retry allowance for mutations. Other
  reads fail on ambiguous overload.
- Each node admits 128 local calls. Worker and per-Cell request limits match
  that bound so a burst of owner lookups can overlap outstanding durability
  waits. Peer calls can still fill a Cell. The SDK byte limits still apply.
- For ordinary catalog view reads, each client runs one read per partition
  at a time. Waiters share the next read. Enrollment closes before sending
  it so later readers observe completed revocations. Waiting consumes the
  request budget. Minimum revisions, push grants and mutations bypass this
  queue.
- For an unavailable reply, `cell_ingress_unavailable` identifies the
  Cell class, operation, HTTP status, elapsed time, overload and retry
  headers, and whether this was a replay. It omits request and response
  bodies. For run detail, check `repository.actions.lookup` and
  `action_run.inspect` separately.

### Time budgets

| Budget | Value | Reason |
|---|---|---|
| Ordinary typed call | 30-second client budget | Default for typed calls. |
| Repository recovery verification | The SDK's five-minute worker budget | Replica restore is a sequence of individually bounded storage operations. Its total scales with the Cell's history. The stateless worker waits for that namespace fetch, so it keeps the SDK default instead of the ordinary request budget. |
| Operation and lease budgets | SDK-enforced | Unchanged. |
| Durability proof | 30 seconds, the same as ordinary typed calls | A restored database's first mutation can capture a complete image. The SDK's shorter ten-second default could retire a healthy Cell while Crab was still awaiting its reply. |
| Cellar handoff | 90-second total, inside the server's 110-second shutdown deadline | The 25-second no-progress limit is unchanged. The SDK's 40-second total default cut a progressing ten-repository drain while its last large snapshot was still being published. |

A client timeout still leaves a mutation unconfirmed. Only the native proof
permits an applied acknowledgement.

### Durability and the single-container profile

Crab Server defaults to `cells.durability = "bucket"`. The private
single-container profile sets it explicitly. Cellule waits for the
transaction to reach the bucket before acknowledging each mutation.

The profile generates its peer CA and key and keeps them in the named data
volume. It prepares Directory through the explicit private command before it
admits browser traffic. Its persisted `storage.region` is shared by repository
storage and Cellar, including fresh `docker exec` administration processes.

The managed profiles keep their explicit identity, preparation and durability
configuration.

[Experimental Quorum](docs/quorum.md) requires a fresh storage root and
three persistent voters. The bucket alone can lag acknowledged transactions.

### Fleet durability

With explicit `cells.durability = "fleet"`, Cellule can acknowledge a commit
when every required follower has flushed the log entry to disk. Bucket
publication can also prove the commit. A Cell uses up to two followers.
A node without a follower waits for bucket publication.

Before upgrading nodes that relied on the old fleet default, follow the
[durability migration steps](docs/development.md#choose-a-durability-profile).

[`runtime.rs`](src/cells/runtime.rs) changes three of Cellar's defaults:

| Setting | Value | Reason |
|---|---|---|
| `ordered_streams` | On | A follower writes the entries that arrive together with one flush. The default sends one entry at a time, so every push to a busy repository waits for the flushes of all pushes before it. |
| `window` | 8 appends, 8 MiB | Bounds what one Cell has in flight to a follower. |
| `truncate_pages` | 4,096 (16 MiB) | Truncating the write-ahead log captures the whole database and holds up every append. A busy repository writes the default of 512 pages about once a second. |

Upgrade every node together when these settings change.

Followers hold a commit on disk until the bucket has it, too. A graceful stop waits
for the bucket, so all nodes can stop together for an upgrade.

After a crash, a node first recovers its old log. If the log acknowledged commits
through followers, that takes the copy of one of them:

- Keep `cells.data_dir` on a disk that survives a restart. A Kubernetes `emptyDir`
  survives a crashed container, but not a lost Pod.
- If no follower has its copy any more, acknowledged commits may be missing. Cellar
  then refuses to start the node. It logs `recovery remains blocked` and writes
  `log/NODE.eEPOCH.loss.json` below its root in the bucket.
- A follower writes each commit twice and confirms it after one disk flush. It
  records where its journal ends with the next commit, or about 10 ms later. If a
  crash comes first and the disk also damages both copies of that last commit,
  recovery takes it for an interrupted write and cannot report the loss.
- Where all disks can fail at once, use `"bucket"`.

If recovery blocks, stop writes, preserve the bucket and restore the original
follower disks with their peer identities. Start the peers together. Cellule
needs a verified complete follower log for an unsealed epoch marked
`may_have_fleet_acks`. A loss record reports missing proof. Deleting it or
changing the setting cannot recover the missing history. Without a complete
copy, use a verified consistent backup and account for any later pushes.

### Object storage layout

- Cellar objects live below `storage.url/.crab/cellar/`.
- Crab's Azure URL shape is `az://ACCOUNT/CONTAINER/PREFIX`. The adapter passes
  the account to Cellar separately.
- S3 endpoint precedence follows `crab-storage`.
- Cellar requires path-style S3 for explicit endpoints and
  virtual-hosted S3 otherwise. Contradictory addressing settings fail
  configuration.
- Azure authentication is limited to Cellar's supported credential
  families and public-cloud restrictions.

Production startup opens separate native storage transports for ordinary work
and node heartbeats. Cloning a `Bucket` shares its HTTP pool; it does not isolate
lease renewals from ownership and replica traffic. Both clients bind to the same
provider, region and root, with a distinct heartbeat application tag. This does
not extend the lease TTL or relax fencing when storage is unavailable.

### Replication and paged replicas

Replication uses 32 MiB multipart parts. The pinned LTX client uploads parts
one at a time. With its default 5 MiB parts, a roughly 190 MB restored snapshot
needed 37 separate part requests. Larger parts bound that request overhead.
They do not change the durability acknowledgement rule and add no environment
knob.

When a busy Cell's restore chain reaches 16 files, Cellar can merge up to
32 files at a time in the background. Each merge reads the source data and
writes a replacement to object storage so a restore reads fewer files.

Readers may still use an earlier listing, so Cellar keeps replaced files
for at least a minute. Before deleting any files, the owner lists the
current epoch again, checks that a replacement covers each file in full
and confirms it still owns the Cell. Only files in that epoch qualify.
Epoch GC removes earlier epochs once restores no longer need them.
Neither operation deletes Git objects or refs.

Paged replicas use foreground faulting. Background prefetch is off, through the
SDK's supported `hydrate_bytes_per_second = 0` policy. The reason is a live
lifetime race:

- A native shutdown capture proved that `Hydrator::step` dereferenced a null
  `sqlite3_vfs_find` result after the registration was removed.
- Stored-state preparation cannot repair that race.
- Foreground VFS reads keep their own reader and hydration references.
- Paged handoff keeps the complete L0 chain. Epoch GC pins that chain while the
  fill is disabled.

Re-enable background hydration only after two things happen: an SDK lifetime
fix is released, and the ten-repository process qualification passes with it.

### Git browse projection

Git browse projection format 2 stores the refs of each captured Git source as
one epoch. Pull request filters join them. Git history and attribution stay in
object storage. See
[Git browse projection, format 2](docs/browse-projection.md).

- Collection keeps the current source, the two most recently verified snapshots
  and active builds.
- Collection seals a retired epoch first. Each native command deletes at most
  2,048 rows by full key. The refs leave before their epoch.
- A retired epoch stays a durable cleanup checkpoint until it is empty.
- Returning to a source that is collecting creates a new epoch. Partially
  reclaimed data cannot become ready again.
- v2.0.0-alpha.1 to v2.0.0-alpha.4 also stored attribution. Collection drops
  those tables, one per native command. The database file keeps its size and
  reuses the pages.
- Reconciling an unchanged, fully collected source is read-only.

Existing repositories need `cells prepare-projection-state`. See
[Preparation details](#preparation-details).

### Startup verification

Startup verification, private management, runtime supervision and shutdown
signals share the server lifecycle loop.

- Public serving and background projection/integrity work start only after all
  repository Cells are verified.
- Readiness stays closed during verification.
- An interrupted verification call is dropped before ingress drains.
- Structured `cell_verification` logs identify the repository UUID, progress,
  elapsed time, revision and failure.
- Private `/internal/repositories/{owner}/{name}/cell` also reports project
  preparation state. It returns a targeted diagnostic when verification fails.

### Private peer envelope

Native target addresses distinguish Repository and Organization UUIDs from
Directory. This changed the private peer application envelope.

- Upgrade the fleet together. Mixed-version operation is not supported or
  qualified.
- The compiled script name and the existing Repository class and namespace are
  unchanged. Cellar uses these names in durable identities.
- Update and drain all application peers together for the changed repository
  DTOs. Old private RPC envelopes are not supported after cutover.
- Public submission reservations continue to read the current canonical
  records.
- Native transport receipts keep their original bytes and normal expiry. They
  are not rewritten or read through a compatibility decoder.

### Directory

Directory format 2 separates `accounts` from optional `profiles`. The canonical
bootstrap DDL lives in `cells/directory/identity.sql`, `schema.sql`,
`accounts/schema.sql` and `profiles/schema.sql`.

- Run `cells initialize-directory` through the running server's private mTLS
  listener. Do this before exposing profiles or author-enriched issue/PR
  responses.
- Repeating initialization verifies the current schema. Reads and writes never
  install tables.
- Format 1 requires `cells migrate-directory`. Bounded native transactions
  preserve actor UUIDs, profile versions and data, enrollment reservations and
  receipts.
- Migration progress is durable across restart. An invalid source record rolls
  back the whole current batch, including schema preparation.
- Only the explicit migration reads the retired tables. Other operations fail
  closed until format 2 is ready.
- A private native 423 signals that preparation is required. It becomes public
  503 `schema_upgrade_required`.
- The typed `DirectoryState` is shared with the CLI. `cells directory-status`
  reports outdated, migrating or ready.
- Peers must update together.
- Missing preparation returns a visible 503 `directory_unavailable` from profile
  APIs and author-enriched discussion responses.
- Global readiness still verifies repositories. It does not certify Directory
  readiness.

The Directory adds no organization, team, project or repository grant
authority.

### Repository grants and accounts

Current repository grants still belong to the catalog.

- HTTP admission resolves those grants before repository access. It checks the
  configured issuer and the stable repository UUID.
- Authority never comes from the routing snapshot.
- Git publication and LFS upload refresh catalog grants at their late
  authorization checkpoints while reusing the admitted credential.
- Fresh requests check the active Git child and identity marker. A successful
  check of a Git or personal access token serves the same replica for two
  seconds. A durable revocation reports success only after that time. Acknowledged
  local Git revocation invalidates retained principals. This boundary leaves
  already-admitted work, atomic cross-replica fencing, and uncertain or cancelled
  revocations outside the local acknowledgement guarantee.
- Static session format 2, identity marker format 2 and Git-token format 3
  require coordinated writer shutdown and explicit
  [source preparation](docs/sign-in.md#account-security-audit-preparation).
  Serving requires current formats.

`cells register-accounts --identities-file` creates stable IDs for explicit
qualified private accounts. It does not require or invent a public profile.
Enrollment reuses those IDs. Account registration grants no repository or other
permissions. It is an identity foundation for assignment, participant and owner
models. Existing assignments convert through
[assignment preparation](#assignment-preparation). It is not a native grant
cutover.

### Account security event persistence

Private Directory preparation installs the independent security-audit module;
ordinary reads/appends never install schema. Permanent event IDs and canonical
body digests deduplicate append independently of expiring transport receipts.
Sequence allocation and event/receipt persistence share the native transaction.
The envelope identifies account, identity-session, session, personal-token or
S3-key, Flow, SCIM User or repository deploy-token authority. Each source owns
its delta revisions independently of recording order. Exports bind filters and a captured recorded-sequence bound.
AccountV3, MarkerV2 and per-credential primary CASes retain bounded deltas until
exact event-ID/digest/nonzero-sequence acknowledgement is conditionally cleared.
SCIM snapshot format 2 similarly owns one pending desired-deletion delta per User;
its metadata-only ACK leaves provisioning/resource counters and work unchanged.
Every undeleted User reserves the future deletion bytes/version, including inactive
Users. Explicit stopped-writer `provisioning prepare` converts format 1 preserving
all captured consent/work/evidence with empty audit slots; no serving fallback or
historical event is synthesized. Same-UUID recreation waits for exact prior ACK.
Reserved negative capacity lets account/session/credential fences commit without
a live Directory. PAT/S3 primaries own lifecycle; their generation-bound 50-entry
indexes own only reservations/discovery, and terminal primaries remain permanent.

After stopping old writers and backing up the whole root plus external keys,
run `cells prepare-security-audit`, `accounts prepare-security-audit`, then
`accounts prepare-credentials` for durable PAT/S3 features. Bounded preparation
alone decodes legacy records, preserves authority and creates no historical
events. Credential preparation pins the persistent state key and stops on
ambiguous unindexed material or valid inventory overflow. Serving has no legacy
fallback. These owners cover account operator/managed changes, session/Git
issuance and fences, verified provider logout and PAT/S3 issue/revoke. Fresh
PAT/S3 provider, process and restore qualification remains open. See
[account security audit preparation](docs/sign-in.md#account-security-audit-preparation).

Repository deploy-token ledger format 2 owns its issue/revoke outbox in the same
native transaction. Its 64 outbox-plus-grant slots, source-revision headroom and
128 KiB serialized reservation protect every retained grant's future revoke.
Native event-ID/digest acknowledgement changes delivery only. Explicit private
`cells prepare-deploy-audit --repository UUID` preserves old ledger authority
without historical events; ordinary reads/mutations require the prepared format.
The server's shared audit coordinator reserves one of 16 source visits for native
repository delivery, includes catalog-deleted/personal-fork tombstones, and runs
with authentication disabled. Physical Cell purge and fleet sweep latency remain
unqualified; restore-window expiry alone does not authorize source deletion.

## Organization authority

Organization schema 3 lives in `cells/organization/schema.sql`. Run the private
mTLS bootstrap to initialize a fresh Directory and organization:

```sh
crab-server --config server.toml cells bootstrap-organization \
  --organization 01900000-0000-7000-8000-000000000001 \
  --input-file organization.json
```

The JSON supplies `owner: {issuer, subject}`, `name` and an optional
`description`.

- Use a new organization UUID and the owner's exact provider-qualified account.
- Metadata is validated before account registration or schema creation.
- Bootstrap registers that stable account. It does not enroll a public profile.
- After an interruption, retry with the same inputs and UUID. A different
  bootstrap intent conflicts.
- An outdated Directory needs an explicit `cells migrate-directory` before
  bootstrap can register accounts.
- Once the Directory is initialized, signed-in accounts with a public profile
  can also create organizations from the browser. That path runs the same
  Bootstrap with the caller as first owner. It never initializes the Directory.
- Neither a catalog owner string nor a public handle creates authority.
- Upgrade all peers before bootstrapping this new class. Existing Repository and
  Directory schemas and identities do not change. No rebuild is required.
- Schema 3 requires a fresh Organization Cell UUID. Team rows store their
  optional parent directly. Development Organization Cells from earlier schemas
  are unavailable through schema 3 peers.

### Organization pages and access

The returned `/-/organizations/{uuid}` page has People, Teams, Invitations and
profile settings.

- Public APIs accept account sessions or local operator identity. They never
  accept repository Git tokens.
- HTTP resolves the qualified account to its stable UUID.
- Native content reads and authority writes check current membership in their
  own transaction, before receipt replay.
- Team commands also permit recovery of actor-bound terminal decisions after
  revocation. Such a recovery returns only an already-known target UUID or a
  rejection code. Privileged content and grants cannot use that exception.
- A trusted catalog worker can settle a prepared membership edit from its exact
  durable receipt after the edit has revoked the original owner's authority.
  The ordinary member command checks current owner authority before replay.
- Member and invitation pages seek indexed UUIDs with limits 1–50. Their
  cursors bind the organization and revision.
- Public profile enrichment is bounded. A current organization permission check
  follows it.

### Memberships and invitations

Owners edit and remove active memberships.

- The final owner cannot be removed or demoted.
- Removed memberships keep their versions.
- Manual enrollment requires accepting a versioned invitation. Managed enrollment
  requires an explicit enrollment policy for a linked SCIM group.

Invitation rules:

- Only the authenticated recipient can accept or decline.
- Cancelling or editing an offer invalidates old decisions.
- Pending offers expire after seven days.
- Edits keep the original sender and deadline.
- An explicit retry after expiry or cancellation records the owner who sends the
  new offer.
- Removing or converting a member cancels their pending offers. Their versions
  advance in the membership transaction.
- A role change while the sender remains a member leaves their pending offers
  active.
- Acceptance commits the offer state, membership version and audit event
  atomically. The member can recover the exact acceptance reply while they
  remain a current member.
- Reads do not mutate expired offers.
- A closed offer cannot regrant access after removal. It cannot show current
  organization metadata to a former member. Its recipient can still see the
  historical invitation status.
- Immutable activity entries share the command's SQL/KV transaction. No-ops and
  rejected operations append nothing.

The catalog records a direct grant revocation and its membership departure
record in one CAS.

- A restore invitation acceptance records a consent request before the native
  write.
- Recovery checks the exact accepted invitation. Only then does it restore the
  archived direct grants and consume the record.
- A cancelled or edited offer clears the pending request. The archived grants
  stay eligible for another invitation.
- Complete any in-flight collaborator conversions before deploying the new
  catalog journal format.

Invitations target registered accounts.

- Before a bootstrap or an invitation can commit, the Directory records a
  candidate edge from the account to the organization.
- Discovery and delivery recheck live membership or an unexpired offer in the
  Organization Cell.
- Candidate edges grant no access.
- This feature starts with fresh organization state, including organizations
  with no repositories.
- The email worker reconciles committed pending offers. It binds delivery to
  the exact version and the verified recipient's opt-in.

Organization deletion and cross-authority repository/project fencing are
separate work.

### Organization teams

`cells/organization/teams/` owns team metadata, visibility, direct member and
maintainer edges, hierarchy, organization membership incarnations and permanent
submission outcomes.

Fresh private organization bootstrap installs teams atomically. An unprepared
Cell on the current organization schema needs `cells prepare-organization-teams`.
Fresh member changes and invitation acceptance require team readiness. Then
[membership-source preparation](#membership-source-preparation) gates new
membership, invitation and team effects. Organization and member metadata
reads remain available.

Visibility and management:

- All current organization members see visible (`closed`) teams.
- Secret teams are visible only to their current direct members and
  organization owners.
- Owners and current team maintainers edit metadata and direct memberships.
  They can also delete a leaf team.
- Only organization owners can delete a subtree.
- Members can create teams by default. Owners can restrict creation to owners.
- Creating a team makes its actor a maintainer.
- Leaving and rejoining the organization advances a membership incarnation. Old
  team edges cannot become grants again. Role changes keep the same
  incarnation.
- Team deletion keeps tombstones and submissions. Reusing a name creates a new
  UUID with no inherited membership.

Public `/api/organizations/{id}/teams` reads searchable, bounded native pages:

| Route | Reads |
|---|---|
| `/{team}` | One team |
| `/{team}/members` | Its current roster |
| `/{team}/candidates` | The paginated current organization roster, for managers |
| `/{team}/members/{actor}` | A manager's versioned membership read |
| `/policy` | Team policy, owner-only |

- Cursors bind organization, revision, query or collection, and team.
- Team-list cursors contain a UUID, not a possibly private team name.
- Directory enrichment rechecks current team access and the same native
  revision before exposing associations.
- Candidate pages have pagination but no username autocomplete yet.

Team commands:

- POST `/teams/commands` accepts `{request_id, command}`. Commands are tagged and
  cover team metadata, membership, hierarchy, review routing and policy.
- POST `/teams/cancel` accepts the identical body.
- The native transaction serializes execution and cancellation against one
  permanent actor/digest ledger.
- Cancellation recovers an applied write or durably fences an unapplied one. A
  late original cannot execute.
- Terminal domain rejections are permanent too. Freeing a name or enrolling a
  candidate cannot make a delayed rejected request execute.
- Rejection guards run before any domain write. The terminal decision commits
  without changing team data or audit.
- Only matching minimal terminal decisions recover after revocation.
- A current or historical organization member can fence their own fresh
  submission. Outsiders cannot allocate cancellation records.
- Changed payloads or accounts conflict.

Browser submissions:

- Submission ownership sits above route and organization loading. It is bound to
  the original account, organization, UUID and payload.
- Unproven denials and lost responses keep that intent. Only a validated
  acknowledgement or a canonical rejection releases it.
- Reloading or closing warns while an intent is uncertain.
- A conflicted settings draft survives refresh until the saved metadata is
  reviewed.
- The UI uses shadcn components and the existing Geist/Vercel tokens.

Mentions: repository administrators and organization owners can bind explicit
aliases for closed teams. The private Organization mention read checks sender
access, team visibility and current membership epochs.

### Membership source preparation

The native source owner is `cells/organization/membership/`. It records manual
membership at the current incarnation, managed group generations, and explicit
human removal holds. Projection decisions cover at most 50 actors from bounded
source and raw-roster pages; a provider roster contains at most 1,000 accounts.
Permanent receipts bind the captured input and entire frozen decision. Managed
retirement removes organization membership only after its last effective source
ends; manual members and owners survive. Explicit human removal holds block
automatic re-enrollment, including through a new group generation. Eligible
re-enrollment creates a fresh incarnation without restoring archived grants,
forks or old team edges.

Fresh bootstrap prepares sources. Existing schema-3 organizations keep their UUID
and require explicit preparation after team preparation. Stop old writers and
coordinate all peers; native preparation alone does not prepare the issuer's old
SCIM pending intents or authorize a managed-enrollment rollout.

```sh
crab-server --config server.toml cells organization-membership-status \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
crab-server --config server.toml cells prepare-organization-membership \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

The private mTLS `GET /internal/organizations/{id}/membership?actor=OWNER_UUID`
returns `{native, admitted}`. `native.state` is `missing`, `building` or `ready`.
The corresponding POST takes `{actor, step:{action:"begin"}}` or
`{actor, step:{action:"step", version}}`. The CLI resumes versioned frames of eight.
Backfill preserves active manual incarnations, inactive human removal versions,
and old sync-only bindings, including terminal history for deleted bound teams.
Serving never installs these relations implicitly.

`server/organization_membership/` holds the organization policy lease through
readiness, exact pending recovery and new work. Preparation alone may backfill
beside an existing frozen human departure/rejoin. Its last frame keeps that lease
through native Ready, canonical human recovery and catalog Finish. `admitted:true`
requires both native Ready and no pending journal; Ready alone is not success.

`catalog/membership_changes/` atomically checkpoints each managed decision with
only its actual active-to-inactive direct-grant and personal-fork edits. Native
Finalize is the membership authority commit; prepared, unacknowledged work can
retain old read access. After Finalize, current membership/epoch checks deny
membership-derived access even if Finish stalls. Exact completed replay returns native progress without
editing newer grants or producing another audit. Provisioning access events and
fork tombstones retain a typed source, never a fabricated human or operator.

The canonical issuer state is `auth/scim/issuer/`: one strict snapshot contains
users, groups, immutable captured work, negative demands and fair scheduler
cursors. Group desired ETags remain distinct from applied projection revisions.
Account deactivation fences credentials before slow target reconciliation; user
completion waits for every captured target's native/catalog terminal proof.
The worker uses stored evidence without provider reads. Discovery is lazy;
restart with an unavailable IdP remains an operations qualification gate.

Stop old peers before `crab-server --config server.toml provisioning prepare`.
The private mTLS `/internal/provisioning` path alone decodes old issuer documents,
retains immutable original-byte references, and advances bounded preparation.
Unprovable old consent remains manual review; explicit exact-digest sealing records
no execution. Serving never fills missing original owner stamps from current state.

Member-role, Team and invitation-acceptance edits use the same catalog journal
before native authority changes and Finish afterward. Permanent native request
receipts (or the exact versioned invitation) recover lost responses; a transport
receipt's expiry is not recovery authority. Deciding an expired pending invitation
closes its stored version as cancelled and records one system expiry event before
Finish; a clock rollback cannot reopen the original acceptance. Captured catalog versions prevent an
older source Prepare from committing across these authority edits.

The 72 affected native/HTTP checks and isolated RustFS Auth/Catalog/issuer
component check passed. Coordinated Kubernetes and IdP-outage qualification remain open.

### Repository team grants

Repository team grants are catalog-owned, next to the organization binding.

- The native owner read checks live team UUIDs and current organization
  membership epochs. HTTP replicas can then query one authority for current
  membership, even when the team's owner is on another node. The read makes no
  schema changes.
- Visible parent teams extend repository grants to current descendant members.
- Direct team membership governs administration and approval of proposed moves.
- Team-backed review requests use the current grants and membership epochs.

Atomic ordering between team removals and repository publication is separate
work.

### SSO group access

Repository grants stay catalog-owned. The access list now includes exact OIDC
`groups` grants, in the same record as individual members.

- The existing CAS and immutable audit outbox cover both kinds of grant.
- Empty groups add no terms to existing membership digests.
- OIDC claim grants and [SCIM group enrollment](#membership-source-preparation)
  use separate authority. OIDC claims only affect repository access.

Sessions and claims:

- Verified ID-token groups are bounded. They are stored only in private durable
  sessions, never in public identities or discussion records.
- Session and Git revocation keep their existing marker/parent ordering.
- Current ACL reads combine individual and group roles. They keep admitted
  repository UUID constraints and cap token permissions.
- Missing, overage and distributed claims give no group authority.
- Sessions with groups expire within fifteen minutes or at the earlier ID-token
  expiry.

Upgrade rules:

- Upgrade all serving peers before adding group grants or starting group-backed
  sessions. Older strict catalog and session readers reject the new fields.
- Deploy the administration UI and API together. A complete access-list
  replacement now requires explicit `groups`. It returns effective `can_admin`
  plus the group capability. This prevents old clients from clearing grants they
  cannot display.
- Existing sessions without verified groups stay individual-only until a fresh
  SSO login.
- No Rust dependency or lockfile change, and no new auth environment or config
  option, was introduced.

See [SSO and repository access](docs/sign-in.md#sso-and-repository-access)
for setup and revocation limits.
Evidence for this feature is in [Verification](#verification).

## Repository collaboration

### Browser file command persistence

`cells/repository/file_commands/` retains compact permanent reservations in the
existing native KV owner. `GetState` and `Prepare` manage readiness,
`Reserve` and `Get` manage reservations, and `Freeze` fixes the intended ref.
Discussion-index preparation is independent. Canonical input digests bind qualified actors and catalog-relative
placement, with first sanitized Git author/time. Metadata stays below 128 KiB;
content bytes never enter Cell envelopes. No application Applied flag exists:
`v2/plans` intent/terminal records and committed transaction markers remain the
only publication proof, retained through the existing repository-GC boundary.
An attempted plan with absent/unreadable commitment stays uncertain, not rejected.
New Cells initialize ready; existing Cells require stopped-writer private
`cells prepare-file-commands`, full-root/external backups and coordinated UI refresh.
See [browser file command recovery](docs/repository-apis.md#browser-file-command-recovery).

### Notification outbox and inbox

Discussion writes store newly added mentions, review requests and assignments in
a durable Repository outbox, next to the source activity. Assignments use stable
Directory actor IDs from the committed change.

Delivery:

- The server drains each bounded page after commit. It applies current
  repository grants. For team mentions it pages current closed-team members.
- Deduplicated delivery writes to private, bounded Directory inboxes before it
  acknowledges the Repository event.
- Separate bounded retention keeps pending SSO group notices from displacing
  explicit grants.

Inbox storage:

- The Directory keeps 100 conversations per collection.
- It folds existing event rows per repository and typed subject. It selects the
  latest contribution and the strongest reason before applying pagination.
- A replay of the current activity keeps read state across both collections.
- Single and bulk triage share one Directory mutation. It compares every
  selected activity and rolls back the whole batch on a stale row.
- Bulk retries use an account-scoped native receipt with the exact submission
  payload.
- Saved and Done records use per-account documents keyed by conversation, plus
  activity-order indexes for each view. The indexes, recent read flags and the
  triage document update in the same native transaction.
- Completed rows stay out of the recent inbox. The Done view covers 90 days. A
  bounded Directory sweep removes expired completion indexes.
- Unsaved completions and their recent copies are replaced by a compact
  activity cutoff. The cutoff suppresses delayed delivery in either access
  channel.
- Saved rows keep their filing state beyond recent retention. A newer delivery
  reopens a saved row and keeps any bookmark.
- The inbox walks private archive pages. It emits cursors from visible rows,
  after account, grant and mute checks.
- These native document records need no SQL preparation. Drain and upgrade
  peers together for the notification query and mutation contract.

### Email delivery

When email is enabled, the Directory creates the email job in the inbox
delivery transaction.

- Changes to the same activity or its access channel do not create more jobs.
- Each job keeps the account's opt-in version. A changed sign-in address, an
  opt-out or a revocation suppresses pending delivery.
- The worker claims a durable 60-second lease. It checks current account and
  repository authority before sending.
- An interrupted worker can retry with the same provider idempotency key for
  the recipient and activity.
- Claims, retry times and terminal receipts are native documents. They expire
  within 23 hours of the activity, inside Resend's
  [24-hour idempotency window](https://resend.com/docs/dashboard/emails/idempotency-keys).

### Watches and subscriptions

Repository watch preferences are private native documents. They are keyed by a
digest of the actor's issuer and subject. A sparse index tracks actors who watch
issues or pull requests.

Repository watches:

- Each category has its own activation activity number. A new watch skips
  activity that was already committed. A category that stays enabled keeps its
  place.
- The watched-repositories view reads the same documents in bounded windows of
  the authorized catalog. It refreshes access before returning results. Its
  continuation names a repository in the rechecked window.
- Owner-wide unwatch reuses the same versioned setter per selected Repository
  Cell. Each repository reports its own outcome. A retry keeps later watch
  settings.

Release watches:

- Release watching uses a separate sparse index and a publication sequence.
- Finalizing Git-backed release publication records that sequence. It enqueues
  the notification in the same Repository transaction.
- The worker checks the current published generation and skips the publisher.
  It uses the same paged Directory delivery and access rules as discussion
  watches.
- A withdrawn, deleted or superseded publication ends its pending delivery.
- Inbox reads resolve live published titles and bind the release number in the
  link.

Watch delivery:

- Watch delivery scans at most 32 index keys per event per sweep. It commits the
  exclusive cursor after the Directory accepts the page.
- Replayed acknowledgements cannot move the cursor backwards.
- Delivery checks current roster and mute state.
- Inbox reads check current account, repository grant and mute state before
  revealing existing notices.

Thread subscriptions:

- Issue and pull request overrides use typed subject addresses.
- The subscriptions view walks canonical issue and pull request keys. It probes
  the account's current thread preference in the same Repository transaction.
  Each native read examines at most 32 discussions.
- New follows store the activation reason and time with the preference. They
  update a private chronological index in the same transaction.
- Automatic follows use the committed activity time.
- Changes between active follow modes keep the origin. Ending a follow removes
  its index row.
- Existing follows keep their unknown origin and need no index preparation.
- Bulk unsubscribe groups changes by Repository Cell. It runs each captured
  version through the canonical setter and leaves earlier inbox activity in
  place.
- The watcher read merges bounded pages from the repository and subject
  indexes. It applies the private override to the committed event and emits
  each eligible actor once.
- The discussion sidebar changes future activity delivery.
- Inbox unsubscribe verifies the observed Directory activity. It commits the
  preference and the dismissal together in the Repository Cell. The inbox and
  its unread badge evaluate both from that owner. Saved and Done keep their own
  filing state.
- The Directory carries the most recent mention or review request separately
  from the strongest display reason. A late ordinary delivery therefore cannot
  reopen a dismissal.
- Replaying a dismissal keeps later follows.
- A participating actor follows the discussion in the same transaction that
  appends the activity. This increments the private preference version and
  uses the exact activity sequence as the cutoff.
- The outbox resolves qualified watchers to Directory accounts after checking
  repository access.
- Direct activity uses the same repository mute rules.

### Enrollment sources

A new mention or assignment stores an enrollment source with the committed
activity. The pending source is indexed under its typed discussion.

- Workers deliver the direct notice and apply the follow before acknowledging
  the source.
- Later watch pages wait for earlier sources on their own discussion.
- A reserved share of the outbox page lets the source advance even when watch
  delivery is waiting.
- Enrollment uses the existing Directory event identity for delivery. It uses
  the source activity number for preference ordering.
- A newer manual choice wins. Replay keeps the existing Directory read state.

### Author enrichment

Discussion author enrichment uses the bounded Directory read `LookupActors`.

- It resolves qualified private keys into public UUID, handle and name
  summaries in one snapshot. It changes no repository record or schema.
- Directory identity validation counts Unicode scalar values. This matches
  SQLite length bounds and valid stored repository identities.
- Handlers recheck durable membership after the separate Directory read.
  Profiles never act as grants.
- Counts and cursors keep their repository snapshot.
- Prepare the Directory before enabling this DTO contract, and update peers
  together. Unsupported operations have no fallback reader.

### Reviewer requests

Reviewer selection uses Directory account UUIDs.

- The HTTP member roster binds them back to current qualified repository
  members. It emits only public candidates.
- Native request records stay qualified. They keep their existing keys,
  versions and replay semantics.
- HTTP and native mutations both require triage or write authority. Authorship
  alone is not enough.
- Deploy serving peers and the bundled UI together. These public DTO and
  permission changes need no schema, assignment or discussion-index rebuild.
- Read access still permits review submission.
- Public profile attribution does not grant management authority.
- Review HTTP writes require the inspected `commit_oid`. Fresh writes verify the
  live head. Retries use the existing native immutable submission ledger. This
  adds no native field or schema change. Deploy the API and bundled UI together.
  Old HTTP payloads have no fallback decoder.

Team review requests:

- Team requests store stable team UUIDs and the latest state in a bounded
  document per PR.
- The reviewer snapshot includes this document at the same version as the
  individual requests.
- The HTTP authority resolves current catalog grants and the Organization
  roster.
- The repository mutation records the request, activity and qualified inbox
  deliveries atomically.
- Both review submission paths pass current team memberships into the
  transaction.
- Submission replay runs before fulfillment, so it cannot clear a later request.
- Team visibility gates names in the public response.
- Deploy peers and the UI together for these operations and activity kinds. No
  additional SQL schema preparation is required.

Owner requests on ready PRs:

- Fresh ready PR creation and transitions out of draft share the
  base-comparison owner resolver.
- The application passes qualified accounts and stable team UUIDs to the native
  command.
- Requests, activity and deduplicated inbox deliveries commit with the creation
  or the readiness change.
- Derived ownership stays outside the creation intent digest.
- Replay returns the committed PR before writing requests.
- The existing user request record and the team request history keep manual
  cancellation across later readiness changes.
- No preparation is needed.

### Branch protection

The branch protection codec keeps existing settings and provider-only records.

- Enabling required code owner reviews writes a new versioned record. The record
  holds the code-owner flag per rule. Upgrade serving peers before enabling the
  flag.
- The merge service resolves the exact base policy. It compares the pinned refs
  again at publication.
- Team ownership reads check the live team's visibility and approval membership
  epochs in one Organization Cell snapshot.
- The code-owner rule needs no SQL preparation.
- Enabling **Allow deletions** on an exact branch protection rule writes record
  format 108. Upgrade serving peers before enabling it. Earlier records keep
  deletion blocked for protected branches. The settings mutation leases affected
  refs when the effective deletion permission changes. No SQL preparation is
  required.
- Exact branch rules with native Actions requirements use format 109.
  Upgrade serving peers and the embedded UI together before writing
  `required_workflows`. Use fresh development Cells for the unreleased
  PR event format with parent ref transactions and a policy revision.
  Prepare the Actions indexes and provision a signed PR approval with
  updates before requiring the first workflow. A missing executor,
  expired approval or retired identity blocks merges. See
  [required workflows](docs/checks.md#require-a-crab-actions-workflow).
- Before protections are saved, HTTP composition supplies the configured initial
  branch classification. The command prefers stored rules from its own
  transaction. An empty saved set overrides the initial policy.
- Review snapshot details keep the difference between absent and empty rules.
  They include the exact base ref for public capability composition. Update
  serving peers together for this private native input/read contract. No
  persisted schema or receipt rewrite is needed.

### Author and label menus

The Author list menu combines Directory handle completion with native query
navigation.

- Directory read `CompleteHandles` returns a bounded `items`/`truncated` result. It uses 21
  indexed matches to tell exactly 20 apart from an incomplete result.
- Update native peers together for this output change. There is no old-array
  reader.
- Public menu records contain only actor summaries and query destinations.
- Catalog grants are rechecked after the Directory read.
- No canonical schema or derived index change is required.

Label choices read the existing canonical SQL catalog and validate its records.

- They add no second label store and no new index format.
- Native query destinations share the parser and global-conjunction rules with
  milestone and state navigation.
- Definitions, assignments, counts and cursors keep the existing native
  transaction and revision contracts.
- Prepared format-2 repositories need no additional rebuild for the label menu.

### Initial discussion metadata

Issue and PR create requests accept optional `metadata` containing `label_ids`,
`assignee_ids` and `milestone`.

- The HTTP owner normalizes IDs and resolves current triage and roster
  authority.
- The native creation owner validates active targets before number allocation.
- Creation, initial label and assignee snapshots, milestone assignment,
  progress, activity, search projections and successful submission
  reservations share one transaction.
- New discussions keep version one.

Submission identity:

- Selection IDs add tagged digest terms. An empty selection adds none.
- Existing successful text-only reservations keep their identity. They return
  current records without reapplying the original metadata.
- Actor and assignee display names and current permission snapshots do not
  change that identity.
- Metadata rejections have a permanent digest-bound KV decision. The same
  request cannot execute after later permission or target changes.
- Only that authoritative outcome gets the proven rejection header. Other
  failures keep the client intent uncertain.

PR creation comparison reads return only the original base and head tips,
including tips captured by a metadata rejection. Recovery cannot rebind an
unknown request to moved or deleted branches.

Upgrade all peers together for the changed private create inputs and read-16
output. Mixed private DTOs are unsupported. This change added no DDL, no
search-index format change, no explicit preparation and no serving
compatibility reader. The existing native grant-cutover and pinned-runtime
limitations remain.

### Fork pull requests

A fork pull request stores the immutable head repository UUID in a native
document next to the upstream pull row.

- The document, row, submission digest and search projection commit in one Cell
  transaction.
- When the document is absent, an existing pull row implies a head in the
  upstream repository.
- This needs no schema preparation or index rebuild.

### Permanent discussion decisions

`cells/repository/collaboration/submissions/` owns one native journal path for
three feature families: combined state actions, bulk edits and issue pin
replacement.

- Each feature keeps its own digest, key namespace and domain policy.
- Stored decisions keep only the digest and a minimal applied or rejected
  result. State actions also keep canonical comment references.
- Identity conflicts never replace the original decision.
- A nested SDK scope rolls domain effects back before its rejected decision
  commits, together with the transport receipt.
- Recovery runs before mutable role, version, archive and eligibility checks.
  Current HTTP repository membership still applies.

Existing repositories run `cells prepare-issue-state` and
`cells prepare-pull-state` explicitly. Besides lifecycle metadata, these
commands convert historical successful state, bulk and pin submissions to
decision format 2. See [Preparation details](#preparation-details).

The private mTLS GET/POST route is
`/internal/repositories/{owner}/{name}/discussion-submissions/{kind}`, with
`kind` set to `issue`, `pull`, `bulk` or `pins`. POST uses `{version}` and the
existing versioned preparation status. The previous private `state-submissions`
route is removed. Update private peers and CLI clients together.

Other mutation owners and their UI submission controllers are still under
audit. This shared journal sets the contract for these three feature families.

### Atomic discussion state actions

`cells/repository/collaboration/state/` combines canonical comment writers and
issue/PR state commands in one native transaction.

- On rejection, a nested SDK transaction rolls back tentative comments,
  counters, search, activity and progress.
- The enclosing scope commits the terminal applied or rejected decision and the
  transport receipt together.
- `collaboration/v1/state-submissions/{subject}/{uuid}` keeps the original
  digest and either the canonical comment number or a minimal rejection reason.
- Both decisions recover before later archive, version, role and merge checks.
  A rejected intent cannot become executable after circumstances change.
- Current HTTP repository membership still gates access.

Client behavior:

- Standalone comment inputs and digests are unchanged.
- HTTP marks immutable-payload validation failures and confirmed native domain
  rejections with `X-Crab-Write-Outcome: rejected`.
- Context errors and submission-identity conflicts stay uncertain. This includes
  errors before a retry reaches native execution. An earlier attempt may have
  committed.
- Retry the unchanged original intent after resolving availability or access.
- After a confirmed rejection, a deliberate new browser action gets a fresh
  UUID, even with unchanged content.
- Public output exposes the existing comment DTOs. Final membership checks run
  after enrichment.

### Bounded bulk discussion edits

`cells/repository/collaboration/bulk/` runs existing issue/PR edit and milestone
assignment commands inside one native transaction.

- HTTP preparation and edits bind the stable repository UUID. A reused
  owner/name route cannot retarget a selection.
- Selection reads bind record versions and independent milestone assignment
  versions.
- Up to 100 explicit subjects share one success or rejection. There is no
  unbounded query mutation and no cross-Cell transaction.
- Labels merge against one active catalog snapshot, so retired source IDs cannot
  block a later delta.
- Plain per-item writers and their receipt formats are unchanged.

Permanent `collaboration/v1/bulk-submissions/{uuid}` documents bind the exact
targets, versions, action and qualified actor.

- They store a terminal count or rejection and a digest, not another copy of the
  discussion records.
- Recovery runs before fresh role, archive and version checks. Current HTTP read
  access still gates every response.
- Current-roster assignee and name snapshots are not part of the intent
  identity. Fresh additions need a complete eligible match.
- The proven-rejection marker is shared in `api/write.rs`. Context,
  repository-identity and submission-identity errors keep the original intent.
- Bulk HTTP admission leaves archive policy to this native owner, so committed
  submissions stay recoverable after archive.
- Existing repositories prepare the bulk ledger through either issue or pull
  state preparation.
- No index rebuild, SQL DDL, dependency change or automatic authority cutover is
  involved.

### Duplicate discussion marks

A new top-level comment can install a typed duplicate mark. The mark, the
contribution and the activity commit in one Repository transaction.

- The mark binds the original event number.
- Undo keeps its tombstone.
- Submitting a recorded comment again replays its receipt before looking at its
  text or current Write authority.
- Issue and PR writers share the same parser and bounded chain check.
- Update serving peers together before recording the new activity variants.
- Existing discussions need no preparation.

### Issue dependencies

The Repository Cell records the issue pair, a version tombstone and both active
direction indexes under `collaboration/v1/issue-dependencies/`.

- Validation and both indexes commit with one activity event. The event is
  indexed into both conversations.
- Each mutation walks a bounded set of existing edges before adding a blocker.
- List reads join current issue state and titles.
- Issue and Project reads derive blocked state from the active blocker prefix
  and current issue rows in the same snapshot.
- A close or reopen needs no updates to dependent issues or project items.
- Existing repositories need no dependency preparation.
- Update serving peers together before enabling the new reads and writes.

### Discussion edit history

Edit history records the previous body with the native edit event. Inline thread
edits also capture the previous suggestion.

- This write, the canonical edit and its receipt share the Repository Cell
  transaction.
- Metadata and text live in separate bounded documents. Listing headers does not
  read the text, and control-heavy Markdown fits the document budget.
- The original captured version and the last 99 intermediate versions are
  kept.
- Removing a revision deletes its text keys and keeps an attributed tombstone.
- The next kept revision supplies the after panel only when its predecessor
  matches the selected edit. Removed and pruned versions therefore stay
  unavailable through adjacent comparisons.
- This needs no schema preparation or backfill. Upgrade serving peers together
  before processing edits, so every writer records history.

### Code scanning evidence

SARIF fingerprint evidence, its latest-report pointer and its commit index are
written with the check submission in the Repository Cell. Check output encoding
stays compatible and needs no preparation. Upgrade serving peers together before
publishing scans with comparison evidence.

## Cross-repository issue transfer

An issue transfer moves an issue between two Repository Cells. It runs in four
steps: capture at the source, staging at the destination, publication, and
recovery or cancellation.

### Capture

The source capture reads:

- the open issue;
- active label names;
- the milestone title and due date;
- the issue type;
- the conversation lock;
- bounded pages of original comments and activity.

The capture binds the source UUID, issue number, issue version, repository
revision and issue type version. A change to the captured discussion stops the
old continuation. The lock keeps its stored deadline, so a clock change alone
does not change the captured bytes.

### Staging

- The destination stages frames in private SQL. The progress document updates
  in the same Cell transaction.
- The transfer UUID binds the source and the qualified initiator.
- Progress carries an ordered digest of the staged frames, bound to their
  destination.
- An identical retry returns the latest progress. Conflicting bytes and
  out-of-order frames cannot advance the transfer.
- Staging allocates no issue number. It adds no rows to the destination's issue
  lists, discussion index or inbox.

### Publication

1. The destination reserves a number after all frames are staged. The
   reservation leaves issue lists unchanged.
2. The source rechecks the capture version. It commits its move record together
   with removal of the issue and its search projections. It arms a durable
   recovery alarm in the same transaction.
3. The alarm re-arms before contacting the destination. It acknowledges the move
   only after the destination's publication crosses the Cell output gate.
4. The destination publishes the reserved number from that decision. It replays
   the same result after a lost reply.

The target Cell restores issue text, author, dates, comment numbers, moderation
and the conversation lock. Labels match by name. A milestone matches by title
and due date. Historical events with source-local references stay in their
source frames, so their numbers are not resolved in the destination repository.

Reactions:

- Reaction frames page through the issue and comment ledgers in key order.
- They keep opaque actor membership keys and derive destination counts. They
  compare those counts with the source snapshot.
- After the move, a viewer can still remove an existing reaction.

Edits:

- Activity frames include kept issue and comment edits, within the frame byte
  budget.
- The destination remaps revisions to the imported activity numbers. It keeps
  redactions and gaps in edit history.
- Only kept text contributes attachment manifests.
- Publication removes edit text from staging. It keeps the original frame
  digest for exact replay.

Attachments:

- Issue bodies and comments carry manifests for linked published attachments in
  the source repository.
- The receiver reserves transfer-specific attachment IDs before the worker
  writes their bytes.
- A staged frame advances only with a trusted storage receipt. The receipt must
  match the SHA-256 digests of the size-checked copies.
- Destination records stay private until publication. Publication rewrites
  Markdown link destinations and commits them with the issue.
- Shared attachments reuse the same destination ID.
- Code examples, link titles and external links keep their original text.

### Development branches

Development branch links store the target repository UUID and full ref in the
issue's Repository Cell.

- The issue header captures the bounded link list and its version.
- Publication installs both with the destination issue. Source retirement
  removes the old record.
- Changing links advances the repository revision. An issue transfer therefore
  cannot retire a stale snapshot of those links.
- HTTP readers check current repository grants before returning target identity
  or ref data.
- Existing transfer headers and issues need no new preparation.

Creating a development branch:

- The issue's Repository Cell reserves one link slot and a payload-bound request
  before the Git ref update starts.
- The destination uses an absent-ref precondition, the exact starting commit
  and a Git plan ID derived from the source repository and request UUID.
- The publication gate rechecks both grants and the reserved request.
- The issue can move once that request settles.
- A proven Git receipt finishes the link in the same Cell mutation that records
  the result. An existing branch at the same commit is not enough evidence.
- Recovery checks bounded due requests. It releases unattempted expired requests
  under the Git plan lease. It keeps attempted requests while the outcome is
  ambiguous.
- Update serving peers and the UI together before enabling issue branch
  creation.

Promotion to pull request links in the same Cell:

- The issue Cell indexes development links by head repository UUID and full
  ref.
- The pull-creation transaction uses that index to replace eligible branches
  with normal linked-issue records, when the pull request lives in the same
  Cell.
- Earlier links are indexed in bounded, resumable batches before the comparison
  leases are acquired.
- A pending branch creation can remember the first pull request that opens from
  it. Its exact Git receipt must be proven before the branch can promote.
- Merge publication checks those receipts before capturing the default-branch
  closure set. An unacknowledged branch creation can therefore still close its
  issue on time.

Promotion across repositories:

- The Organization Cell indexes issue origins by the exact head repository and
  ref.
- Branch writes register candidates before they become eligible. A bounded
  background pass indexes earlier links.
- Pull creation captures readable candidates under the comparison and
  organization leases.
- The PR write stores those issue origins and observed branch versions in its
  own transaction.
- Delivery saves the link in both directions, then removes the captured branch
  from the issue.
- A newer issue branch revision or an explicit unlink takes precedence.
- The background worker and merge publication retry pending promotions.

### Cross-repository links and closures

Explicit cross-repository issue and pull request links live in the shared
Organization Cell.

- One transaction updates the versioned relationship and both bounded indexes.
- Removing a relationship keeps its version, so a stale request cannot recreate
  it.
- The issue points to its stable origin from the transfer header.
- The reverse view follows committed issue moves. It checks current repository
  grants before exposing the destination.
- The owning organization's policy lease serializes edits with issue retirement
  and repository ownership changes.

Commit closures:

- Default-branch publication captures qualified commit references and eligible
  cross-repository PR links with the publishing account's current issue Write
  grants.
- The commit-closure outbox records stable issue origins and observed state
  versions under the exact Git plan.
- Commit-driven closures also record the source repository and commit.
- Delivery follows committed issue moves. It uses a native version check before
  closing the issue. A late retry therefore keeps a newer close or reopen.
- Recovery verifies the same Git receipt. It reacquires the owning
  organization's policy lease before applying the saved closure.
- Activity readers need an independent grant on the source repository to
  receive the commit link.

Description references:

- Qualified description references enqueue their reverse-index update in the
  pull write transaction.
- The Organization Cell replaces the previous targets under the pull version.
  The Repository Cell acknowledges only that observed version.
- Maintenance backfills older descriptions in bounded batches and retries
  interrupted updates.
- An issue-side read treats the reverse index as candidates. It verifies each
  source pull against its live description and default branch, or against its
  exact published reference set.

### Ownership, expiry and redirects

Repository ownership acceptance and the operator's initial organization
assignment check for incoming issue reservations under the existing policy
lease. Publication clears the reservation in the same transaction that installs
the issue. A reserved issue therefore cannot cross an ownership change while
recovery is pending.

Expiry and cancellation:

- The destination gives staged work a rolling idle deadline.
- When a prepared transfer expires, the destination asks the source to record a
  cancellation for that exact reservation.
- A source that already committed reports its publication decision instead, and
  keeps its recovery obligation.
- A cancelled transfer releases the ownership fence and keeps a compact replay
  decision. It prunes one private frame at a time.
- The attachment sweeper removes only destination objects sealed by that
  cancellation, after the active-copy grace period.

Redirects:

- The issue detail route follows durable move decisions to the current issue.
- Each Repository Cell reads the live issue and its move decision in one
  snapshot.
- The route rechecks the original and every traversed repository grant before
  disclosing the final published location.
- The browser keeps the comment anchor from the original URL.

### Browser workflow

- The browser HTTP workflow checks both repository grants and the shared owner.
- It reserves and verifies attachment copies before preparing.
- Preparation previews publication and its search projections in a rolled-back
  transaction.
- Approval and retirement run under the policy leases used for repository
  ownership changes.
- The source refuses captures with repository-local relationships that need a
  different publication format.
- Organization Project placements follow the durable source address across
  moves.

## Projects

### Repository projects and sub-issues

`cells/repository/projects/` owns repository-scoped project definitions, typed
issue/PR memberships, draft items, planning fields, saved views and issue parent
edges. All records live in the existing native Repository Cell.

Fresh repository initialization installs `projects/schema.sql`. Existing
repositories need `cells prepare-projects` after all serving peers are updated.
See [Preparation](#preparation).

Access:

- Repository Read permits project reads. Write permits project, item and parent
  commands.
- Repository archival rejects fresh changes.
- Projects inherit the repository ACL, including individual and SSO group
  grants. They create no organization or team authority.
- Project archival keeps memberships, permits settings changes and reopening,
  and rejects item changes.
- Public handlers recheck current catalog membership after native reads.
- Mutation headers keep the shared stable-repository binding.

Commands:

- `projects/commands` and `projects/cancel` accept the same
  `{request_id, command}`.
- The native transaction commits domain changes, discussion activity and a
  permanent issuer/subject/payload-bound decision together.
- A rejection rolls back domain work before its decision is recorded.
- Cancellation either recovers that decision or fences an unapplied command.
- Immutable JSON and body-limit rejections use the existing proven-rejection
  response marker. Authority and transport failures stay unproven.

Browser submissions:

- Before sending, an uncertain browser submission saves its account, repository
  UUID, payload and UUID in per-tab session storage.
- It warns before unload. Only retry or cancellation is allowed until it
  resolves.
- Reload restores that exact intent after matching its account.
- A storage failure blocks a new submission.
- Closing the tab ends this browser checkpoint.
- Unsubmitted item, creation, settings and planning-property drafts save their
  complete editable fields and original revisions. Each is a separate record
  bound to account, authority, project and item.
- Workspace controls resume, export or explicitly discard these drafts.
- Rejected and cancelled submissions keep their drafts. Applied decisions clear
  only the exact captured draft, including after reload.
- A storage failure leaves current text available. It blocks a new submission
  until checkpointing succeeds.
- Conflicting settings and item drafts keep the version on which editing
  started.

Limits and templates:

- Built-in templates seed workflows, typed fields, and table, board and roadmap
  views.
- Repository templates copy definitions. They do not copy issue/PR memberships.
- Definitions allow 12 workflow statuses, 12 views and 20 text, number, date or
  select fields, bounded to 64 KiB.
- Items allow 24 KiB, including their draft body and field values.
- Existing field types stay fixed while items exist. Select options can expand.
- Removing an occupied workflow status is rejected.
- Each repository has at most 200 projects. Each project has at most 1,000
  items. Each discussion has at most 20 memberships.
- Project collections seek 20 UUIDs per page. Item pages seek 50 and bind later
  pages to the repository revision.
- Counts and rows share a native snapshot. Board counts cover the complete
  filtered project, even when rows are paginated.

Items and linked work:

- Project items reference canonical issues and PRs by kind and number.
- Native reads compose current title and state, the issue parent, direct-child
  progress and a bounded linked-work summary in the same transaction.
- Title search for adding work uses the existing discussion index. `#number`
  uses indexed point reads.
- Planning status is independent of issue state and PR merge readiness.
- Draft-to-issue conversion, project attachment and optional parent assignment
  commit atomically. A failed attachment leaves neither an orphan issue nor a
  lost draft.

Sub-issues:

- A sub-issue has one versioned parent. A parent has at most 100 direct
  children. The tree has at most 16 levels.
- Reparenting checks ancestors and a bounded subtree before changing either
  edge.
- Removing a parent keeps its version tombstone. Delayed edits cannot replace a
  newer relationship.
- Parent activity appears in both issue timelines.
- Creating a sub-issue from its parent is one native transaction.
- Child progress reads canonical issue states. It updates immediately when
  children close or reopen.
- Triage can manage these relationships in the repository. Project mutations
  require Write access.

Sibling order:

- The parent keeps its explicit sibling priorities in a bounded native document.
- Reads join the live parent edges with issue titles and states in one query.
- Reparenting removes the old priority and appends to the new parent's saved
  order in the same transaction.
- The hierarchy route accepts `limit=1…100`. It includes an opaque
  `order_token` when a limit is supplied.
- The existing `after` cursor continues from the named child in the current
  order.
- Reordering binds the exact sibling list and the two direct children to a
  permanent command receipt. A stale order is rejected. Replay returns the
  saved decision.
- Existing hierarchy records use issue-number order until the parent is
  customized.
- This change needs coordinated peers and UI. It needs no new schema
  preparation.

This is repository project management. Organization projects have the
independent authority described below. Project-specific ACLs, workflow
automation and analytics are outside this slice.

### Shared organization projects

`cells/organization/projects/` owns cross-repository planning inside the native
Organization Cell. The organization Projects workspace is
`/-/organizations/{uuid}/projects`.

Fresh private organization bootstrap installs `projects/schema.sql`. Update
peers, then prepare an existing organization with
`cells prepare-organization-projects` through the private mTLS listener before
serving the feature. See [Preparation](#preparation).

Access:

- Active organization members can read and create projects.
- Owners, and the creator in their current membership incarnation, manage a
  project. Leaving and rejoining does not revive creator authority.
- Project leads are planning metadata, not grants.
- Archival keeps all data. It rejects item, link and planning writes until the
  project is reopened.
- Repository projects keep their existing ownership and atomic local issue
  creation and conversion. No implicit migration or ownership inference occurs.

Public API under `/api/organizations/{id}/projects`:

| Route | Purpose |
|---|---|
| `/api/organizations/{id}/projects` | Bounded project pages |
| `/{project}` | Metadata and accessible repository links |
| `/{project}/items` | Planning rows and counts, with status, priority and repository filters and version-checked paging |
| `/{project}/candidates?repository=UUID&q=QUERY` | Search authorized linked source work |
| `/{project}/history` | Item history, see [Project item revisions and history](#project-item-revisions-and-history) |
| POST `/commands`, `/cancel` | Commands, with the same `{request_id,command}` body |

- Both project item routes accept an optional `priority` from `0` (No priority)
  through `4` (Low). The filter uses the stored planning priority before counts
  and pagination.
- Saved views can include a default priority. Filtering uses the existing item
  records and needs no schema preparation beyond project setup.
- Linked repository metadata includes `can_create_issue` for current Write
  grants in the organization. The command revalidates this grant before
  publishing.
- Commands are `create`, `edit`, `planning`, `repository`, `item`,
  `create_issue` and `remove`.
- Project definitions, properties and links carry the captured project version.
- Item commands carry their own row revision, with zero for a new item.
- An item's linked source identity is fixed.
- A repository with retained project items cannot be unlinked.

Linked work and redaction:

- Repository links and work references use stable UUIDs. Source kind and number
  are stored only in that project.
- They never copy titles, source state, assignees or private identities.
- Source metadata is read in bounded repository snapshots, then enriched through
  the existing assignee boundary.
- Current repository grants are checked after enrichment. Organization access
  and version are checked again before rows return.
- An inaccessible source shows only a redacted project row, with no source UUID,
  name, number, title or body.
- Project counts describe planning membership, including redacted rows. They
  make no source-access or merge claims.
- There is no distributed transaction or grant inheritance between Cells.

Moved issues:

- When a stored issue has moved, the project row reads and shows its current
  published work through the issue redirect chain.
- It rechecks the original and intermediate grants as well as the final
  repository grant.
- The row's planning item and `source_repository` keep the stored address. Edits
  therefore use the same item ID, revision and history.
- New placements still need a live source.
- The repository filter and its counts use the published location. The filter
  picker includes readable destinations, even outside the Project's linked
  repository list.
- Filtered pages batch location reads by Repository Cell. They recheck revisions
  and grants before returning counts or a cursor.

Adding issues:

- When a manager adds an issue, admission resolves the Project's saved
  placements and any still-pending issue publications through their durable
  receipts.
- The Organization Cell checks the observed Project version before recording the
  result. A stale comparison can retry the same request.
- Adding an equivalent address returns the existing placement outcome. It does
  not expose restricted source addresses or replace the item's fields.

Creating issues with `create_issue`:

- The Organization Cell reserves a new item or a saved draft under the actor and
  payload digest.
- Conversion includes `draft_version` and reserves that revision against edits
  and removal.
- A committed issue replaces the draft in place and advances its revision. A
  rejected or cancelled publication leaves the saved draft in place.
- The reservation pins the linked repository and ownership epoch.
- The Repository Cell commits the issue, the optional issue type and a separate
  publication receipt in one transaction.
- Replaying or cancelling the browser request first recovers that receipt.
- A committed issue can be linked after source access changes. A fresh
  publication needs live Project management and repository Write access.
- Project archival, source unlinking, and changes that invalidate reserved
  planning fields wait for the interrupted submission to settle.
- A project can have four pending issue submissions.
- After five minutes, a durable Organization Cell alarm recovers an existing
  source receipt or fences an unstarted issue submission. It holds the reserved
  request digest and repository UUID. It keeps no draft text or browser
  credentials.
- The alarm retries an unreachable source. It processes other due submissions
  between attempts.

Decisions:

- Permanent actor/payload-bound decisions serialize execution, rejection and
  cancellation.
- Identical retries recover the original minimal result, even after source or
  organization access changes.
- A former organization member can cancel only their own submission.
- A changed payload conflicts.
- Source-access proof is not part of the submission digest. It never replaces
  native organization authorization.
- Failed domain changes roll back before a terminal decision commits.

Limits and scope:

- An organization holds at most 200 projects. A project links 20 repositories
  and holds 5,000 items.
- Lists seek 30 UUIDs. Item pages seek 50, with exact planning counts.
- Definitions reuse validated repository project fields and workflows.
- Shared saved views support layouts, planning-status and priority filters.
- Source title and state predicates, custom templates and draft-to-source
  conversion stay local to repository projects.
- Workflow automation and personal or cross-organization project discovery are
  separate features.

The model follows
[GitHub's project ownership and linked-work structure](https://docs.github.com/en/issues/planning-and-tracking-with-projects/learning-about-projects/about-projects)
and [Linear's project overview and planning properties](https://linear.app/docs/projects).
Native and HTTP tests live with both project owners. Browser interaction,
recovery, theme and accessibility tests live in
`tests/browser/project-workspaces.e2e.ts` and `tests/browser/projects.e2e.ts`
under `packages/ui/`.

### Project item revisions and history

`cells/planning/` owns shared item revision tombstones and append-only history.
Each project owner performs authorization and domain validation.

- Fresh Cells initialize format 2.
- Existing Cells need the private project preparation. Ordinary serving never
  installs its DDL or reads an older format.
- The private organization status command is `cells organization-projects-status
--organization UUID --actor OWNER_UUID`. Status reports outdated, migrating
  with copied count and revision, or ready.
- Update all peers and the UI together.

Revisions:

- Item create uses revision zero. Edit, removal and draft conversion use the
  item row's revision.
- The native transaction advances both that item revision and the project
  collection revision.
- Two different items can change independently.
- A stale edit of the same item returns a permanent `item_conflict` decision. It
  contains only the project and item UUID and the current item revision.
- Tombstones stop a delayed create or edit from resurrecting a removed item.
- Definitions, links and planning properties keep project-version comparison.
  Collection paging stays checked.
- Stored submission receipts keep their original payload and decision.
  Preparation does not rewrite them.

History:

- A successful project change appends the actor, target, time, collection
  revision and previous and new planning values in the same domain transaction.
- Field paths use JSON Pointer escaping. Each custom value has its own path.
- Rejections, cancellations and identical replays append no changes.
- Preparation seeds revision one for existing items. It does not fabricate past
  actors or history.

Bulk field edits:

- Bulk field edits use the same item mutation inside one savepoint.
- One conflict rolls back every item change, revision and history entry.
- The outer Project submission transaction records the terminal result for exact
  replay.
- Organization Projects resolve the selected placement IDs to their stored
  sources. They check current repository access before the write.
- The browser records an inverse edit in the submission journal. It uses the
  next item revisions for Undo.

History API:

- Both project APIs expose `/{project}/history`.
- The default order is newest first. Use `before=REVISION` for older UI entries,
  or `after=REVISION` for ascending worker consumption. A request cannot use
  both.
- Each page has ten entries and an exclusive next cursor.
- Immutable entries stay stable during concurrent appends.
- Reads still need current project authority, final membership checks and
  independent source grants.
- Public actors contain account IDs, recorded names and public profiles. They
  never contain qualified authentication claims.
- History shows the public account ID when an organization actor has no public
  name.
- Organization history redacts inaccessible source IDs and subjects. Planning
  fields stay project-owned.
- The browser History tab and same-item comparison reuse the shared shadcn
  controls.

## Preparation

Upgrades that change a stored format need an explicit preparation step. This
section explains the shared pattern once. The tables list every preparation.
Short notes per preparation follow.

### How preparation works

- Fresh Cells initialize the current format. Only existing Cells need
  preparation.
- Update all serving peers, and the embedded UI where it changed, before
  preparing. Mixed-version serving is unsupported.
- Commands contact the running server's private mTLS management listener.
- Prepare before reopening public traffic.
- Serving never installs DDL, never prepares implicitly and never falls back to
  an old reader.
- Until preparation finishes, affected reads and writes fail closed. The notes
  below name the error each preparation returns.
- Work runs in small bounded frames. Each frame commits its progress in the same
  transaction as its writes.
- Interrupted preparation resumes from the persisted progress.
- Canonical records, stored command replies and transport receipts keep their
  formats unless a row below says otherwise.

Admission: private initialization and preparation frames share the bounded
application admission pool. Background Git indexing uses separate maintenance
slots, so a long rebuild cannot prevent preparation of another Cell.
Application saturation or shutdown rejects an operator frame before dispatch.
Status reads stay available for diagnosis.

Search rebuilds: `cells rebuild-search` explicitly installs or rebuilds the
derived discussion schema from existing native records. It never recreates
domain data.

- Eight records per command bound the work.
- Persisted generation, phase, cursor and version allow restart and resume.
  They stop duplicate steps from advancing twice.
- Indexed lists and fresh mutations return unavailable until preparation
  finishes. Identical recorded command replays and detail reads stay available.
- Readiness stays unavailable until every repository's index is ready.
- Run preparation before admitting public traffic after upgrading an existing
  native deployment.
- Existing older indexes report `outdated` with their generation and format.
  Unknown formats fail.
- A new index generation invalidates cursors issued before it.

### Preparation commands

| Command | What it prepares | Format/version | Notes |
|---|---|---|---|
| `cells initialize-directory` | Directory schema | Directory format 2 | Run before exposing profiles or author-enriched responses. Repeating verifies the schema. See [Directory](#directory). |
| `cells migrate-directory` | Directory format 1 data | Directory format 1 to 2 | Bounded transactions. Required before bootstrap can register accounts. |
| `cells directory-status` | Status only | outdated, migrating, ready | Uses the shared `DirectoryState`. |
| `cells bootstrap-organization` | A fresh Directory and Organization Cell | Organization schema 3 | See [Organization authority](#organization-authority). |
| `cells prepare-organization-teams` | Team relations and membership incarnations | Frames of eight | Required before organization projects on older organizations. |
| `cells prepare-organization-projects` | Organization project relations and item revisions | Item revision format 2, frames of 64 | Prepare teams first. |
| `cells organization-projects-status --organization UUID --actor OWNER_UUID` | Status only | outdated, migrating, ready | Migrating reports copied count and revision. |
| `cells prepare-projects` | Repository project and parent relations and item revisions | Item revision format 2, frames of 64 | |
| `cells prepare-agent-state --owner OWNER --name NAME` | Private Agent queue | Format 1 | Private route `agent-state`. Run before enabling a profile. |
| `cells prepare-issue-state` | Issue lifecycle rows, plus issue state, bulk and pin decisions | Decision format 2, frames of eight | Private route `issue-state`. |
| `cells prepare-pull-state` | Pull lifecycle rows, plus pull state and bulk decisions | Decision format 2, frames of eight | Private route `pull-state`. |
| `cells prepare-review-state` | Empty review dismissal relation | Version zero | Private route `review-state`. |
| `cells prepare-projection-state` | Git browse projection | Format 2, batches of 256 keys | Discards and repopulates the derived projection. |
| `cells assignment-inventory`, `cells migrate-assignments`, then `cells rebuild-search` | Repository assignments | Assignment format 2 | Needs an operator mapping file. See [Assignment preparation](#assignment-preparation). |
| `cells rebuild-search --owner OWNER --name REPO` | Derived discussion index | Formats 2 to 21 | See the next table. |
| `cells prepare-file-commands` | Browser file command ledger | | See [Browser file command persistence](#browser-file-command-persistence). |
| `cells prepare-release-assets` | Release asset request ledger | | See [Release asset recovery](docs/repository-apis.md#recover-uploads-and-prepare-existing-release-asset-ledgers). |
| `cells prepare-organization-membership` | Organization membership sources | Frames of eight | Prepare teams first. See [Membership source preparation](#membership-source-preparation). |
| `cells prepare-security-audit` | Directory security audit sink | | See [Account security event persistence](#account-security-event-persistence). |
| `cells prepare-deploy-audit` | Repository deploy-token ledger with security event delivery | Format 2 | Scope to the repository UUID. |

Discussion index formats prepared by `cells rebuild-search`:

| Format | Adds | Notes |
|---|---|---|
| 2 | Bounded milestone catalog and one assignment projection per discussion | Milestone titles rebuild eight at a time. |
| 3 | One 32-byte qualified-author digest per discussion, with an indexed lookup | Rebuilds format-1/2 indexes. |
| 5 | Assignee `name` and folded `name_key` | A format-4 index is rejected until prepared. |
| 6 | Qualified reviewer projections | Reviewer, review-history and request-source phases. |
| 7 | Commenter identity projections | Covers five canonical tables. |
| 8 | Indexed text for comments, reviews, threads and replies | Retires the author-name column. |
| 9 | Latest-review number and request key per reviewer row | Replaces the reviewer table. |
| 10 | Ordered conversation reference index | The `conversation` phase. |
| 11 | Per-PR outstanding-review-request counter | Counts do not establish merge eligibility. |
| 12 | `discussion_index_pull_sources` for review status filters | |
| 13 | Reverse index of closing references in PR descriptions | No closure events from history. |
| 14 | Pending team review request rows | |
| 15 | Sparse conversation lock projection | Format-14 indexes add only lock frames. |
| 16 | Sparse issue type assignment index | Format-15 indexes copy only assignments. |
| 17 | One commit check summary per commit with CI reports | Format-16 indexes backfill summaries. |
| 18 | Search membership for active merge queue entries | Format-17 indexes backfill admissions. |
| 19 | Active issue dependency edges | Copies eight forward edges per batch. |
| 20 | Issue totals and ordering by state | Copies up to 64 headers per batch. |
| 21 | Incremental issue comment and reaction counts | Ready format-20 indexes replace comment triggers in one transaction. |

Repository assignment format 2 and discussion index format 21 both require
explicit preparation. Other canonical records keep their formats.

### Preparation details

**Issue lifecycle (`cells prepare-issue-state`).**
`cells/repository/issues/lifecycle/` owns one canonical SQL row per issue, with
a nullable close reason and time. Fresh Repository initialization creates it.
For each existing repository, run:

```sh
"$SERVER" --config /secure/server.toml cells prepare-issue-state --owner OWNER --name REPO
```

- Private mTLS GET/POST `issue-state` status and preparation operations use
  versioned frames of eight issue/activity steps.
- Preparation keeps the exact issue record and immutable events.
- It recovers close time only from matching historical activity. Missing
  reasons stay unknown.
- SQL rows and the persisted issue/activity cursor commit together. Replay and
  restart resume the same frame.
- Missing or partial metadata returns public 503 `schema_upgrade_required`.
  Serving never installs DDL or guesses a missing row.
- PR-only queries without reason predicates stay independent.
- No discussion-index format change or rebuild is needed.

After preparation:

- State and reason changes, timestamps, milestone progress, typed activity,
  search revision and command receipts share the native SDK transaction and
  output gate.
- Existing issue command input digests with no reason, and the original record
  and outcome bytes, are kept for durable receipt replay.
- HTTP renders a causal detail read after the commit.
- Existing generic closure events stay immutable history. They continue to
  represent current PR closure. New issue closures carry their reason.
- Duplicate relationships are unfinished.
- Combined comment and state actions use
  [atomic discussion state actions](#atomic-discussion-state-actions).

**Pull lifecycle (`cells prepare-pull-state`).**

```sh
"$SERVER" --config /secure/server.toml cells prepare-pull-state --owner OWNER --name REPO
```

- Private mTLS GET/POST `pull-state` uses the same independently versioned
  status/frame contract as `issue-state`.
- The shared lifecycle preparation owner advances at most eight subject/activity
  steps per transaction.
- Fresh repositories initialize both metadata relations.
- Pull detail and list reads, and state and merge writers, fail with 503
  `schema_upgrade_required` until preparation finishes.
- `repository_pull_lifecycle` stores nullable close and merge-completion times.
- Canonical pull records, original command payloads and outcomes, and immutable
  events keep their formats.
- Preparation uses the latest direct state transition only when it agrees with
  canonical state. Missing or conflicting history stays null. Reservation and
  last-edit times cannot prove completion.
- SQL rows and the preparation cursor commit together. Native receipts replay
  the original outcome.
- Close, reopen and merge completion update lifecycle metadata in the same
  native transaction as the canonical pull, milestone progress and activity.
  Ordinary edits and exact merge retries keep it.
- No search-index format change or rebuild is required. Update all peers and
  embedded UI together.

**Discussion decisions (both lifecycle commands).** Issue preparation covers
issue state, bulk and pin ledgers. Pull preparation covers pull state and the
shared bulk ledger.

- Historical successful state, bulk and pin submissions convert to decision
  format 2 in bounded, restartable eight-record frames.
- Digests, keys and canonical result references stay identical. No
  discussion-index rebuild is required.
- Ordinary mutations for an unprepared kind return unavailable until
  preparation completes. Ordinary reads stay available.
- Historical decoding exists only in `submissions/preparation/`.
- Corrupt input aborts the current frame, including its progress.
- Rejections from before each feature's decision ledger were never permanently
  recorded and cannot be reconstructed.
- Drain requests, then update private peers and bundled UI together. Reload
  existing browser sessions, then prepare before resuming affected actions.
- Older transport receipts keep their original bytes and 24-hour expiry. They
  are not rewritten.
- Fresh repositories initialize all four kinds ready. Existing state format-2
  records need no rewrite.

**Review dismissals (`cells prepare-review-state`).**

```sh
"$SERVER" --config /secure/server.toml cells prepare-review-state --owner OWNER --name REPO
```

- Fresh repository initialization creates `repository_pull_review_dismissals`
  and its format marker.
- Existing repositories use the private mTLS GET/POST `review-state` route and
  version-zero preparation. Repeating it is a no-op.
- It installs an empty canonical relation, not a derived index or historical
  reader.
- Review details, conversation review entries and reviewer summaries fail with
  503 `schema_upgrade_required` until preparation completes.
- Other canonical review records, existing receipt bytes and the discussion
  index stay intact.
- Deploy all serving peers and embedded UI together before reopening traffic.
- Dismissal, exact-decision removal, review and PR version changes, immutable
  activity and the permanent recovery ledger share one native transaction and
  SDK output gate.
- SQL stores the complete reason under the existing body limit. Detail and
  conversation pages count it in their byte budget before admitting an entry,
  so large reasons stay paged and complete.
- Current catalog grants still supply capabilities. This does not implement
  native cross-Cell grant fencing or new team restrictions.

**Git browse projection (`cells prepare-projection-state`).** Update all peers,
then prepare each existing repository:

```sh
crab-server --config server.toml cells prepare-projection-state --owner OWNER --name NAME
```

- Private `GET /internal/repositories/{owner}/{name}/projection-state` exposes
  outdated, migrating or ready.
- POST advances the matching version by one batch of at most 256 full primary
  keys per transaction.
- A table is dropped only after its final batch leaves it empty. DROP on a
  populated table would run an unbounded implicit DELETE.
- Table progress and the independent frame revision survive process loss.
- This rebuild discards the previous Git browse projection. Ordinary background
  ingestion repopulates it from authenticated object storage.
- Git objects and refs, projects, issues, submissions and history are not
  migrated or removed.
- Ordinary requests never install this schema.
- Preparation can resume after process loss. It does not qualify a
  mixed-version fleet.
- Until preparation and rebuilding finish, derived browse consumers can report
  that preparation or indexing is required.
- Per-Cell management diagnostics include both project and projection
  preparation state.

**Organization teams (`cells prepare-organization-teams`).**

```sh
crab-server --config server.toml cells prepare-organization-teams \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

- Preparation installs the feature relations. It indexes membership
  incarnations in frames of eight.
- Progress is versioned and restartable. A failure rolls back transactionally.
- Existing membership versions, organization metadata and old receipts are kept.
- Serving never installs upgrade DDL.
- Fresh organization member changes and invitation acceptance fail closed until
  preparation completes. Ordinary organization reads and invitation declines
  stay available.

**Organization projects (`cells prepare-organization-projects`).**

```sh
crab-server --config server.toml cells prepare-organization-projects \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

- Organizations that predate team authority must prepare organization teams
  first.
- Preparation installs new relations and indexes. It seeds item revisions in
  restartable frames of 64 existing items.
- It is transactional and idempotent. It keeps organization metadata,
  memberships and other receipts. It never runs from a public read or write.
- Unprepared reads and commands fail closed with `schema_upgrade_required`.
- Deploy the new peer operation and audit-event contract together with the
  embedded UI. No mixed-version reader or fallback exists.

**Repository projects (`cells prepare-projects`).**

```sh
crab-server --config server.toml cells prepare-projects --owner OWNER --name NAME
```

- Preparation installs project and parent relations and indexes when absent. It
  seeds item revision format 2 in restartable frames of 64 existing items.
- It does not rewrite issues, PRs, assignments, discussion indexes or their
  receipts.
- Ordinary reads and commands return `schema_upgrade_required` until prepared.
- There is no serving-time DDL or historical-reader fallback.

**Format 2: milestones and assignments.**

- Milestone titles and states, and assignments, update inside the same native
  transaction as their canonical milestone commands and replay receipt.
- Renames invalidate query cursors without rewriting every assigned discussion.
- Older indexes make indexed reads and fresh mutations return unavailable.
  Running `cells rebuild-search` begins a new generation.
- Preparation clears old projections. It rebuilds milestone titles in batches of
  eight from their canonical KV catalog, then rebuilds issues and PRs with their
  assignments.
- Interrupted steps resume their persisted phase, cursor and version.
- Serving never installs these tables or falls back to old projections.
- Repository domain records and stored command replies keep their formats.

**Format 3: qualified authors.**

- Canonical issuer/subject pairs are encoded as a JSON tuple before hashing. The
  codec belongs to this index format.
- The canonical discussion row and its projection commit together.
- Canonical data and replay receipts stay unchanged.
- The Directory resolves author handles with `ResolveHandles` and
  `CompleteHandles`. Private bindings travel in native list inputs and are
  included in cursor fingerprints.
- There is no distributed snapshot across the Directory and repository Cell.
  Each query uses the identities it resolved and rechecks the durable repository
  grant after awaited reads.
- Update fleet peers together for the changed native list input and output and
  Directory operations.

**Format 5: assignee search.**

- Explicit rebuild starts with constant-default column additions.
  [SQLite stores those defaults without rewriting existing rows](https://sqlite.org/lang_altertable.html#alter_table_add_column).
- Existing bounded clear and reprojection phases fill the snapshots before
  indexed serving resumes.
- A format-4 index is rejected until preparation. There is no serving fallback
  or canonical record conversion.
- Interrupted rebuilds resume through the same CLI.
- Native list inputs add ordered public-name/account-ID bindings. List output
  adds `assigned_to_me`.
- The Repository read `AssigneeOptions` returns up to 20 unique historical
  actor snapshots plus truncation. Private peer applications must deploy together.
- HTTP resolves public handles and the current qualified account through
  the Directory reads `ResolveHandles` and `LookupAccounts`. Native SQL then
  applies IDs.
- Literal `actor/UUID` and wildcard terms need no Directory binding.
- Counts and cursors include resolved IDs. Names grant no authority.
- Menu presentation merges current members and optional public profiles. It
  then rechecks durable repository membership.
- Canonical assignment format 2 and Directory format 2 are unchanged.

**Format 6: reviewer search.**

- Each PR/identity row records whether a review was submitted and whether a
  direct request is still pending.
- The canonical review and request commands update that row in their native
  transaction, after permanent submission replay checks.
- A commented review counts as review participation and fulfills a pending
  request.
- Cancelling a request keeps submitted participation. Retrying an old review
  cannot fulfill a newer request.
- Reviewer rows reference canonical PRs, not disposable index documents.
  Ordinary text and label projection refreshes keep the relationships.
- Explicit rebuild adds bounded reviewer clearing, SQL review-history paging and
  KV request-source paging. SQL paging
  [seeks by the composite primary key](https://www.sqlite.org/rowvalue.html#scrolling_window_queries).
- A separate typed source cursor persists the composite review key or the
  exclusive KV bound.
- Both phases process at most eight source records per transaction. Unrelated
  pull metadata also advances the request cursor.
- Reads stay unavailable until all sources complete.
- Domain records, versions, request history, receipts and public submission
  mappings are unchanged.
- Older indexes require `cells rebuild-search`. Fresh repositories initialize
  the current index format.
- Native list output adds `review_requested_from_me`.
- Author, reviewer and commenter names now share one ordered `people` binding
  collection, one Directory snapshot, digest encoding and validation. Public
  HTTP cannot supply bindings.
- Update peers together. There is no old list-shape reader or source-scan
  fallback.

**Format 7: commenter search.**

- One qualified-identity projection exists per conversation comment, submitted
  review, inline thread or reply.
- Empty-body approvals count as submitted participation. Opening a discussion or
  requesting a review alone does not.
- Canonical commands project only after submission replay, in their native
  transaction.
- Source keys tell equal child numbers apart across issues, PRs, threads and
  contribution types.
- Canonical deletion triggers remove only that source, including thread/reply
  and discussion cascades.
- Projection rows survive ordinary discussion document replacement.
- Clearing and source scanning each process at most eight records per
  transaction.
- A persisted source/composite-key cursor resumes across all five canonical
  tables. The final phase completes only after every source.
- No canonical records, versions, assignment formats or public submission
  records change.
- Upgrade and drain all peers together for the unified private people-binding
  input. There is no old-input decoder or serving-time scan.
- `commenter:username` and `commenter:@me` use current qualified identities and
  public username completion.
- Mentions and `involves` still need their mention relationship model.

**Format 8: discussion text search.**

- Text rows reference their contribution identity through a composite foreign
  key. Canonical source deletion cascades through both projections.
- INSERT/UPDATE/DELETE triggers enqueue text IDs. Native flush deletes old FTS
  tokens and inserts the current body in the same domain transaction.
- No virtual-table writes run from untrusted SQLite triggers.
- Fresh writes process one contribution. Rebuilding processes eight.
- Dirty-ID fanout is capped at 128 per normal mutation. Overflow rolls the whole
  mutation back.
- Default text searches cover title, body and comments.
- Recorded author names are no longer indexed as free text. Use `author:` for
  identity search.
- The `in:` qualifier selects title, body, comments or comma-separated
  combinations. Repeated selectors in one conjunction combine. An explicitly
  scoped inner group overrides its enclosing text fields.
- Field scopes survive facet and state navigation.
- Negate text terms to exclude words. Negated field directives are rejected.
- Header clearing uses its existing eight-document frames. A separate
  preparation frame recreates the empty header/FTS tables without the retired
  author-name column.
- Contribution clearing and rebuilding use the same bounded source cursor as
  format 7. They flush FTS in each frame.
- All canonical data and public submissions keep their formats.
- Both FTS indexes pass integrity checks before readiness.
- Upgrade and drain peers together. Indexed traffic stays unavailable until
  preparation finishes.

**Format 9: reviewer status.**

- Each qualified reviewer row gains a latest-review number and an optional
  canonical request key.
- Fresh review creation and request changes update these references in their
  native transaction, after replay checks.
- The latest decisive review stays in the canonical decision table. Comments do
  not overwrite it.
- `ListReviewers` returns bounded participant pages, including uninvited
  commenters, with point joins to their canonical sources. Deploy matching
  native peers and UI.
- The existing reviewer clear phase removes eight rows per frame. It then
  replaces the empty derived table with the new constrained shape. This avoids
  the full-table constraint validation of ALTER ADD COLUMN.
- Review and request phases rebuild eight source records at a time. They keep
  canonical records, source IDs, versions and receipts.
- Reads and new writes fail closed until preparation completes.
- Interrupted frames use the existing generation/version cursor. No
  serving-time rebuild or old reader is supplied.

**Format 10: conversation timeline.**

- The ordered reference index covers canonical issue comments, PR comments,
  submitted reviews and compact activity.
- A contribution is one editable card. Its immutable activity snapshots and the
  opening event do not duplicate cards or the root description.
- Inline thread and reply events stay compact links.
- Relationship events keep the same identity in both subjects.
- New contributions and lifecycle events project in their native transaction.
- Canonical bodies and timestamps are unchanged. Order uses creation time,
  source kind and number, including historical clock rollback.
- The `conversation` phase clears and scans at most eight references per frame,
  with durable source/composite-key cursors.
- It includes historical SQL comments that predate activity collection.
- Restart resumes preparation. Missing or building indexes fail closed.
- No implicit schema installation or alternate reader runs while serving.
- Canonical records, versions, public submissions and receipts need no
  conversion.
- Drain and upgrade peers together for the new native read and the public
  activity actor DTO.
- Cursors bind subject and index generation. A rebuild invalidates earlier
  conversation cursors.

**Format 11: outstanding review requests.**

- Reviewer projection insert/update/delete triggers maintain the per-PR counter
  in the source transaction.
- Lists combine its indexed point read with bounded canonical review decisions
  and current-head status/check catalogs. They never scan the participant
  history.
- Bounded clearing removes each pull's aggregate before its reviewer rows, then
  replays canonical sources. PR records and original reviews and requests stay
  unchanged.
- Native tests cover format-10 preparation, repeated rebuild and request
  fulfillment and cancellation.
- The API captures selected refs once. It verifies PR versions in the native
  summary read and reports a missing head explicitly.
- Merged PRs keep their recorded source head after deletion.
- These counts do not establish merge eligibility.

**Format 12: review status search.**

- `discussion_index_pull_sources` is a derived relation. It holds base and head
  refs and the completed merge's recorded source head.
- Run the existing private `cells rebuild-search --owner OWNER --name REPO` for
  each repository before reopening list traffic.
- Missing preparation returns 503 `discussion_index_unavailable`. Request
  handlers never install its schema.
- The bounded rebuild decodes completed merges through their native binary
  codec. It keeps canonical records and permanent submission ledgers.
- Native transport receipts continue their existing bounded append and pruning
  lifecycle.
- Required and approved filters validate a captured source token against the
  ready immutable Git ref epoch.
- Counts and page rows share one native read.
- Filtered rollups reuse that epoch and reject source-version changes. Cursors
  also bind source identity and effective branch rules.
- HTTP schedules the existing bounded reconciliation. It returns
  `review_index_pending` when refs are not ready.
- No-review and changes-requested predicates use canonical active decisions.
  They need no ref projection.
- New commits invalidate approval freshness. They do not resolve another
  reviewer's requested changes. List summaries and protected merge checks share
  this rule.
- Deploy serving peers and embedded UI together. Private search inputs carry
  optional captured source context. Private rollup inputs carry a source token.
- There is no old-input decoder, canonical review migration, new environment
  option, dependency override or implicit preparation.

**Format 13: closing references.**

- The derived reverse index covers closing references in pull request
  descriptions.
- Use `cells rebuild-search --owner OWNER --name REPO` on each existing
  repository before opening traffic.
- The bounded Pulls phase indexes existing descriptions and any completed merge
  snapshots.
- Canonical description, manual link, lifecycle and receipt records keep their
  formats.
- Historical merges do not generate closure events during the rebuild.

**Format 14: team review search.**

- Pending team request rows join each PR search document. Rebuild with
  `cells rebuild-search` on existing repositories before serving the new format.
- The existing bounded PR phase reads current request records. It reconstructs
  membership-independent rows.
- Request creation, cancellation and fulfillment refresh the projection within
  the same native transaction.
- The HTTP layer resolves visible teams and active membership before filtering.
  Those bindings join the cursor digest and are checked again before the
  response returns.

**Format 15: conversation lock search.**

- The sparse projection covers canonical issue and PR lock records.
- Update serving peers together and run the existing
  `cells rebuild-search --owner OWNER --name REPO` command.
- Ready format-14 indexes install the new table and copy lock records in bounded
  issue and pull frames. They keep their other projections and revision.
- Repositories on earlier formats use the full existing rebuild before the lock
  frames.
- Interrupted preparation resumes against the recorded phase and position.
- Lock writes publish their state, index row and activity in one Repository Cell
  transaction.
- Posting and search evaluate expiry from the Cell clock. There is no background
  expiry write.
- Lock-filtered cursors expire at the earliest future lock deadline. They bind
  the repository archive state.

**Format 16: issue type search.**

- The sparse index covers issue type assignments.
- Update serving peers together and run
  `cells rebuild-search --owner OWNER --name REPO` on existing repositories.
- For ready format-15 indexes, this copies only existing assignments in bounded
  batches. It keeps the text and other metadata indexes.
- Older indexes follow their existing preparation paths.
- The server serves indexed traffic after preparation reaches the ready state.
- Assignment writes update the filter index and the search revision in the same
  Repository Cell transaction.
- Filtered requests bind enabled type IDs from the organization, the definition
  version and the repository's ownership epoch.

**Format 17: commit check summaries.**

- There is one summary per commit with CI reports.
- Update serving peers together and run
  `cells rebuild-search --owner OWNER --name REPO` on existing repositories.
- A ready format-16 repository keeps its discussion rows. It backfills summaries
  in bounded commit batches.
- CI reports can still commit while the backfill runs. Fresh reports and their
  summary commit together, including reports whose commit sorts before the
  backfill cursor.
- The summary revision advances when totals change. It binds check-status search
  continuations to their CI results.

**Format 18: merge queue search.**

- Search membership covers active merge queue entries.
- Update serving peers together and run `cells rebuild-search --owner
OWNER --name REPO` on existing repositories.
- A ready format-17 repository keeps its existing projections. It backfills live
  queue admissions in bounded batches.
- Queue membership and the discussion search revision change in the same
  Repository Cell transaction as entry or removal.

**Issue search upgrades through format 21**

Update serving peers together. Run `cells rebuild-search --owner OWNER --name REPO`
for each existing repository before serving discussion searches and writes.
The command resumes interrupted preparation. A ready format-19 index keeps
its text and dependency projections. Preparation copies issue headers in
number order and installs the new comment triggers. A ready format-20 index
already has the header projection and needs only the trigger change.

### Assignment preparation

Repository assignment format 2 stores stable Directory account IDs with
explicit display-name snapshots.

- Public responses expose `id`, `name` and an optional public `profile`. HTTP
  edits accept `assignee_ids`.
- Candidate resolution registers missing qualified accounts. It does not invent
  profiles or grant access.
- Historical assignees keep their snapshots after membership removal. Chosen
  public profiles supply current names and stable profile links.
- Empty selections need no Directory read. Nonempty selections and assignment
  choices require the explicitly prepared Directory.

Before exposing an existing repository after upgrade, run:

```sh
crab-server --config server.toml cells assignment-inventory --owner OWNER --name REPO
crab-server --config server.toml cells migrate-assignments --owner OWNER --name REPO --mappings-file assignments.jsonl
crab-server --config server.toml cells rebuild-search --owner OWNER --name REPO
```

Inventory streams bounded pages from the private mTLS listener. For each
nonempty source assignment record, the operator supplies one JSON Lines
mapping. Order the lines by issue number, then pull number.

Bare stored subjects do not prove a historical issuer. Do not derive the issuer
from a current provider, name, repository owner or author.

Each line has this shape, with an explicit mapping for every original subject:

```json
{"target":{"kind":"issue","number":1},"version":3,"mappings":[{"subject":"old-subject","identity":{"issuer":"https://identity.example","subject":"account-subject"},"name":"Recorded name"}]}
```

Mapping file rules:

- Empty records need no mapping. Omit `--mappings-file` if all are empty.
- Mapping lines are bounded to 1 MiB and read incrementally.
- After an interruption, rerun the same command and file. The CLI skips records
  already converted and resumes at the native cursor.
- A stale frame or record version is a recorded conflict. Retrying its native
  request keeps the decision, even after migration completes.
- Missing or extra mappings, duplicate actors and invalid identities fail the
  current frame. Correct the file and resume. Committed earlier frames remain.
- Qualified account registration is idempotent and grants nothing.
- A failed repository frame can leave unused private account IDs, because
  Directory and Repository transactions are independent.

Conversion:

- Eight discussions per native transaction bound conversion. Progress and
  canonical SQL commit together.
- Normal repository operations fail closed while format 1 is present. Private
  inventory and migration, and startup control reads, stay available.
- The first frame renames the assignment column and converts its values in
  place. Old application writes fail. Peers must still drain and update
  together.
- As documented by [SQLite](https://www.sqlite.org/lang_altertable.html),
  renames only edit schema text. Conversion never drops a column or rewrites
  whole discussion tables.
- The empty canonical count encoding also keeps the existing SQL default.
- Completion keeps record versions, content and submissions. It requires an
  explicit search rebuild.
- Format 4 renames its actor lookup column. It clears and repopulates entries
  through its existing bounded phases.
- Serving never decodes the retired subject format or rebuilds the index
  implicitly.
- Readiness requires both assignment preparation and search preparation.
- No dependency versions or storage grants change in this upgrade.

## Fleet lifecycle

Cellar owns routing, leases, activation, replication, recovery and eviction.

![A node verifies all repository Cells, then serves. Normal termination uses Preserve and restarts at the same address. Scale-down uses Handoff, releases ownership and waits for a running successor.](../diagram/crab-server/cellar-lifecycle.svg)

### Peer transport

- Cellar's signed peer HTTP and upgrade streams go to Crab's private mTLS
  listener. Cellar writes `http` addresses, and the clients in
  [`peer`](src/peer/mod.rs) send such requests over TLS all the same.
- A failed TLS handshake counts as a failure to connect. This keeps Cellar's
  distinction between safe connect retries and ambiguous execution failures.
- Raw native peer listeners bind only to loopback. The private listener relays
  the requests for Cellar to them.
- Every server and peer socket sends small writes at once
  (`peer::send_promptly`). Without it, Linux delays the end of a message by 40 ms.
- A logical node's identity follows its advertised peer address. Hosts can
  therefore share a fleet TLS certificate without sharing a node identity.
- `failure_zone` maps to the native Cellar region.

### Start and serve

A node answers Cellar's peer requests from the first moment of its start
([`while_opening`](src/peer/mod.rs)). Another node may need its copy of a log to
recover. If nodes that crashed together answered only after their own recovery, they
would wait for each other, and none could start.

It then verifies every repository Cell before it serves public traffic. See
[Startup verification](#startup-verification). After a crash, both steps wait up to
30 seconds for the leases of nodes that no longer run.

### Native domain liveness

Private `/healthz` uses captured Cellar `HostServices::is_closed`, shared with the
native metrics owner. It performs no storage/readiness probes. Admission closure
can be temporary and does not establish domain failure. An unexpected closed
domain or generic error cancellation is unhealthy; accepted Preserve/Handoff
requests remain live only while the actual domain stays open. Signal-registration
errors propagate instead of claiming a graceful stop.

`healthcheck --liveness` and the chart's exec liveness probe observe this state.
Startup/readiness and termination grace remain unchanged. Public SDK-domain tests
can demonstrate health failure while entered blocking work delays join; this does
not establish exact-candidate held-work, partition/fencing, or a 120-second recovery bound.
Cellar driver cleanup before domain closure and process runtime drop with entered
blocking work remain outside that domain-only observation.

When Cellar reports a fence after joining the node, Crab Server allows 15 seconds
for remaining cleanup. A stalled provider can otherwise keep the process alive
until Kubernetes initiates a restart. This budget starts after the join and does
not bound total recovery time. Graceful shutdown and handoff retain 110 seconds.

### Stop: Preserve or Handoff

| Mode | Trigger | Effect |
|---|---|---|
| Cellar `Preserve` | Normal termination | The node restarts at the same address. |
| Cellar `Handoff` | Private `POST /internal/cells/v1/scale-down` | The node releases ownership and waits for a successor. |

- The scale-down HTTP 202 acknowledges the drain request. It does not prove
  completion.
- Keep a successor running during scale-down. The last node must use normal
  termination instead.
- Public work drains before the native node. Private transport stays available
  until native shutdown finishes.
- An incomplete drain produces an error.
- Handoff budgets are in [Time budgets](#time-budgets).

A successful process exit requires completed ingress, application, Cell, log
and local-durability phases, with no pending work and no elapsed deadline.
Repository initialization uses the same proof before it publishes readiness or
deletes its temporary local evidence. A clean-reload certificate is optional. A
complete stop without one uses normal recovery. Explicit handoff never prepares
one.

### Metrics

- Native event metrics and process resource samples are exported next to Crab
  HTTP metrics.
- [Crab Agent metrics](deploy/operations.md#monitor-crab-agent) count new
  gateway requests and worker checkpoints locally. A restart resets them.
- Native owned, resident and restoring Cell counts, ownership confirmation,
  memory pressure, shedding and native drain state come from the SDK's live
  load.
- These management metrics issue no Cell queries. They stay inspectable while a
  repository is restoring or its request path is unavailable.

### Memory and CPU

- Resident Cells are bounded by resource-derived admission and the SDK memory
  pressure policy. The policy uses the effective host or cgroup memory limit.
- The SDK sheds at its ordinary 80% and hard 95% memory watermarks.
- There is no idle eviction timer. Repeatedly releasing an otherwise affordable
  repository would force cold replica restoration and snapshot publication on
  its next use.
- The executable installs jemalloc as its Rust allocator. This matches the
  SDK's allocator statistics and reclamation controls. The existing Linux
  dependency feature enables background purging.
- Embedders own the same process-level allocator choice. Configuring pressure
  limits alone does not install it.
- CPU-bound capsule and leaf-run encoding use blocking workers, so large Git
  publications leave the server's async workers free.
- The SDK core, which owns the node lease timer, runs on its own `cellar-core`
  thread. Lease requests already had their own thread. Occupied server workers
  can therefore delay requests but cannot make a healthy node miss its lease.

## Operator changes

### GC fence migration

Existing GC-fence schema 1/2 needs the explicit
[`crab migrate gc-fence`](https://crab.build/docs/cli/reference/crab-migrate)
upgrade before serving. This is separate from native Cell schema preparation.

1. Quiesce all writers and sweepers.
2. Inspect each repository and shared metadata domain.
3. Apply the migration with `--apply --quiesced`.
4. Upgrade all clients before reopening traffic.

Resolve recorded holders or quarantine with the previous binary first. Never
delete the fence to bypass migration.

### Supported `cells` commands

Supported `cells` commands are `capacity --json [--live]`, `metrics`,
`status --owner OWNER --name NAME`, `runtime`, `initialize-directory` and
`rebuild-search --owner OWNER --name NAME`. The preparation commands are listed
in [Preparation commands](#preparation-commands).

- Repository create/adopt and storage probing stay available.
- Reads use the authoritative Cell owner.
- Management uses the native runtime directly. There are no release
  bootstrap/prepare/activate, pinned backup, node-session or configurable
  read-replica commands.

### Disk limits

- `local_disk_limit_bytes` bounds the Crab staging envelope.
- Cellar has no injected shared disk budget. Put its cache on a filesystem
  with an appropriate quota.
- Physical free-space checks still guard staging admission.
- Staging reserves 20% of available disk, at least 1 GiB, for filesystem and
  native cache headroom. It requires space for one initial Git receive
  reservation.
- Transfer reservations enforce the remaining capacity. Small disks do not
  imply support for arbitrarily large imports.

### Removed paths

- The server supports native Cellar storage only. It has no previous-runtime
  reader, importer, layout detector or session migration path.
- Create/adopt initializes an empty collaboration Cell.
- A catalog-ready repository must have its native schema. Missing state fails
  startup.
- Exporting or importing data from a different runtime needs a separately
  verified migration.
- Only catalog schema version 3 and canonical relative audit references are
  accepted. There is no read-and-upgrade catalog path.
- Identity sessions need their matching identity-index marker and explicit
  stored fields. Unindexed sessions are rejected and must sign in again.
- Revocation visits only the identity index. It never scans old session
  records.

## Verification

### Scope and release gate

These checks do not qualify mixed-version upgrades, protected cloud fault
matrices or production scale. A direct workflow gate keeps release publication
disabled until those native contracts are implemented and verified. The
obsolete qualification framework, fleet fixtures and runtime-specific
deployment recipes are removed.

### Runtime upgrades

Cellar 0.2.2, focused macOS verification:

- Two servers sharing a local RustFS bucket reported 0.2.2 through
  `cells runtime` and `cells status` and read the same issue.
- Retrying an issue submission through the second peer returned the original
  issue number without creating a duplicate. Reusing the submission ID with
  a different title returned HTTP 409.

Cellar 0.2.1, focused macOS verification:

- Native mutation replay, restart recovery, shutdown and CLI tests passed.
- Private mTLS routing and handoff passed with both object and fleet
  durability. The fleet handoff test also passed against local RustFS.
- Two servers sharing a local RustFS bucket read the same newly created issue.
  Both reported 0.2.1 through `cells runtime` and `cells status`.

Cellar 0.1.2:

- The upgrade passes five native mutation/receipt/restart tests, two
  private-mTLS routing/handoff tests and 13 CLI tests on macOS.
- The server binary builds and `cells runtime` reports 0.1.2.
- The embedded UI build and Rustfmt pass.
- Native provider/process, Kubernetes, fault, resource and cross-platform
  qualification stay CI release gates for the upgraded runtime.

Cellar 0.1.1, focused macOS verification on 2026-11-07:

- Five native receipt/restart tests, two mTLS routing/handoff tests, 104 cache
  hint/private-VFS/catalog tests and 22 architecture regression tests passed.
- Server all-target checking, the embedded UI build, architecture gates and
  Rustfmt passed.
- The isolated RustFS process smoke passed repository creation, HTTP
  mutation/replay, Git push, search rebuild and restart recovery. It kept 117
  native durable objects.
- Both `cells runtime` and private Cell status reported 0.1.1.
- The fixture now waits for authenticated S3 readiness, because RustFS health
  can come before IAM initialization.
- CLI, desktop sidecar and cache-server checks passed with default features
  disabled.
- Strict all-target Clippy passed for the server and cache with dependency
  linting excluded. With dependency linting, it fails on two unchanged
  `needless_borrow` sites in metadata's `catalog_capture.rs`. These are also
  present on current `crab-v2`.
- Broader provider, fault, resource and cross-platform release qualification is
  still required. The evidence below describes its own slices.

### Native and fleet tests

- Focused native tests cover stored-record formats, restart recovery,
  conflicting retries and archive/write ordering.
- mTLS tests cover connection-error classification, owner handoff, and replay
  through a third node with a stale route.
- Three-node fleet handoff and mutation replay also passed against real RustFS.
- HTTP collaboration fixtures use actual Cellar nodes.
- Persisted-record fixtures protect stored bytes.
- Catalog tests verify that an uninitialized ready Cell cannot replace the
  current catalog. They also verify that membership revocation stays effective
  after installation.

### Process smoke test

The process smoke test creates a private RustFS instance and a synthetic
repository. It performs an HTTP issue mutation and replay, pushes Git and
restarts the actual server. It then verifies profiles, issues, replay, Git refs,
management status and native objects:

```sh
python3 server/tests/qualify_cellar_process.py \
  --binary "$CARGO_TARGET_DIR/debug/crab-server" \
  --artifacts "$CARGO_TARGET_DIR/cellar-process-proof"
```

Add `--recovery` to run SIGKILL followed by a full-root restore to a new RustFS
bucket.

- This mode enables versioning before the fixture's first write.
- With all writers stopped, it records the latest live version of each key. It
  uses that version ID for object contents and tags.
- It compares SHA-256, sizes, headers and tags before starting a new server with
  an empty Cell cache.
- The receipt requires exact Git refs, a stock Git clone with
  `git fsck --strict`, application records including organization audit
  history, and a published release whose asset bytes download unchanged.

Use `--large-file-bytes N` to qualify Git LFS recovery in the same run.

Local process runs passed against RustFS. The script keeps its JSON receipt and
logs, and removes its own RustFS container on exit. The latest build and
all-target server Clippy check passed. The full architecture checker and its 13
regression tests pass after rebasing onto the current `crab-v2` dependency
policy.

### Project process qualification

`tests/qualify_project_process.py` runs clean restart, SIGKILL, native handoff
and full-root backup/restore against an existing ten-repository preview.

- Stop only its Crab process first. Keep its object store and UI development
  server running.
- Supply the preview's AWS environment.
- Use a disposable qualification project, not user work.

```sh
python3 server/tests/qualify_project_process.py \
  --binary "$CARGO_TARGET_DIR/release/crab-server" \
  --config PREVIEW/server.toml --repositories PREVIEW/repositories.json \
  --pid-file PREVIEW/crab-server.pid --organization ORGANIZATION_UUID \
  --project QUALIFICATION_PROJECT_UUID --artifacts ARTIFACT_DIRECTORY
```

What the run does:

- The browser alternates between losing a committed reply (restart, handoff)
  and losing the request before it reaches the server (crash, restore).
- It keeps the original request through process replacement, then reloads and
  replays it. Its tab and public origin stay unchanged during handoff and
  restore.
- The harness compares all ten repositories' references and all repository and
  organization projects' fields, items and complete history. It requires one
  item and one attributed history entry for each recovered submission.
- It leaves the preview running and keeps private failure evidence.
- It warms the organization before submission. Cold first-use availability is
  separate.
- Handoff starts another native server with an independent local cache. It then
  scales down the original owner through private mTLS. Handoff acquires
  ownership before demand-driven restore finishes.
- After each transition, the harness waits up to six minutes for all ten private
  Cell checks to report prepared project and projection state. It keeps each
  diagnostic attempt. Recovery timing includes that wait. Ordinary HTTP budgets
  are unchanged.
- Backup stops every writer and copies the complete configured root to a new
  local fixture bucket. It compares every object's SHA-256, size and application
  metadata. It verifies that both inventories stayed stable. It starts
  restoration with another empty cache.
- Only its own restore bucket and generated successor cache are cleanup targets.
  Allow space for the complete root plus the restore cache.
- `--phases` selects a subset for diagnosis. A subset pass does not qualify the
  omitted phases.
- The full-root phase needs a loopback S3 fixture and Python `boto3`. Install
  `boto3` in the interpreter used for qualification.
- Full-root transfer uses bounded GET/PUT streams with 32 MiB multipart parts.
  It verifies every copied object's bytes and metadata. It does not need
  server-side `CopyObject` support.

### Feature evidence

Directory and profiles:

- Native tests cover explicit preparation, authority/receipt isolation,
  concurrent handle claims, qualified identity separation, stable IDs,
  versions, replay and restart.
- The full isolated server suite passed 325 tests, with five existing cases
  ignored. This included Directory remote reads and receipt replay after mTLS
  handoff in object and fleet durability modes.
- A real RustFS browser run enrolled and renamed an actor and visited its stable
  public URL. It verified unchanged profile data after process restart and
  repository-index rebuild.
- HTTP tests cover session/CSRF, private-claim exclusion and Git-token
  rejection.
- All 72 UI browser tests and 107 unit tests passed. UI and server builds,
  all-target Clippy and architecture checks passed.

Discussion index format 2:

- It passed the full isolated server suite: 329 passed, five existing ignored.
- Real RustFS browser selection, milestone queries and choices survived process
  restart and interrupted rebuild.
- Two persistent local format-1 indexes reported `outdated` and were explicitly
  rebuilt to format 2. Canonical repository records, milestones and assignments
  compared unchanged.
- The final mobile dropdown margin passed focused keyboard, accessibility and
  layout checks after the 75-test full browser run.
- This proves index preparation and the implemented list filter. It does not
  complete organization or project authority.

Label choices:

- The slice passed 333 isolated server tests (five existing ignored), 107 UI
  unit tests and all 80 browser tests.
- The embedded UI ran native multi-label, exclusion and no-label queries against
  real RustFS. Exact records, choice destinations and counts survived process
  restart.
- The qualification script keeps label-choice and filter restart receipts.
- Both persistent preview repositories compared unchanged after the
  server-only update.
- Label choices reuse canonical SQL records and format-2 indexes, so no rebuild
  is required.
- UI and server builds, all-target Clippy, formatting and architecture checks
  passed.

List attribution:

- The slice passed 336 isolated server tests (five existing ignored). This
  included the new Directory lookup after native mTLS owner handoff in object
  and fleet durability modes.
- It passed 107 UI unit tests, 86 browser tests, final focused
  maximum-handle/mobile-containment checks, builds, all-target Clippy,
  formatting and architecture checks.
- These reads add no repository or index format and no stored-reply migration.
  The new private Directory operation and list DTO need matching application
  versions and explicit Directory preparation.
- The embedded UI followed real RustFS-backed mixed-list author links to a
  stable public profile, including a maximum-length handle in dark/mobile
  layout.
- Attribution survived process restart and index rebuild. The process script
  keeps the new attribution-restart receipt next to the existing Git/merge
  proof.
- The persistent preview's two repositories compared unchanged after its update.
  Its operator profile is still unenrolled.

SSO group access, verified 2026-10-23:

- 496 native library tests and all 13 CLI tests passed. Six existing opt-in
  qualifications stay ignored.
- UI checks passed all 107 unit tests and 174 browser scenarios. These included
  mobile dark access editing, accessibility, reload and group-administrator
  presentation.
- Strict all-target Clippy, architecture gates, Rustfmt, Prettier,
  frontend/embedded builds and diff checks passed. The existing macOS debug
  linker emitted its large-unwind-section warning.
- Real RustFS/OIDC run `ec83c210-b8b2-489e-bdd4-7507c69a210a` verified the
  advertised groups scope, UI access editing, and a group-only user creating a
  native issue. It verified that private claims were not exposed, that existing
  Git/LFS credentials were downgraded, and that removal hid repository reads.
  ACLs and sessions persisted after process restart.
- The final binary is
  `2185152337d98ff547c7401aa0c2ebf0c0a68e6f07bf1bca79dd273788031bc9`.
- Provider-specific cloud tenants were not available. Keycloak, Okta and Entra
  setup is based on their documented OIDC claim contracts and this real
  protocol fixture.
- The existing local preview was stopped when qualification began. Before the
  new binary started, all 39 canonical tables per Repository Cell were read and
  hashed. After startup those hashes matched, all 20 public resources were
  available and the access editor was visible.
- No grants, profiles or organizations were created in the preserved preview.
- Source growth is about 348 production lines, for verified group claims,
  shared role resolution, atomic access-list edits and the group editor. There
  is one canonical grant owner and no additional authorization store.
