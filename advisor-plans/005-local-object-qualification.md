# Plan 005: Qualify native Object recovery and supervised Kubernetes operation

> Executor: implement and verify this plan in order. The reviewer owns the
> index; do not edit `advisor-plans/README.md`. Read this entire file first.
> A failed or missing gate remains failed or missing. Do not weaken a gate to
> fit the local machine. Stop on the conditions below instead of improvising.

## Current execution constraint (December2)

Use focused regressions, ordinary CI logs and concise PR notes. Do not add a
verification receipt/manifest framework, per-file proof inventory or bespoke
proof-bundle validator. Record exact source, image/chart digest, embedded UI,
Cellar runtime and provider identity in existing run output and release metadata;
keep failed/not-run gates explicit. Earlier steps proposing new evidence
packaging machinery are superseded. Native command/event receipts remain product
persistence and are unaffected.

## Status and dependency boundary

- Priority P1; effort L; risk HIGH; category tests/security/operations.
- Planned November 30, 2026, at `70fce87dc8390b968d88dbe6ab51eb52acfaddbb`.
- Depends on `001-literal-pointer-import.md`, `002-discussion-recovery.md`,
  `007-access-loss-drafts-and-fork-sync.md`, `003-managed-enrollment.md`, and
  `004-provisioning-security-audit.md`, and `008-remaining-write-recovery.md`
  reaching their stated acceptance.
- Source/workflow proof in this plan applies only to the exact final candidate
  actually exercised. Receipts from those dependencies or an earlier binary
  are useful inputs, never qualification of a later source tree.
- Continue the existing authorized PR branch. Do not create another PR, merge,
  tag, publish, or modify another owner's checkout/VM/process.

Run first:

```sh
git status --short
git diff --stat 70fce87dc8390b968d88dbe6ab51eb52acfaddbb -- \
  crates/crab-server/src/server crates/crab-server/src/cli \
  crates/crab-server/src/cells crates/crab-server/tests \
  crates/crab-server/examples/qualify_http_load \
  crates/crab-server/deploy crates/crab-server/CELLAR.md \
  .github/workflows/http-server-container.yml
```

This compares tracked worktree changes as well as commits; inspect untracked
files separately. Reconcile dependency changes against the current-state
excerpts before implementation. Record the reconciled candidate and test
commands; do not overwrite another executor's work.

## Why this matters

The source contains useful SIGKILL, storage-fence, peer-handoff and complete-root
restore tests, but they do not yet prove one coherent enterprise profile.
The Kubernetes fixture currently selects Fleet implicitly; the desired local
profile is Object, matching the native preview and cloud-root recovery intent.
Its existing forced-kill test also bypasses native fencing and delayed domain
join. This plan makes recovery observable and supervised, then tests the exact
candidate with real identity, storage, failure, restore, upgrade and capacity
evidence. Local RustFS/Kind evidence remains a local candidate qualification.

## Instructions, ownership and current state

Read root `AGENTS.md`, `crates/AGENTS.md`, `crates/crab-server/AGENTS.md`, server
README/CELLAR, `deploy/operations.md`, the complete modules below, their callers
and tests. Preserve typed source errors, owner boundaries and release defaults.
No `unwrap`/`expect`/panic in production, no dependency patch/lockfile change,
no new runtime environment knobs, no serving DDL or legacy fallback readers.
Keep documentation with behavior. Tests must prove side effects and recovery,
not just new internal helpers. Before review ask whether this is the best fix.

Repository-relative paths in this section begin at `crates/crab-server/` unless
otherwise stated:

- `src/server/mod.rs:556`: lifecycle selects `node.finished()`. Unexpected
  completion becomes an error; at `:576` it marks the node unhealthy and cancels
  serving. The 110-second cleanup deadline begins at `:578`, after that wait.
- `src/main.rs:12`: a Tokio runtime owns `block_on(cli::run())`; CLI Serve
  propagates the complete server result. Ordinary native fencing should lead
  to nonzero process exit, not an in-process replacement Node.
- `src/server/management/mod.rs:48`: private `/healthz` always succeeds today;
  `/readyz` runs `check_readiness`, including native admission, catalog reads
  and repository checks. `src/server/mod.rs:199` checks native client closure.
- `src/cli/mod.rs:548`: `healthcheck` requests private `/readyz`; configured
  standalone gateway liveness is additionally checked. Keep this default.
