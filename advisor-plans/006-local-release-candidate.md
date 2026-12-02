# Plan 006: Bind one local server/UI image and deployed chart to exact evidence

> Executor: follow every step and verification gate. The reviewer owns
> `advisor-plans/README.md`; do not edit the index. Missing/failed qualification
> remains visible and blocks a qualified-candidate verdict. This plan does not
> authorize stable publication, tagging, merging, or claims about untested
> source, architecture, provider or deployment.

## Current execution constraint (December2)

Use focused regressions, ordinary CI logs and concise PR notes. Do not add a
verification receipt/manifest framework, per-file proof inventory or bespoke
proof-bundle validator. Record exact source, image/chart digest, embedded UI,
Cellar runtime and provider identity in existing run output and release metadata;
keep failed/not-run gates explicit. Earlier steps proposing new evidence
packaging machinery are superseded. Native command/event receipts remain product
persistence and are unaffected.

## Status and drift check

- Priority P1; effort L; risk MED; category release/tests.
- Planned November30,2026 at `70fce87dc8390b968d88dbe6ab51eb52acfaddbb`.
- Depends on `005-local-object-qualification.md`, which in turn depends on
  completed import, UI recovery, managed enrollment and admin evidence.
- Dispatch after the reviewer accepts005's implementation/evidence checkpoint.
  An explicitly open005 gate may be carried into an unqualified local bundle;
  it cannot satisfy qualified-candidate acceptance or stable publication.
- Continue existing PR/branch. Parent owns final review/index/dispatch.

```sh
git status --short
git diff --stat 70fce87dc8390b968d88dbe6ab51eb52acfaddbb -- \
  crates/crab-server/deploy crates/crab-server/build.rs \
  crates/crab-server/Cargo.toml crates/crab-server/CELLAR.md \
  crates/crab-server/tests .github/workflows/http-server-container.yml \
  .github/workflows/http-server-release.yml packages/ui/build-manifest.ts \
  packages/ui/package.json Cargo.lock packages/ui/package-lock.json
```

Reconcile every dependency/source change and untracked file before packaging.
Do not overwrite another executor. Read root/crates/server scoped instructions,
server README/CELLAR, complete Dockerfile/entrypoint, Helm sources/README/schema,
release-manifest script, both workflows, build identity/UI manifest owners,
existing receipt validators and their tests. Inspect callers/callees/siblings,
including both process and Kubernetes evidence paths, before changing contracts.

## Why this matters

The existing container embeds the UI and has exact image recovery checks, but
its Kubernetes proof hashes chart source rather than the packaged OCI chart.
The stable release workflow is deliberately blocked. One local ARM64/RustFS
fixture must not be represented as a published multiarchitecture cloud release.
This plan creates a verifiable local candidate bundle, deploys the actual chart
package associated with that bundle and binds every accepted receipt to the
same frozen inputs. Failed capacity/recovery/provider gates stay explicit.

## Current evidence and vocabulary

- `crates/crab-server/deploy/Dockerfile`: pinned Node builds UI; pinned Rust
  builds `crab-server --release --locked --jobs1 --features provider-cdn`;
  resulting image contains that server and embedded UI. `GIT_SHA` supplies build
  identity and OCI revision label. Use this canonical path; no second server/UI
  distribution or runtime UI download.
- `crates/crab-server/src/cli/mod.rs:21` enables Clap application `--version`.
  Do not confuse server version with `cells runtime`'s Cellar runtime version.
- Server crate, UI `package.json`, Helm chart `version` and `appVersion` are
  currently0.1.0. Version alignment exists; do not bump just to create evidence.
- `packages/ui/build-manifest.ts` and server build identity are canonical
  embedded-input evidence. A hash of newly rebuilt local dist must never be
  substituted for the compiled image's embedded manifest.
- `.github/workflows/http-server-container.yml` binds process evidence to source,
  locked Cellar runtime, UI manifest, release/provider-cdn build, Object/RustFS,
  exact image, large-file size, partition and restore. Kubernetes loads its exact
  image artifact and validates source/image identity. Preserve these gates.
- `tests/qualify_cellar_kubernetes.py` records chart-source and Deployment-template
  hashes plus image manifest/ID, runtime and filesystem identity. Source hash
  alone does not prove the packaged chart was installed.
