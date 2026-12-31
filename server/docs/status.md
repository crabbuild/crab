# Verification and completion status

For a change to issue creation, start with the HTTP tests. Follow with
[the process smoke test](../tests/qualify_cellar_process.py) to check
that the recorded issue survives a restart.

## Current verification

| Proof | Executable surface |
| --- | --- |
| Native restart, duplicate identity, archive/write ordering | `cells::native_tests` |
| Signed peer routing over mTLS, owner handoff | `server::peer_e2e_tests` |
| Real RustFS object publication and handoff | Ignored `rustfs_cellar_routes_over_mutual_tls_and_recovers_after_handoff` test with isolated test settings |
| HTTP collaboration, authorization, CSRF, replay | `api::<feature>::tests` and `auth::<feature>::tests` use shared `src/tests/http` fixtures with actual native nodes |
| Missing schema and membership installation | `api::members::tests` |
| Retained staging capacity and restart | `local_disk::tests` |
| Creation, Git push, issue replay, process restart | `tests/qualify_cellar_process.py` |

### Read the executable evidence map

The architecture workflow runs native recovery and RustFS handoff proof plus the
real-process smoke test. The smoke test writes a JSON receipt only after all
assertions pass and keeps diagnostic logs locally. Historical runtime receipts cannot qualify this implementation.

### Understand what has been qualified

Local proof covers actual native nodes and an isolated RustFS instance, including
successful Git push, state visible after restart, and a whole-root restore with
65 repositories. The release gate still requires deployment-provider failure and
restore tests, sustained production load, and mixed-version upgrade proof.
Container CI runs native process smoke. Release publication remains disabled
until the broader native qualification passes. [Catalog performance and qualification](catalog-performance.md)

### Keep qualification evidence honest

Bind future release evidence to the exact source, image, SDK version, and provider
configuration exercised. Qualification must exercise the native implementation.

## Completion requirements

The server is complete only when a real account can perform the workflow and observe its durable result. A green component test or visible placeholder does not satisfy that bar.

| Surface | Required evidence | Status |
| --- | --- | --- |
| Multi-replica deployment | One Rust binary, durable CAS catalog and identity state, private management probes, graceful drain, hardened Helm profile, reproducible container, and portable cross-replica gate | Native mTLS routing and handoff tested locally; protected provider qualification must be migrated and rerun |
| Repository browsing | Refs, byte-preserving paths, history, files, blame, downloads, freshness, and empty/error states against real repositories | In progress |
| Diff and tree interface | Pierre Trees and Diffs, correct modes and binary handling, bounded large-repository behavior, and keyboard navigation | In progress |
| GitHub-quality design | Themes, responsive layouts, accessible controls, navigation, and loading/error behavior across workflows | In progress |
| Team identity and authorization | OIDC, sessions, membership, permissions, isolation, revocation, CSRF, and administration | In progress; browser and CLI membership replacement are audited, and back-channel logout revokes delivered exact-identity sessions |
| Git hosting | Authenticated fetch and push, exact branch/tag lifecycle, protection, publication, and independent-client proof | In progress; additional crash phases and coexistence qualification remain |
| Collaboration | Durable issues, pulls, comments, reviews, labels, assignees, merge, checks, activity, and notifications | In progress; discussion deletion and email delivery qualification remain |
| Repository management | CLI create/adopt/list, archive, settings, search, import, and audited administration | In progress; browser creation/import and audit history remain |
| Production operation | Durable concurrency, restart and crash recovery, backup restore, observability, upgrades, and operator guidance | Native process restart, owner handoff, and version-selected RustFS restore tested. Native metrics and shutdown wiring implemented. Deployment restore, crash matrices, upgrades, and provider qualification remain |
| Quality gates | API, UI, accessibility, realistic repositories, security, package smoke, and measured performance | In progress |

### Track known operational gaps

The remaining production gaps include:

- Broader abrupt-crash coverage beyond the qualified in-flight native-push boundary, plus a portable client recovery token (native Git can only recover an identical wire request through the server-side plan receipt)
- Journal or visibility-receipt reconstruction when verified evidence is missing; missing standard Git `.idx` and `.rev` sidecars are repaired from the verified canonical pack during catalog maintenance
- Hosted-provider and sustained-load qualification of the bounded background dependency scrub, including exact request/byte accounting and provider-level lease-loss behavior. Deterministic local fault injection proves that renewal loss during a paused dependency scan cancels the old owner before report publication and preserves the successor lease. Deployment-wide owner election prevents healthy replicas from repeating deep reads; the 10-second readiness probe intentionally validates Git serving rather than redownloading every large external object
- Protected-view writer coexistence with shared namespace guarantees
- Production throughput and provider-level admission qualification
- Membership audit history and immediate arbitrary provider revocation when no Logout Token is delivered
- Repository creation and adoption exist in the CLI; browser import remains
- Extend the version-selected RustFS product-root restore proof to production storage providers and authenticated deployments
- Manual assistive-technology audits and broader workflow coverage
- Successful EKS, GKE, and AKS live-workflow receipts; rollback, alert-tuning, and disaster-recovery qualification
- First tagged server image/chart publication and registry-attestation verification

The first tagged publication will also exercise the permanent operator
handoff: a non-latest GitHub Release containing the packaged chart, a JSON
record binding the source commit to the image/chart digests and package
checksum, and an offline GitHub attestation bundle for that record.