- `deploy/helm/crab-server/templates/deployment.yaml:114`: startup/readiness
  execute default `healthcheck`; liveness only connects to management TCP8789.
  Helm passes arguments, so `deploy/entrypoint.sh:4` execs the native server.
- `deploy/helm/crab-server/values.yaml:100`: startup5s/timeout12s/60failures,
  readiness5s/12s/2, liveness15s/3s/3. Pod termination grace630s, preStop15s.
  Probe schema currently allows only period/timeout/failure count. Do not
  confuse these timings with an adopted recovery objective.
- `tests/qualify_cellar_process.py:870`: isolated storage outage requires a
  native watchdog fence, withheld mutation success and nonzero process exit;
  the script explicitly starts the next process itself. This is manual/harness
  restart proof, not a running supervisor.
- `tests/qualify_cellar_kubernetes.py:204`: generated config omits durability.
  `src/config/tests.rs:122` proves the product default is Fleet; preserve it.
  At `:300`, the fixture injects SIGKILL and checks exit137/restart count. At
  `:316` it stops all fixture pods, copies the root and starts the same image.
- `tests/project_root_backup.py`: complete current-root copy, optional immutable
  source VersionIds, SHA256, metadata/tags and inventory verification, bounded
  eight-worker independent-byte transfer. It does not independently restore
  required external state-key/IdP/TLS files or Secrets.
- `src/server/peer_e2e_tests/mod.rs:118`: Object dev-bucket mTLS handoff;
  `:131` ignored real-RustFS Fleet handoff; `:153` default Fleet three-host
  handoff. These are normal handoff, not peer partition proof.
- `examples/qualify_http_load/main.rs:665`: POST adds Content-Type and substitutes
  the request UUID, but no per-target repository UUID. The one global header
  file cannot identify eight repositories. Protected non-Git writes require
  the matching UUID at `src/server/http/boundary.rs:295`.
- `src/cells/repository/statuses/mod.rs:53`: at most1,000 submissions per commit.
  API status creation additionally requires a reachable real commit.
- `deploy/helm/crab-server/qualification/validate-load-report.jq`: already
  declares the capacity contract. `test-load-report.sh` verifies synthetic
  validator behavior, not actual server capacity. Keep both unchanged.

Small current-state anchors to compare after drift:

```rust
// src/server/mod.rs:556, inside the serving/startup select
result = node.finished() => {
    node_ended = true;
    break result.map_err(crate::cells::Error::sdk).map_err(crate::Error::Cell)
        .and(Err(crate::Error::Config("Cellar stopped unexpectedly")));
},
```

```rust
// src/server/management/mod.rs:48; current constant response, not liveness
.route("/healthz", get(|| async { Json(json!({"status": "ok"})) }))
```

## Read the actual dependency contracts before lifecycle/fault assertions

Root `Cargo.toml` pins `cellar-main = 0.1.2`; `Cargo.lock` records its checksum
and Tokio1.53.1. Read the installed registry sources for exactly those versions
or their exact upstream sources; the Cellar modules are at package root, not
under `src/`. Do not patch or upgrade them for this plan.

### Native liveness and supervision

`cellar-main0.1.2/node/embedded.rs:385` states that Node never exits the host
process and returns outcomes only after closing/joining its domain. Started
blocking work must finish. `Node::finished()` at `:902` waits for that join.
`execution/domain.rs:515` likewise allows an indefinite started-blocking-work
wait. Tokio1.53.1 `src/runtime/runtime.rs:35` says Runtime::drop waits for such
blocking work indefinitely. An async timeout followed by returning from main
does not by itself prove process exit.

The typed public observations differ:

| Observation | Causes | Suitable for terminal liveness? |
| --- | --- | --- |
| `IngressHandle::is_closed()` (`node/ingress.rs:54`) | Receiver closed, missing/closed domain, or public admission closed | Mixed; not a generic irreversible signal |
| `AppHandle::public_admission_closed()` (`actor/mod.rs:1866`) | Permanent draining flag or reversible managed-Raft maintenance gate | No |
| Draining flag | Explicit ingress close, Preserve/Handoff driver drain, AdmissionFence drop on driver exit/fence/failure/cancellation (`node/driver.rs:86`, `:553`) | Requires host intent distinction |
| Maintenance gate | Pending-return startup hold/install, accepted managed maintenance; matching resume/fence reopens (`durability/raft/fleet_stop/admission.rs:28–107`) | No |
| `Node::is_closed()` (`node/embedded.rs:806`) | Execution domain closed | Yes, but Node is mutably borrowed while awaiting finished |
| `Node::services().is_closed()` (`execution/services.rs:597`) | Captured domain token absent, owner gone or permanently closed | Yes; cloneable public typed observation |