- `deploy/helm/crab-server/README.md` documents future immutable stable image,
  OCI chart, SBOM/provenance and release manifest for linux/amd64 and linux/arm64.
  Local candidate evidence has only the actual exercised platforms.
- `.github/workflows/http-server-release.yml:18` exits1 intentionally. Do not
  remove/bypass this until its native provider/fault/restore/scale/upgrade matrix
  truly binds the exact stable artifacts.
- `deploy/generate-release-manifest.sh` takes9arguments, requires stable
  `crab-server-vX.Y.Z`, exact source SHA, GHCR image/chart references and SHA256
  digests, and declares BOTH Linux architectures. It is the stable manifest
  contract. Do not feed local/fake GHCR digests into it or weaken its validation
  to describe a local single-platform candidate.

Current stable workflow anchor, `.github/workflows/http-server-release.yml:18`:

```yaml
- name: Block publication until the native contract is qualified
  run: |
    echo '::error::Native Cellar release publication is disabled. Provider, crash/partition, restore, scale, and upgrade qualification must bind the exact source, image, chart, and runtime before publication.'
    echo 'See crates/crab-server/CELLAR.md. Container process smoke remains available in http-server-container.yml.'
    exit 1
```

No dependency patches, lockfile changes, new product config/environment surface,
unrelated version/release cleanup, secret values or baseline/ignore edits.
Reuse existing code owners and delete superseded duplicate paths. Preserve
source errors and the immutable-source/digest requirements. Read changed modules
and existing tests in full; a metadata-only test cannot establish an actual
deployment side effect.

## Scope

- `crates/crab-server/deploy/`: existing packaging/evidence scripts, Helm chart
  receipt/deployment integration, their focused tests and operations/README docs.
  Create one narrowly scoped local-candidate verifier/generator here only if
  existing scripts cannot absorb that distinct local contract cleanly.
- `crates/crab-server/tests/qualify_cellar_kubernetes.py` and directly shared
  evidence helpers/tests, to install the chart package and bind receipts.
- `.github/workflows/http-server-container.yml` for changed local-candidate
  validation/artifacts; stable workflow only documentation/explicit gating
  integration that leaves publication blocked.
- `crates/crab-server/CELLAR.md` and affected release/operations docs.
- Version declarations only if reviewer selects one intentional coherent bump.
  Do not change Cargo/package lockfiles under this plan; stop for explicit
  version/lock review if the selected bump requires them.

Out of scope: implementing001–005 again, cloud provisioning, production IdP
administration, replacing the stable manifest schema, bypassing cloud workload
identity/security restrictions, signed stable attestations, tag/GHCR publishing
or multiarchitecture claims without actual matching artifacts and tests.

## Local ownership and build environment

The original b26f Colima controls were externally deleted. Its orphan VM/old
Kind and ports18080/32768 remain preserved; do not stop, resize or prune them.
The default VM hosts fresh RustFS19127 and must remain untouched. The new owned
profile is `pr800q`, COLIMA_HOME=/Volumes/Workspace/CrabData/colima-pr800,
6GiB/4CPU/80GiB data disk, created with --activate=false. Its socket is
/Volumes/Workspace/CrabData/colima-pr800/pr800q/docker.sock. Build only one Linux
image at a time, then bootstrap Kind; inspect memory/disk admission first.
The baseline image uses committed bcba0d4c398, not the in-progress B2/UI tree.
Kind nodes share one VM and are not independent cloud zones. Synthetic fixture
identity is separate from the human preview; human login remains manual.

All build/VM/image/registry/proof output belongs on the mounted workspace volume.
Reuse the assigned Cargo target/build dirs and prepared private BuildKit caches.
Every Cargo command retains its target prefix/default toolchain/--locked; no
RUSTFLAGS or hidden second Make/build. Dockerfile already uses one Cargo job.
Confirm space and actual VM/cgroup limits before packaging. If insufficient,
preserve failed/open gates rather than shrink the qualifying workload.

Installed pinned tools live under
`/Volumes/Workspace/crabbuild-target/crab-b26f/qualification-tools/` (Kind0.33.0,
Helm3.19.0). Confirm actual versions. Existing local registry ownership checks
and immutable manifest resolution are the pattern; use only the run-owned
registry/config/forwards. Stop all owned application writers before deleting
their provider resources; never delete the shared preview provider.

