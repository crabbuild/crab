# Server and UI enterprise contract

Assessment date: 2026-11-29. Scope: the self-hosted `crab-server` product and its
embedded `packages/ui` application. This is a coverage and delivery contract,
not a declaration of complete GitHub Enterprise parity or production readiness.

![Vite proxies local requests. The production server embeds the compiled UI.](../../../diagram/crab-server/ui-build.svg)

## One product, two build units

The Rust server embeds the Vite output and owns HTTP, authorization, native
commands, durable data, Git publication, and operator management. The React UI
owns presentation, drafts, pending submissions, and user interaction. The
existing container already ships both as one executable/image; moving source
directories would not consolidate their security or data contracts.

Production UI builds write `dist/.crab-ui-build.json`, containing SHA-256 hashes
of the application source, build configuration, lockfile, shared logo and every
output asset. Cargo checks both complete file sets before embedding them and
tracks the source inputs for rebuilds. Tailwind scans only the application
source and HTML entry point, so browser fixtures cannot add undeclared CSS
inputs.

Stale source, altered output, injected
assets and symlinks fail the build. Rebuild the UI before compiling the server;
copying an older `dist/` directory is not a qualified build. The manifest stays
out of public assets. `cells runtime` reports its SHA-256 alongside the compiled
source revision, target, profile, features and pinned Cellar runtime. A source
revision of `unknown` cannot provide exact-commit release evidence.

Keep one owner per invariant. The UI consumes authoritative permissions,
versions and results; a disabled control is not an authorization check. Git,
LFS, browser mutations and background work retain their existing late grant
checks and stable repository UUID constraints. Cellar owns runtime execution,
leases, replay, output durability and recovery, not enterprise product policy.

## Common data models

The canonical types remain beside their Rust owner. Test-only `ts-rs` metadata
generates `packages/ui/src/lib/contracts.ts`; its consumers import these records
directly. `api/contracts.rs` is the explicit public-wire export list and
freshness check. It does not export arbitrary persistence records.

Additional Rust declarations make previously untyped HTTP envelopes and the
self-session identity projection explicit. Reusing domain records and generating
the client declarations replaces parallel hand-maintained models; the extra
generation/check code is development-only and adds no production dependency.

| Model family | Rust owner under `crates/crab-server/src` | Contract and boundary |
| --- | --- | --- |
| Session and self identity | `auth/http/mod.rs` | Explicit authenticated/mode/user/CSRF response; self identity projects only issuer, subject and name. Private groups, tokens and session storage fields stay out. |
| Public actors | `cells/directory/` | Stable actor UUID, chosen profile, version/timestamps and bounded public summary. A profile or handle grants no access. |
| Repository access | `config/mod.rs`, `catalog/mod.rs`, `api/members/` | Distinct read/triage/write/admin roles, individual and exact signed-group grants, complete replacement at an expected catalog revision. |
| Branch protection | `config/mod.rs` | Exact branch, required approvals and checks. Git and merge owners enforce the policy. |
| Organizations | `cells/organization/`, `api/organizations/` | Versioned organization, member/owner roles, enriched memberships and revision-bound pages. Signed-in accounts with a profile create organizations as first owner; explicit private bootstrap serves operators. Owners remove or convert members; any member can leave, subject to the last-owner guard. |
| Invitations | `cells/organization/invitations.rs` | Pending/accepted/declined/cancelled/expired states, expiry, consent and captured membership version. The generated type includes `member_version`, which the old UI declaration omitted. |
| Teams | `cells/organization/teams/`, `api/organizations/teams/` | Closed/secret visibility, member/maintainer roles, policy, bounded listings/rosters and commands. Current organization membership incarnation governs eligibility. |
| Team submissions | The same team owners | Request identity, tagged command and applied/cancelled acknowledgement; uncertain writes retain their original account, target and payload. |

Team commands checkpoint the exact submission in account-bound per-tab session
storage before HTTP effects. Reload restores the original request UUID and body;
only its originating account can retry or cancel it. Storage failures block new
submissions. A lost reply or unproven access denial retains the checkpoint;
only a matching acknowledgement or canonical rejection clears it.

Creation and settings drafts retain their fields, parent choice and original revision across
reloads. Settings restored against a newer version require explicit comparison
before submission. Applied decisions clear only their captured draft; rejection
and cancellation preserve it. Draft export/discard controls retain unsupported
records until explicitly discarded.