`HostServices::is_closed()` uses its captured domain token, not ambient thread
state, external storage or catalog readiness. Token owner at
`execution/domain.rs:565` rejects missing/closed owner; `mono_ms` at `:620`
checks that owner. `sdk.rs:235` exports HostServices. Product already captures
`node.services()` for metrics at `src/server/mod.rs:411`.

```rust
// cellar-main0.1.2/execution/services.rs:600
pub fn is_closed(&self) -> bool {
    self.domain_token()
        .is_none_or(|domain| domain.mono_ms().is_err())
}
```

Node also exposes immutable `info`, broad async `is_ready`, final typed
`finished`, shutdown/cancel/run_until, adoption and opt-in Raft controls. The
final typed fence cause is not available through a public pre-join outcome
watch. Use domain closure for liveness; use the actual fence event plus final
outcome/exit evidence to identify the qualification case. Logs are evidence,
never production health policy. Driver cleanup before domain closure
(`node/driver.rs:150–174`) remains outside a domain-only liveness guarantee.

### Authority and durability

`src/cells/runtime.rs` configures a10s node lease,30s request/operation budget,
independent ordinary and heartbeat Bucket clients, and a native deployment
graph without Raft. Keep those values/defaults.

- `cellar-logic0.1.2/lib.rs:4770`: unexpired compatible owner lease routes to
  that owner. Peer failure alone does not authorize ownership theft.
- `lib.rs:2640`: renewal completing after old authority expires must fence;
  it cannot resurrect authority another owner could already claim.
- `output_gate.rs:280`: proof must cover the write position. Object proof also
  verifies current ownership; Fleet uses a separate ensemble-proof contract.
- `cellar-main0.1.2/actor/effects.rs:95`: renewal timeout derives from remaining
  authority. `actor/mod.rs:4357` emits typed fence reasons as native events.

Do not introduce Raft/quorum assertions, relax lease TTL, treat Object as Fleet,
or assume every healthy peer must fail writes when one owner loses storage.

## Scope

Only modify these owners and directly adjacent tests/docs:

- `crates/crab-server/src/server/mod.rs`, `src/server/management/mod.rs`, and
  narrowly needed typed lifecycle test support with its owning module.
- `crates/crab-server/src/cli/mod.rs` and `src/cli/tests.rs`.
- `crates/crab-server/deploy/helm/crab-server/templates/deployment.yaml`,
  strictly necessary probe schema/values and associated chart checks.
- `crates/crab-server/tests/qualify_cellar_kubernetes.py` and focused helpers/
  tests beside it; shared process/root-backup/large-file helper changes only
  where needed by both callers. Extract cohesive owners rather than growing
  another monolithic harness beyond readability.
- `crates/crab-server/examples/qualify_http_load/{main.rs,config.rs,tests.rs}`.
- `crates/crab-server/src/server/peer_e2e_tests/` only for missing sibling proof.
- `crates/crab-server/deploy/operations.md`, `CELLAR.md`, Helm README, and
  `.github/workflows/http-server-container.yml` for the changed proof contract.

Do not change load validators/inventories/baselines, storage format owners from
plan001, identity/admin policy from003/004, SDK/vendor/lockfiles, product
durability default, public auth policy, production workload-identity restrictions
or another owner's resources. Ask the reviewer before expanding scope.

## Local fixture ownership and resource budget

- Owned Colima profile `b26f`:6GiB RAM/4CPU; Docker socket
  `/Volumes/Workspace/crabbuild-target/cb26/b26f/docker.sock`. Preserve existing
  RustFS (~2GiB), Keycloak (~625MiB), human Mac server/UI8843 and manual login.
- Existing tools: `/Volumes/Workspace/crabbuild-target/b26f-kubernetes-tools/`.
  Kind0.33.0, Helm3.19.0; node image is pinned in existing `tests/kind.yaml`/
  workflow. Confirm actual versions and exact node digest before use.
- Build the Linux candidate with one Cargo job before cluster startup; reuse
  prepared BuildKit caches. No parallel Linux build/Kind bootstrap. Do not
  resize/stop others, create another RustFS, or assume Kind nodes are separate
  physical resource/failure domains.