## Steps and verification gates

### 1. Freeze candidate identity and coherent version

Inventory every source, UI, runtime, provider, harness and chart input required
by005. Finish packaging/validator source changes, commit the authorized slice
through the reviewer, then freeze one clean candidate commit before final build.
Include harness changes in source identity. Never label a dirty build as clean
HEAD; record source-tree differences separately during development and refuse
qualified-candidate output until a clean committed source is used.

Verify server crate version, UI package version, Chart.version and appVersion
match. Retain0.1.0 if no version change was selected. Any intentional bump is a
reviewed coordinated version change; do not silently edit locks. Record server
version separately from Cellar0.1.2 and its lockfile checksum. The receipt must
name actual platform(s), Rust build profile/features, UI embedded manifest and
build source, not infer them from a filename or OCI label alone.

Verify: source clean; version equality check succeeds; existing server build/UI
identity tests pass. A deliberately mismatched version/source is rejected by
the new candidate validator. Do not manufacture a stable release tag.

### 2. Build the single canonical image before cluster startup

Use the existing Dockerfile and exact clean source. Prefer a frozen `git archive`
build context as the workflow does, so unrelated untracked/local dist cannot
enter the artifact. Supply exact source SHA. Build the actual native Linux
platform once, using one Cargo job and prepared private caches. Inspect source
label and embedded build/UI/runtime identity from the resulting image using
existing private commands/fixtures. Freeze its immutable local image ID, then
push to owned local registry and resolve the actual OCI manifest digest.

Record the relationship among local image ID/config digest, OCI platform manifest
digest and any actual index digest; these are not interchangeable. Deploy by
repository@manifestdigest. Changing a local tag must not switch the tested image.
No claim of amd64 when only arm64 was built/tested, no rebuild between tests.

Verified existing command shape (build context can be replaced by archive):

```sh
docker build -f crates/crab-server/deploy/Dockerfile \
  --build-arg GIT_SHA="$(git rev-parse HEAD)" -t crab-server:test .
```

Verify: exact source/UI/profile/features/version/platform identities agree;
existing process/Kubernetes receipt validators reject a wrong source label or
image identity. Record archive and image digests. Do not start a second native
process harness that creates another RustFS in the constrained VM just to repeat
already mapped proof; use005's explicit shared-provider fixture.

### 3. Package, publish locally, and actually install that chart package

Package the coherent version once, hash the tgz, push to the owned local OCI
registry and resolve/verify the actual chart manifest digest. Keep chart source
hash as useful additional evidence, not an OCI digest substitute. Use existing
registry/image identity helpers where possible; no general new registry client.
For a new digest resolver, verify manifest body SHA256 against returned identity
using the exact registry protocol and actual response; do not fabricate a digest
from an archive filename or chart source.

Existing command templates:

```sh
/Volumes/Workspace/crabbuild-target/crab-b26f/qualification-tools/helm lint \
  crates/crab-server/deploy/helm/crab-server --values "$QUALIFICATION_VALUES"
/Volumes/Workspace/crabbuild-target/crab-b26f/qualification-tools/helm package \
  crates/crab-server/deploy/helm/crab-server \
  --destination "$CARGO_TARGET_DIR/release-candidate"
/Volumes/Workspace/crabbuild-target/crab-b26f/qualification-tools/helm push \
  "$CARGO_TARGET_DIR/release-candidate/crab-server-0.1.0.tgz" \
  "oci://$OWNED_REGISTRY/charts" --plain-http
```

`helm push --plain-http` is supported by installed Helm3.19.0 and is only for
the isolated local registry. Substitute the selected coherent version if changed.
Use the caller's explicit Docker/registry context, not whichever default is active.
`QUALIFICATION_VALUES` names the fixture values file produced by005 with actual
immutable image/config/Secret references. Chart defaults intentionally omit
required image/config identity; linting without those values is not a passing
qualification command. Never place credential bytes in that values file.

Extend the Kubernetes harness to accept an explicit chart package input and
install that immutable tgz (or its verified pulled OCI artifact), rather than
rendering the source directory while claiming package proof. This is a proposed
new test interface, not an existing flag. Verify package metadata/content,
configured Object profile, immutable image, Recreate, security/probe settings
and exact rendered Deployment-template hash before deployment. Capture Helm
installed manifest/release identity and actual Pod image IDs. Record test-only
post-renderer/relay hashes and the final manifest, so fixture adaptation is visible.