Changing the signed-in account remounts the
application pages so another account cannot inherit private form state.
Application reads and in-flight response sharing are also account-bound;
switching accounts re-reads current server permissions instead of reusing the
previous account's owner response. Closing
the tab ends these browser checkpoints; this is not cross-device draft storage.

UUIDs serialize as strings. JSON integers use TypeScript `number`; native model
owners retain their safe-integer checks. Role families remain separate:
organization `owner`, team `maintainer`, and repository `admin` have different
authority. A role's string representation does not create inheritance.

`serde(deny_unknown_fields)` remains enforced by Rust. `ts-rs` warns that it
does not represent that input-validation rule; generated structural types are
not runtime validators. Public response structs also prevent an internal field
from silently entering a JSON envelope when a private record grows.

The initial export covers the common identity/access/organization/team surface.
Browse, issue/PR, milestone and planning records still have feature-local wire
declarations; converting those requires their real HTTP serializers and tests,
not speculative future schemas or TypeScript re-export shims.

## Enterprise coverage

GitHub's enterprise model includes users, organizations, teams, repositories,
apps and administration above an organization. Use that as the comparison
baseline, not as evidence that Crab implements an enterprise account.
See [GitHub's enterprise account model](https://docs.github.com/en/enterprise-server@3.21/admin/concepts/enterprise-fundamentals/enterprise-accounts).

“Implemented” below means an existing path and scoped tests or deployment
assets. It does not waive the production qualification gates in `CELLAR.md`.

| Capability | Current server/UI or infrastructure evidence | Remaining work before an enterprise support claim |
| --- | --- | --- |
| Unified delivery | `build.rs`, `assets.rs`, UI build, `deploy/Dockerfile`, private organization bootstrap, and `team-preflight` | Publish an attested image and chart after native provider qualification. Verify public ingress and SSO separately from the private readiness check. |
| Enterprise/customer boundary | One configured storage root, catalog, Directory and independent Organization Cells | No enterprise account, enterprise owner/admin role, customer lifecycle, billing/license model or enterprise policy owner. A storage prefix is not that model. |
| Sign-in and sessions | OIDC, GitHub OAuth, back-channel logout, private operator holds, and SCIM User lifecycle for the configured OIDC issuer | Qualify live IdP subject mapping, cross-replica revocation, and ordering against in-flight publication on the supported provider. |
| Git and CI credentials | Session-bound Read and Write tokens with durable bulk revocation. Repository admins manage expiring read-only deploy credentials. Organization owners manage named automation identities with repository-scoped Read/Write grants and centrally revocable Git/LFS tokens. Account-bound personal API tokens have independent lifecycle controls. | Qualify revocation across the supported IdP/provider and active publications; add a general external-app installation model. |
| Public identity | Directory account/profile separation, profile UI, qualified account lookup, organization discovery, unique short organization handles and UUID-bound API authority | Add a unified enterprise directory. |
| Groups and provisioning | Signed, bounded OIDC groups can grant repository roles. SCIM Users bind to the exact OIDC subject. SCIM Groups can own organization team rosters, including authorization through those teams. | Qualify both lifecycle paths with a live directory. Add organization enrollment from group assignment. |
| Organization and team authority | Native membership and teams, private organization repositories, versioned repository creation and baseline-access policy, owner-managed team grants, member and outside collaborator access inspection in People, audited organization-wide removal of outside collaborators’ direct repository grants, team review requests, closed-team mentions, and current membership checks across replicas | Enterprise-level policy remains open. |
| Repository governance | Stable UUID admission, current catalog grants, archive/protection settings, repository and organization rulesets, CODEOWNERS, provider-bound checks, and merge queues | Qualify protected publication on the target provider. Add enterprise policy ownership, custom roles, signed-commit requirements, and deployment checks. |
| Collaboration and planning | Issues, PRs, reviews, milestones, search, durable submission recovery, and organization Projects with base roles and explicit member, team, and outside-collaborator grants | Add personal Projects. Existing parity plans track the remaining collaboration features and contracts. |
| Audit and investigation | Organization owners can filter and export native organization/team events and event-scoped repository access changes and transfers. The catalog audit outbox retains prior private records. | Add cross-organization administration, security-event coverage, streaming, and retention policy. |
| Integrations | GitHub OAuth, native imports, provider-bound checks, operator-bound Buildkite and GitHub Actions pipelines, and signed outbound Git, PR, issue lifecycle, and conversation-comment deliveries to independently configured receivers | Qualify a live GitHub App installation. Extend Git and LFS automation identities to a general installation model. |
| Repository security findings | Exact-commit SARIF ingestion, fingerprint comparison/history, provider-bound check conclusions and Security settings UI, alongside object integrity and protected publication | Qualify the production scanner integration. Hosted scanning, security advisories and secret push protection remain separate capabilities. |
| Notifications and artifact hosting | Private inbox with organization invitations, watch and subscription management, opt-in email, releases, and release assets | Qualify live email delivery. Organization package registries remain open. |
| Git and large files | Native HTTP Git and LFS share publication, authorization and integrity owners | A Git SSH hosting service and complete external GitHub API compatibility are not supplied by those HTTP endpoints. |
| Cloud identity and network | S3/GCS/Azure selection; EKS/GKE/AKS workload-identity assets; private mTLS; NetworkPolicy, private probes and secret mounts | Execute protected provider identity/fault qualification. Application claims cannot certify an operator's cloud key, residency or network policy. |
| Availability and operations | Three-replica Helm defaults, handoff/drain, readiness, HPA/PDB and Prometheus assets | Qualify crash/partition, stale-owner fencing, scale-down, zone failure and resource envelopes on each supported deployment. A replica count is not an availability SLO. |
| Backup, restore and upgrades | Complete-root recovery guidance and backup/restore/process qualification tools | Prove source/image/provider-specific restore, key preservation, rollback and measured recovery objectives. Do not promise zero-loss failover from a local smoke pass. |
| Quotas and admission | Transfer admission, bounded requests, staging capacity and native pressure controls | Process admission and disk reservations are not per-customer quotas, billing limits or enterprise API rate policies. |
| Supply chain and release | Locked dependencies, pinned image/chart references, CI image inspection/scanning and release manifests | Publish only after the native runtime/provider release gates pass; no compliance certification follows from these assets. |

GitHub documents IdP-backed membership reconciliation separately from sign-in
and repository grants. Crab's signed group grants therefore must not be labeled
as SCIM/team sync. See [IdP group and team management](https://docs.github.com/en/enterprise-cloud@latest/admin/managing-iam/provisioning-user-accounts-with-scim/managing-team-memberships-with-identity-provider-groups).

GitHub also treats enterprise audit events and operational recovery as distinct
capabilities. Use its [audit overview](https://docs.github.com/en/enterprise-cloud@latest/admin/concepts/security-and-compliance/audit-log-for-an-enterprise)
and [system overview](https://docs.github.com/en/enterprise-server@3.21/admin/overview/system-overview)
to define acceptance cases, not to copy its deployment architecture into Crab.

## Delivery order and acceptance

1. **Contract consolidation:** use actual server records, typed HTTP envelopes,
   generated UI imports and a read-only freshness gate. Preserve role separation,
   private fields, authorization ordering and serialized durable records.
2. **Enterprise and repository authority:** choose a real enterprise/customer
   owner, define organization/repository ownership, then migrate the catalog
   grant authority explicitly. Test removal during reads, Git/LFS publication,
   name reuse, team membership changes and lost replies across replicas.
3. **Identity lifecycle:** specify the required IdPs and provisioning protocol;
   make deprovisioning, session/token revocation and group/team reconciliation
   restartable, idempotent and visible to administrators. No implicit grants on
   sign-in or profile reads.
4. **Audit and integrations:** add a durable event taxonomy, scoped audit API/UI,
   redaction and retention/export behavior; then signed, bounded webhook and app
   delivery with durable retries. Tie events to stable actors/resources.
5. **Operations qualification:** choose supported provider/topology and recovery
   objectives, then run workload-identity, crash/partition, full-root restore,
   rollout/rollback and resource/scale gates against the actual image. Add
   operator UI only for operations that have a real authorized server owner.
6. **Remaining domain contracts and parity:** convert each existing feature's
   serializers and client together; then deliver missing collaboration,
   governance, automation and discovery behavior through those contracts.

Every slice needs a real user action, durable side effect and visible result,
plus unauthorized, stale-version, retry and restart cases. UI mocks and type
generation alone do not qualify an enterprise feature. Broad cloud, fault,
cross-platform and release proof belong in CI or a dedicated test environment.

## Enterprise release acceptance

The first proposed support profile is one customer-controlled S3 root, Linux,
three Kubernetes replicas and one OIDC/SCIM issuer. The actual provider account,
IdP and capacity/recovery objectives must be named before accepting production
evidence. Local RustFS/Kind fixtures exercise mechanisms, not that cloud profile.

| Area | Required release proof | Remaining gate |
| --- | --- | --- |
| Identity | Owner-approved organization enrollment; membership provenance; group/team reconciliation; removal during active browser/API/Git/LFS requests; old credentials remain revoked after reactivation and restart | Group-assignment organization enrollment is not implemented. It must use the catalog/native departure saga, preserve manual memberships and never infer ownership from claims. Live IdP and cross-replica transport proof remain required. |
| Daily workflows | Real import/create, push, issue/PR, review, exact-head checks and protected merge; denied and revoked writes; stock Git LFS clone and range resume after replacement | Run the native protected-pull and process/container qualifications against the chosen runtime/provider and declared large-object size. |
| UI reliability | Draft reload with original revisions; exact uncertain-write retry/cancellation; account switch and access loss; storage failures; server restart | Team and Project recovery have focused browser coverage. Add account-level discovery/export for unsubmitted drafts after organization/team access ends, and audit remaining mutation owners individually; these checks do not imply every form is durable. |
| Administration | Effective-access explanation, token issue/expiry/revoke, visible provisioning failures, scoped security-event audit and paginated exports | Organization/team/access audit exists. Authentication/credential security-event coverage, provisioning-error administration and cross-organization investigation remain incomplete. |
| Operations | Abrupt termination, storage/peer partitions and stale-owner fencing; full-root restore with keys; exact previous/candidate upgrade pair; measured workload, latency and recovery objectives | Process recovery now injects a complete RustFS outage, requires native lease-expiry fencing and exact uncertain-write recovery. Live production runs, peer-partition/upgrade proof and capacity/SLO acceptance remain required. |
| Release | One versioned embedded server/UI image and chart; source, UI manifest, image/chart digests, runtime, platform and provider bound to passing receipts | Publication remains blocked in `http-server-release.yml` until the native production qualification gates are satisfied. Build fingerprints alone do not satisfy them. |

The process receipt records termination-to-verified-read time, full validation
time, storage-partition process-stop time and recovered application time. The
Kubernetes receipt records SIGKILL-to-verified-read and offline-root-restore time,
the complete chart source hash, and matching runtime/UI identity on each peer.
These are observations from the tested workload. They are not promised RTO/RPO,
zone-failure proof or a qualification of an untested runtime/provider/version pair.

## Verify this consolidation

Build `packages/ui` before compiling the server. Use a writable target directory
on the mounted workspace volume, unique to the checkout. Run the documented
`contracts:generate` command only when changing the authoritative wire types;
`contracts:check` and ordinary server library tests must pass without writing
tracked files. Architecture CI checks freshness before its live storage proof.

Relevant behavioral suites are `auth::http::tests`, `api::profiles::tests`,
`api::members::tests`, `api::organizations::tests` and
`api::organizations::teams::tests`; these use real native Cells and HTTP/OIDC
fixtures. Browser counterparts are `profile.e2e.ts`, `acl.e2e.ts`,
`organizations.e2e.ts` and `teams.e2e.ts`. The isolated RustFS process smoke
remains the production-binary check for persisted application state and Git.

Local proof for this consolidation: 36 generated declarations, 29 focused
server HTTP tests plus the contract freshness test, 18 browser scenarios and
7 transport tests passed. UI type checking/build/formatting, architecture gates,
server build and scoped strict Clippy passed.

The checker accepted CRLF checkout
text, rejected a deliberately changed role declaration, and passed again after
restoring the generated file. The isolated production-binary RustFS smoke passed
profile/organization persistence, mutation replay, Git push and restart recovery,
retaining 120 durable native objects. These are scoped local results; the
enterprise gaps and provider/release gates above remain open.

For deployment ownership, existing operator commands and unresolved release
qualification, read [the runtime contract](../../../crates/crab-server/CELLAR.md),
[deployment profiles](../../../crates/crab-server/deploy/README.md) and
[operations guide](../../../crates/crab-server/deploy/operations.md).