- Add an explicit test-only external-provider fixture selection. Reuse the
  existing pinned RustFS process with unique initially empty bucket/root,
  independent fixture state key and exact ownership receipt. Obtain credential
  references through private ignored files; never print/commit their values.
  Authenticated readiness must succeed, not merely TCP health.
- Preserve the existing internal-RustFS fixture and its mount/FS/free-space
  assertions. External mode needs separately recorded provider container/image,
  backing filesystem, resource limits and freshness proofs; do not silently
  skip an assertion while claiming the old fixture was exercised.
- Main artifact/free-space checks remain: default3GiB large file requires
  `6*bytes+8GiB` artifact free space, plus existing provider scratch checks.
  All artifacts, VM disk, registry and caches remain on mounted workspace
  storage. The VM may not fit full qualification; report that honestly.
- Confirm exact kubeconfig/context, Kind Docker labels, namespace and Pod UIDs
  before faults. Isolate only run-owned application paths/net namespaces or
  fixture transport relays. Never pause shared RustFS or alter preview data.
  Keep NET_ADMIN/privileged fault machinery outside the production Deployment.
- Keep the product chart Restricted/static-key restrictions unchanged. Synthetic
  keys and provider routing belong in explicit test post-rendering/fixtures and
  receipts; they are not production workload-identity proof.
- Use existing owned Keycloak with a separate client/callback/synthetic accounts.
  Canonical issuer `http://127.0.0.1:18080` may require a test-only pod-loopback
  relay to the owned Keycloak over the Kind bridge. Do not add a product proxy
  fallback or change the human preview registration/account.
- Finally restore owned fault rules, drain/delete only owned writers, then
  remove only owned bucket/root/namespace/registry/forwards. Caller owns Kind;
  delete it only when this task created it and its ownership receipt matches.

## Commands and checkpoints

Use the current assigned checkout target, named once by the operator; never
switch to another target/build directory. Confirm `/Volumes/Workspace` is
mounted. Prefix every Cargo invocation, default toolchain/`--locked`, no
RUSTFLAGS. Server lib tests may need `RUST_MIN_STACK=8388608` as documented by
the existing plans. Freeze built UI inputs while Cargo embeds them.

```sh
npm run build --prefix packages/ui
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" RUST_MIN_STACK=8388608 cargo test \
  -p crab-server --locked --features provider-cdn --bin crab-server cli::tests
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" RUST_MIN_STACK=8388608 cargo test \
  -p crab-server --locked --features provider-cdn --lib server::management
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" RUST_MIN_STACK=8388608 cargo test \
  -p crab-server --locked --features provider-cdn --lib server::peer_e2e_tests
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo test -p crab-server --locked \
  --features provider-cdn --example qualify_http_load
bash crates/crab-server/deploy/helm/crab-server/qualification/test-load-report.sh
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo clippy -p crab-server --locked \
  --features provider-cdn --lib --bin crab-server --example qualify_http_load \
  -- -D warnings
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo fmt --all -- --check
```

These are command templates, not results. Confirm actual test names before
selecting exact new regressions; a filter matching zero tests is not proof.
CLI tests belong to the binary, not the library. UI installation, only if
missing, follows repository instructions; no dependency/lock changes.

## Steps and verification gates

### 1. Make private native liveness supervise terminal closure

Replace constant private `/healthz` with a typed domain-liveness observation.
Reuse captured HostServices; a replacement of the metrics callback with its
typed owner is preferable to another callback/parallel status stack. No storage
I/O, catalog scan, maintenance-admission policy or broad `is_ready` call here.

Distinguish explicit normal Preserve/Handoff shutdown from failure cleanup.
Set requested graceful intent before closing native admission; do not infer it
from generic cancellation. A fenced domain must remain unhealthy even after
the server sets cancellation during error cleanup. Preserve startup recovery
and intended graceful termination, including the hosted gateway sibling.

Extend existing `healthcheck` with an explicit liveness selector for private
`/healthz` (proposed spelling `healthcheck --liveness`; new interface, not an
existing flag). Default continues to request `/readyz` with its existing gateway
semantics. Chart liveness executes the selector; startup/readiness stay default.
Use the same existing mTLS management client and stable TLS-name resolution.
Do not point liveness at public `/livez` or swap it to full readiness.

Add tests for default-vs-selected path/TLS resolution, open domain with failed
catalog readiness, reversible maintenance/live domain, unexpected domain closure
before join, and explicit Preserve/Handoff. Follow `src/cli/tests.rs:82` and
existing management readiness tests. Preserve real domain closure rather than
merely asserting a newly added boolean.