Verify: deployed package bytes match the recorded tgz and OCI chart artifact;
mutating package/chart/image after receipt causes validation failure. Source
directory edits after packaging do not alter what the fixture installs. Keep
existing chart contract tests passing, including all forbidden-credential checks.

### 4. Run all required acceptance against this exact package/image/profile

Use005's final documented Object/shared-provider/three-pod invocation with the
frozen image and packaged chart. Existing baseline harness flags are:

```sh
python3 crates/crab-server/tests/qualify_cellar_kubernetes.py \
  --kubeconfig "$CARGO_TARGET_DIR/kind-kubeconfig" --cluster crab-local \
  --image crab-server:test --source-revision "$(git rev-parse HEAD)" \
  --large-file-bytes 3221225472 \
  --artifacts "$CARGO_TARGET_DIR/kubernetes-proof"
```

Do not run this baseline command unchanged: it creates another provider and
defaults Fleet. Document the implemented new chart/provider/mode/objective
arguments from the actual parser. Read receipts, do not infer success from
process exit alone or a Ready pod. Preserve complete failed-run artifacts.

Required gate families: full import/create/push/issue/PR/review/check/protected
merge; draft/exact uncertain-write/access-loss recovery; real OIDC/SCIM managed
enrollment/offboarding and all credential surfaces; provisioning/effective-access/
security export;3GiB integrity/resume; owner peer/storage faults; actual fence
supervision and its held-join coverage; SIGKILL; complete-root+external-key
restore; exact prior/candidate upgrade/rollback; unchanged1000rps60s per-pod
capacity contract; adopted recovery objectives and acknowledged-write RPO0.

A005 smoke from a previous image or source can remain linked as historical
evidence but cannot pass these gates. If final packaging/liveness/harness changes
alter source/artifact identity after a run, rebuild once and rerun the affected
final acceptance with receipts bound to the final artifact; do not relabel old
receipts or merge incompatible source/runtime results into a green bundle.

Verify: all required actual receipts agree on identities and pass their own
validators. Capacity failure or uncovered held-work supervision remains a failed/
open gate. Smaller exploratory workloads are labeled nonqualifying separately.

### 5. Generate a truthful local candidate bundle and fail-closed verifier

Use a distinct `local-candidate` kind/schema rather than weakening stable
`generate-release-manifest.sh`. Place the generator/verifier in the existing
deploy/evidence owner; keep the schema narrow and used immediately. Required:

- Coherent version and clean source commit/tree; hashes of Cargo/UI lockfiles.
- Actual image repository/manifest/index/platform/config identities, build profile
  and features, embedded UI manifest/assets evidence and Cellar runtime version.
- Chart version/appVersion, tgz SHA256, actual OCI digest, source hash, installed
  manifest/template hash and post-renderer/fixture configuration hashes.
- Provider pinned RustFS image/digest, actual mode Object, node/Kubernetes versions,
  Pod UIDs/image IDs, physical resource/FS layout and explicit local limitations.
- Prior/candidate source/image/runtime/format pair and preparation receipts.
- Private external-material reference names/hashes and restore proof; no secret
  bytes, credential-bearing URL, .env dump, token, cookie or raw kubeconfig.
- Raw functional/fault/restore/upgrade/load/identity/admin receipt hashes, probe
  exit statuses and gate-specific passed/failed/not-run/unqualified values.
- Declared workload, actual capacity metrics, acknowledged-write loss, declared
  crash/restore/fence objectives and measured results. Missing objectives stay open.

Verifier must reject missing/mismatched source/image/chart/UI/runtime/provider/
mode/platform/version/harness/upgrade pair, duplicate substituted pod evidence,
changed raw receipt hashes, missing required tests or fabricated qualified flags.
Preserve original raw failed evidence and diagnostic reason. A local bundle can
describe an unqualified candidate; it cannot call it qualified unless every
required local gate passes. Do not grant production-GA status from local gates.

Add meaningful negative tests that mutate one real shaped receipt at a time,
including wrong source, chart package, mode, runtime, platform and failed capacity/
fence gate. Test installed-package identity, not only a serializer echo. Keep
existing load validator/synthetic fixtures and stable manifest behavior unchanged.
No edits to inventory/ignore/expected-failure files to silence failures.