Verify: focused CLI binary/management/lifecycle tests pass; Helm render shows
exec liveness selector and unchanged startup/readiness. Existing chart contract
tests must pass. No new dependency or serving config/env option; no default
healthcheck change.

### 2. Prove a held join and automatic native-fence recovery

Add a controlled lifecycle fixture using the pinned SDK's real execution domain
and owned blocking work: observe domain closure and private health failure while
join is still pending, release the blocker in `finally`, then observe completion.
Do not hold a global resource or leave a blocking task behind after a failed test.
No production fault-injection endpoint/environment knob, SDK patch, or log-based
health decision. A supplementary fixture binary must identify itself separately.

In the actual candidate Kubernetes Deployment, begin after startup/readiness
success, capture Pod UID/container ID/restart count, then cause actual native
authority loss using the owned owner-storage fault. Capture native fence evidence
from the old container. Without pod deletion/rollout/SIGKILL/manual `start`,
observe readiness loss, old-container termination, kubelet restart, a new
container ID, and verified authenticated application recovery. Heal only owned
rules so restarted startup can succeed. Preserve all raw prior-container logs,
Pod states/events, configuration and elapsed times without credentials.

Separate ordinary native fence exit (nonzero, not OOM/SIGKILL) from a delayed-join
case where liveness supervision forces replacement. A SIGKILL test alone covers
neither. To claim candidate held-join qualification, hold actual work through an
existing safe path in that exact candidate, then prove automatic replacement.
No safe actual-candidate held-work seam was confirmed during recon. If none
exists without a production debug surface, report that gate OPEN for reviewer
design and continue independent fixes/tests: a real SDK/domain product-health
integration fixture plus an ordinary candidate fence run are separately named
proof, never candidate held-join proof. No full supervision-qualification claim
is permitted until the exact candidate held-work gate is genuinely exercised.

Keep the domain-only limitation explicit: driver cleanup before domain closure
is not covered solely by HostServices::is_closed. Do not promise all possible
pre-closure stalls are bounded. Never implement timeout-then-claim-exit while
Tokio blocking drop can still wait indefinitely.

Current failed-liveness termination inherits630s Pod grace. Probe-specific grace
can preserve normal Pod-drain grace, but choose a number only after defining
the separate fence objective and proving forced-termination safety. Probe schema
changes, if necessary, must distinguish liveness/startup from readiness (which
cannot accept probe-level termination grace). Do not reduce normal drain grace
or lease TTL to meet a test.

Verify: held-domain test demonstrates health failure before join completion;
exact-candidate receipt records actual fence and automatic restart, including
who initiated termination. A substituted forced kill/manual restart fails this
gate. Native Mac direct-start remains manual recovery; do not claim launchd proof.

### 3. Select Object explicitly and test mode-correct faults on three pods

Add a minimal fixture selection such as proposed `--durability object|fleet`,
retaining existing Fleet behavior when omitted. Bind selected mode, provider,
source/image/UI/runtime/harness identity and three distinct nodes/Pod UIDs in
receipts. Product default remains Fleet; do not rewrite existing Fleet evidence
as Object. The dedicated Object run is the proposed first local profile.

Test known owner with commands whose exact submission IDs and expected state
were recorded before each fault:

- Peer-only private TCP8789 partition, S3 reachable: owner lease stays
  authoritative while valid; no competing ownership claim. Direct Object owner
  may continue acknowledging S3-proven writes. Remote routing may fail/produce
  uncertainty. Do not demand global outage, fencing, or Raft quorum behavior.
- Owner ordinary+heartbeat S3 isolation, peers healthy: old owner cannot
  acknowledge a new unproven Object mutation; observe authority-loss fencing.
  Healthy peers may subsequently acquire valid authority and acknowledge.
  Heal and replay the exact uncertain UUID/payload; one durable result and no
  stale-owner acknowledgment. Do not assert every peer must fail all writes.
- Preserve existing SIGKILL restart plus orderly Object/Fleet handoff sibling
  checks. Include delayed reply/exact replay and verify current state directly
  through each replica, not only a load-balanced successful response.

Verify: real fault receipts contain fault scope, ownership/authority evidence,
all replica identities, replay equality and cleanup. Product/dependency timing
settings unchanged. Existing peer tests pass; real Fleet-specific claims require
their own pinned-contract assertions and are not inferred from Object results.

### 4. Restore the whole root and independent external material

After full create/import/push/issue/PR/review/check/protected-merge workflows,
save acknowledged application snapshots, refs, byte hashes, LFS/Xet content,
release assets, enrollment/provenance/holds, credential revisions/revocations,
provisioning diagnostics and security-export checkpoints from plans003/004.
Include account-bound draft/uncertain-command UI reload/access-loss recovery
from002/007 in the candidate acceptance suite; browser storage is local state,
not data restored from the bucket.

Close ingress and drain every writer (all releases, direct writers and fixture
automation), not just one Deployment. Use existing full-root copy verification.
Inventory and securely back up required external material: state key, OIDC/SCIM
registration/secret references, peer trust/keys and any configured signing keys.
Restore needed material into new fixture files/Secrets; do not merely leave
original live Secrets mounted. Record object/file hashes and resource references
without raw secrets. Missing/mismatched required material must fail actionably;
do not silently regenerate a key and claim recovered credentials.

Start replacement pods with new UIDs and empty caches against the copied root.
Verify authenticated reads, browser/API/Git/LFS access and revocation behavior,
all earlier snapshots, refs/Git fsck, release bytes and large-file resume. Do not
replay old webhook/email side effects while verifying restored audit data.
An independent bucket in the same RustFS process proves local restore mechanics,
not independent failure-domain backup. External IdP disaster recovery is outside
the object-root copy and must be named separately.

Verify: source inventory unchanged; destination inventory/content/metadata/tags
verified before startup; newly restored external material used; all application
comparisons pass. Missing required external material produces a failed gate.

### 5. Qualify the exact prior-to-candidate offline upgrade and rollback

Freeze approved prior and candidate commits/images/runtime versions. Use exact
immutable image digests, never a moving branch name/tag. Seed prior-version data
with the prior image, record its formats and acknowledged recovery point, then
stop all writers. Back up complete root and external material before preparation.

Read the actual preparation/format-upgrade CLI introduced by001/003/004 and its
tagged-format constraints; do not guess flags or invent serving migration.
Run explicit restartable preparations, including the import format change if
the accepted001 implementation adds it. Verify older-format read/write refusal
and stale-writer fencing at the actual migration boundary. Candidate-only fleet
then runs the complete functional and authorization suite. No mixed-runtime
claim: neither Recreate nor Helm --atomic coordinates other releases/writers.

Rollback proof stops candidate writers, restores the entire prior root plus
matching external keys, prior image and empty caches, then verifies that captured
prior recovery point. State whether post-backup writes are deliberately discarded.
Image-only rollback is not durable rollback. Record both source/runtime/format
identities and all preparation outputs in the receipt.

Verify: exact pair succeeds or its gate stays failed. No pair selected, no prior
artifact, unknown format commands, incomplete writer inventory or destructive
preparation is a STOP condition, not permission to substitute same-image restart.

### 6. Fix the probe workload, then measure the unchanged capacity gate

Resolve each mutation target's repository UUID during setup and attach the
matching `X-Crab-Repository-Id` per request. Keep credential material only in the
existing private header file. Use one canonical request path; do not add a global
authorization bypass. Test two different repositories' emitted headers and a
real HTTP-boundary mismatch, plus failure to resolve a target before traffic.

Create eight fresh repositories and eight distinct reachable commit OIDs per
repository for each pod report. Verify commit reachability. Account for warmup
and per-commit1,000-submission history; use an explicitly recorded valid workload
budget, not repeated writes to already exhausted fixture OIDs. Warmup0 is an
existing allowed probe setting; record its use honestly. If target scheduling
exhausts histories, classify that run as invalid fixture evidence rather than
server capacity or change a production history cap. Do not reset/delete records
to manufacture success in a measured interval.
Use a bounded fixed status context per target; unique submission UUIDs must not
create an unbounded set of contexts. Inspect `status_context_available` and
`MAX_STATUS_CONTEXTS` in the real owner. If fair per-target grants are needed to
stay within the valid history budget, implement them in the existing rate gate
and test the actual counts; retain aggregate1000/s, duration and64target contract.

Keep `validate-load-report.jq` and `test-load-report.sh` unchanged. Required:
at least3 reports with unique Pod UIDs; each schema2, authority bound, exactly64
POST targets across8repositories with8targets each, aggregate rate1000/s,
duration60000ms, minimum57000 successes/95%, before/after health200, no unexpected,
server, transport or body-limit errors, admission rejection<=5%, valid latency
ordering and none over60s. Current probe writes a report then returns nonzero
when unqualified: retain both JSON and exit status. Never rewrite qualified=true.