Verify: complete local candidate fixture validates; each independent mismatch
exits nonzero with an actionable non-secret diagnostic; missing/failed gates
cannot validate as qualified. Existing stable manifest tests still pass and
reject local registry references as before.

### 6. Integrate evidence delivery and retain the stable release blocker

Update container workflow artifacts/validators for the new identities and proof
gates; use dedicated environments for broad final verification. Store artifact
hashes/references in the PR and summarize actual local outcomes/limits. Do not
upload secret-bearing runtime configuration or key backups as CI artifacts.

Keep `http-server-release.yml` failing its native qualification requirement.
Document precise remaining stable gates: actual selected production provider and
workload identity, appropriate independent failure domains/restore, accepted
capacity/RTO/RPO at declared scale, exact prior/candidate upgrade matrix, both
promised Linux architectures and real stable artifact provenance/SBOM/publication.
OIDC/SCIM from a local Keycloak fixture and synthetic static provider credentials
do not establish production identity authority. Signed attestation/published
release work needs its own authorized supported matrix; do not invent signatures
or mark generated unsigned local JSON as stable provenance.

Verify: workflow syntax/existing scoped script/Helm gates pass; stable publisher
still cannot publish based solely on the local bundle. PR points at exact local
artifacts and lists all failed/open gates rather than saying enterprise-ready.

## Test and review commands

Use actual focused tests added to the owning scripts; avoid a filter matching
zero tests. Example exact existing gates:

```sh
bash crates/crab-server/deploy/helm/crab-server/qualification/test-load-report.sh
npm run contracts:check --prefix packages/ui
npm run typecheck --prefix packages/ui
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo fmt --all -- --check
git diff --check
git diff --numstat
```

Run scoped Rust build/test/clippy when build/runtime surfaces change; build UI
before server compilation. Inspect existing Make/scripts for hidden rebuilds.
Use root-approved `make install` if native installation is necessary; never
manually copy/install server binaries to disguise artifact identity. Packaging
must be built before the authorized push; reviewer handles commit/push/PR steps.

## Done criteria

- [ ] One clean source and coherent version; one canonical server+embeddedUI
  image per actual platform; immutable deployed image reference verified.
- [ ] Chart package and OCI digests verified; the actual package was installed,
  with final test-rendered manifest/template and Pod identities captured.
- [ ] All required005/earlier acceptance is bound to that candidate, or every
  failed/missing gate is visible and the candidate remains unqualified.
- [ ] Local bundle/verifier passes meaningful positive/negative tests without
  weakening stable manifest/load/chart/security gates.
- [ ] No cross-source/platform/runtime/provider claims, credential leaks, lock
  changes, hidden rebuilds or unrelated source edits.
- [ ] Stable publication remains gated; local vs production proof limits and
  unresolved objectives/matrices are explicit in documentation/PR artifacts.
- [ ] Scoped tests/format/packaging checks pass; raw evidence and commands retained;
  reviewer receives scope/diff-size report and source-growth justification.

Do not mark this plan DONE as a qualified release if a required gate is open.
Delivering reproducible unqualified evidence is progress, not a green release.

## STOP conditions and maintenance

Stop the affected dependent work on source drift/dirty final source, missing
exact old or candidate image,
unverifiable chart digest or non-package deployment, unsupported version/lock
change, capacity/resources below the declared gate, required numeric objective
not adopted, secret-bearing artifacts, inability
to isolate preview, or scoped verification failing twice after a reasonable fix.
An unproven exact-candidate held-work gate propagates as OPEN and prevents full
supervision/qualified-candidate claims; it does not block independent packaging
or a truthful unqualified bundle authorized at the reviewer's005 checkpoint.
Never replace tests with fabricated receipts, relabel mutable tags/digests,
declare unbuilt architectures or open the stable publisher to finish the task.
Future changes to UI embedding, chart post-rendering, runtime/provider or build
features invalidate corresponding evidence and require explicit requalification.

## Reviewer reconciliation

Plan005 now records provisional local engineering targets (RPO0, crash<=120s, full-root restore<=600s at tested size), not a production SLA. Plan008 remaining UI recovery joins its dependencies. Preserve these distinctions and the separately open fencing objective in the candidate bundle.