Record actual VM/cgroup CPU/memory/swap, RSS, descriptors, staging/disk pressure,
provider resource observations and latency distributions. Measure resource-limited
failure honestly. Smaller exploratory load can diagnose the machine, but is a
separate nonqualifying result, not an enterprise pass. Do not add an SLA for
p95/p99 that the current validator never declared.

Verify: probe tests and unchanged validator tests pass; actual raw reports are
evaluated unchanged by `jq --exit-status --arg authority "$AUTHORITY" --from-file
crates/crab-server/deploy/helm/crab-server/qualification/validate-load-report.jq
"$REPORTS"`. A nonzero result stays a failed capacity gate.

### 7. Bind measurements and declare recovery objectives before the run

Record fault start, fence observation, old-container termination, replacement
startup/readiness, first authenticated verified read, exact mutation replay and
complete transfer verification separately. Count acknowledged writes lost; the
local recovery fixture requires observed RPO0. Full3GiB transfer completion is a
separate metric, not a substitute for service-available time.

Optional local engineering targets for reviewer adoption are crash recovery
<=120s and full-root restore to verified application availability<=600s, at the
declared data/workload size. They are not existing product SLAs. Declare a
separate numeric fence-recovery target: the ordinary cleanup/140s process-test
wait cannot be squeezed into a2minute crash objective, and probe grace can be
longer. No numeric fence objective is selected by this plan. Without accepted
objectives, retain measurements and mark their acceptance gates open. Record
all three bounds before executing; elapsed time is not retroactive approval.

Aggregate receipts must name source commit/clean tree, image digest/platform,
embedded UI manifest, Cellar version, provider image, mode, harness/helper hashes,
rendered chart/spec identity, prior/candidate pair, fault scope, restored external
material references and all passed/failed/not-run gates. Plan006 binds packaged
chart and release identity; no incomplete bundle becomes release-qualified.

Verify: receipt validation rejects identity mismatches/missing required results;
raw failed reports remain available. Finish with focused tests, format/clippy
appropriate to changed Rust and actual chart render/gates; broad proof belongs
in CI or this dedicated fixture, not concurrent host-wide suites.

## Live command templates and limits

Existing commands, before the planned new options are added:

```sh
docker build -f crates/crab-server/deploy/Dockerfile \
  --build-arg GIT_SHA="$(git rev-parse HEAD)" -t crab-server:test .
python3 crates/crab-server/tests/qualify_cellar_kubernetes.py \
  --kubeconfig "$CARGO_TARGET_DIR/kind-kubeconfig" --cluster crab-local \
  --image crab-server:test --source-revision "$(git rev-parse HEAD)" \
  --large-file-bytes 3221225472 \
  --artifacts "$CARGO_TARGET_DIR/kubernetes-proof"
```

Do not run the baseline fixture command unchanged on this constrained VM: it
creates its own RustFS pod and chooses Fleet. The executor must document the
actual new explicit Object/external-provider/upgrade/objective invocation from
its implemented argparse interface, then run that. Proposed options above are
test-design requirements, not assertions that baseline flags already exist.
Use the existing pinned Kind node/config command in `deploy/operations.md:274`
only after ownership/resource preflight and external-provider adaptation.

## Done criteria

- [ ] Dependencies accepted; exact candidate and prior identities frozen.
- [ ] Default healthcheck/readiness preserved; typed private terminal liveness
  and explicit normal-drain distinction proven; chart liveness selects it.
- [ ] Real domain held-join test passes and actual automatic fence restart gate
  has the claimed exact-artifact coverage, with any uncovered case explicit.
- [ ] Object selected/receipted on3pods; actual peer/storage faults, replay,
  crash recovery and Fleet sibling checks pass without authority relaxation.
- [ ] Full root and independent external material restored into empty caches;
  identity, admin, workflows, byte integrity and resume comparisons pass.
- [ ] Exact prior/candidate upgrade and durable rollback pass.
- [ ] Per-target UUID probe fixed; unchanged actual capacity gate passes.
- [ ] Declared recovery objectives evaluated, observed RPO0 proven; any absent
  objective/failed workload remains explicitly open/nonqualifying.
- [ ] Raw receipts/results, focused tests and chart gates retained; no secrets,
  unrelated edits, lock changes or modified expected baselines; reviewer gets
  diff size and explanation for any non-test source growth.

Useful failed measurements may be delivered before all gates pass, but this
plan is not DONE/release-qualified merely because the environment is too small.

## STOP conditions and maintenance notes

Stop the affected dependent work for reviewer input on drift not covered by
dependencies; inability to isolate faults from preview; missing exact artifact/
old-version pair or migration contract; incomplete external-key inventory;
unadopted required numeric objective; need for SDK/runtime knobs/security-policy
relaxation; or scoped verification failing twice after a reasonable source fix.
No safe candidate held-work seam leaves that exact gate OPEN, without blocking
independent liveness fixes, real SDK integration tests or ordinary candidate
fence autosupervision proof. Never collapse those separate proofs into a pass.
Stop on any acknowledged-state loss and preserve evidence. No resource expansion,
secret logging, synthetic success, partial old-root rollback or direct storage
mutation to force a verdict. Remain candid about no-cloud/static-key/local-zone
limits. Future managed-Raft adoption must revisit liveness/maintenance proof;
future SDK changes must re-read domain/join/lease contracts rather than inherit
this version's timing assertions.

## Reviewer reconciliation: local targets and remaining UI dependency

Plan008 reliability audit follows003/004/007 and must be reconciled before final candidate qualification. For local engineering qualification, use provisional targets RPO0 for captured acknowledged writes, crash recovery<=120 seconds and full-root restore<=600 seconds at the declared tested size. These are reviewer-selected engineering acceptance targets under the authorized local task, not an adopted production SLA. The optional user preference question did not receive an answer; no approval is inferred. Measure fencing and heal-to-healthy separately; choose a numeric local fence target and any probe-specific grace only after typed lifecycle/safe forced-stop review. Do not claim that existing630-second Pod grace meets the crash or fence objective. Missing fence coverage/objective stays OPEN.

## Owned local resource preparation

Current owned Colima profile b26f uses four CPUs and6GiB RAM, with pinned preview RustFS and Keycloak already resident. Do not start three Kind nodes plus another RustFS in that allocation. First build the final Linux image with no competing large native codegen; retain existing dependency cache. If the three-replica fixture requires more resources, the bounded proposed allocation is eight CPUs/12GiB on this12-core/32GiB host, subject to a fresh host memory/storage check. Report actual tested resources in receipts, not a production minimum inferred from this local run.

Only resize the owned profile under COLIMA_HOME=/Volumes/Workspace/crabbuild-target/cb26 and its owned cache. Native preview must first gracefully stop/drain, with an independent full-root/external-key backup retained. Preserve named provider/IdP volumes, original published ports, configuration and keys; verify authenticated RustFS and OIDC readiness before upgrading/restarting native preview. Use --activate=false so another Docker/Kubernetes context is not changed. No other owner VM/process/cache may be stopped, pruned or resized. Do not leave guest build-only swap enabled during capacity measurement; remove only the swap files recorded as owned by this task, after their build work drains.

The raw pre-upgrade backup helper ran with the owned Mac server gracefully drained. It copied 31,073 objects/3,897,610,749 bytes to an independent bucket, checked every object's bytes/metadata/properties/tags and stable source/destination inventories, and retained ten external key/configuration files separately. Receipt: `/Volumes/Workspace/crabbuild-target/b26f-native-8843/pre-upgrade-backup-20261130T112902Z/backup-receipt.json`. This is a rollback copy, not full-restore qualification. A future actual restore must still use independent keys/configuration files and prove visible application results.

The owned profile now has eight CPUs/12GiB. Its image identities, named provider/IdP volumes, actual published ports, authenticated S3/OIDC readiness and all 31,073 source object identities matched after restart. Native preview returned on 8843 at c9601d0, PID 73521; human login and pending import remained untouched. Receipt: `/Volumes/Workspace/crabbuild-target/b26f-native-8843/owned-vm-resize.json`. The first helper incorrectly compared Docker's unordered Mounts array by order; repeated reads proved equal mount sets with varying order. Corrected verification compares semantic mount identity and deployed configuration. Both recorded inactive guest build-only swap files were removed; no other profile/cache was touched. Kind and final image qualification remain pending.

The preview is serving again, so this retained VM-maintenance backup is not a promise to include later acknowledged writes. Before an actual format transition, drain again and capture a fresh consistent full root plus external material; do not use an earlier backup as an RPO0 rollback claim. Keep the human pending v1 root unupgraded until plan 009's read-only recovery decision.
