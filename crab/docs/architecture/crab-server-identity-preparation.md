# Repository identity preparation

Status: implementation under qualification. This procedure describes the Phase 1
source contract; it does not establish enterprise support, active GitHub/Okta
connections, scoped SCIM, or release-image qualification. Follow the
[delivery evidence](crab-server-identity-progress.md) for executed proof and the
[identity plan](crab-server-identity-plan.md) for the remaining gates.

Preparation preserves existing accounts, original attribution, submission
reservations and historical Git outcomes. Public serving does not resolve
resource ownership from provider claims. A missing or conflicting owner keeps the
resource closed until an operator supplies verifiable original evidence.

## Operator boundary

Use the existing private management listener and its client certificate through
`crab-server --config server.toml identities`. No public browser role grants
private management access. Register the operator's existing Directory account
before supplying its UUID as audit attribution. An operator UUID in a request is
not an authorization credential.

Stop and drain original serving replicas and direct-storage publishers before
copying retained state. A closed HTTP gate cannot revoke cloud IAM permission or
cancel every already-admitted operation across Cells. Keep private recovery
available. Preserve a contained backup and the original registration metadata;
never put credentials or live configuration in preparation reports.

Resolve the original identity roster before the source-account fence. Opaque
reviewer/watch keys require their exact original identity hash preimage. Bind a
human to the already registered account under the exact original configured
client. Do not enroll a replacement account, match email addresses, or choose a
current organization for a historical service after a transfer. Previously bound
canonical UUIDs remain authoritative; a missing bound UUID requires Directory
recovery.

## Ordered cutover

First complete the existing catalog, Directory, account lifecycle and retained
import/worker preparation. Finish required feature-schema preparation before
copying its owner facts. Resource preparation adds a separate aggregate gate.

Read the current aggregate certificate and source with:

```sh
crab-server --config server.toml identities resources certificate
crab-server --config server.toml identities resources inventory --input-file page.json
```

The inventory query is `{"after":null}` for its first page. Follow the returned
exclusive repository UUID cursor. Pages contain at most eight live or restorable
deleted repository Cells. Pending, unpublished storage can also be inspected
through its UUID-specific private commands; it is not a public repository.

Restart an existing aggregate certificate before changing any certified child:

```sh
crab-server --config server.toml identities resources certify --input-file restart.json
```

The input has `expected_source`, `expected_revision`, registered operator `actor`,
`reason`, `writers_drained:true` and `action:"restart"`. Restart durably stores a
closed checkpoint before probing dependencies. It may use a newly registered
operator or a changed source; the superseded certificate is retained. Ordinary
advances use `action:"advance"` and the same source/operator/reason. Repeat an
uncertain request exactly, or read durable status before constructing another.

Prepare children in this order:

| Owner | Private commands under `identities resources` | Contract |
| --- | --- | --- |
| Resource actors | `actor-preparation`, `inspect-actors`, `prepare-actors`, `certify-actors` | Every source family and reverse owner relation must be covered. Copy the inspected address exactly; bind only reviewed existing authority. Opaque decisions remain reservations. |
| Watches and notices | `watch-preparation`, `inspect-watches`, `prepare-watches` | Preserve preferences, queues, chronology and reciprocal pending-follow/outbox relationships. Capture and verification follow the persisted partition/cursor. |
| Email consent | `email-consent-preparation`, `inspect-email-consent`, `prepare-email-consent` | Preserve opt-in and preference versions. Active delivery requires verified consent from the exact original client and identity; preparation never opts anyone in. |
| LFS/native locks | `lock-preparation`, `inspect-locks`, `retire-locks`, `certify-locks` | Select `--namespace lfs` or `native`. String-owned originals are retired with immutable evidence before CAS; a display name never becomes account ownership. |
| Publication plans | `publication-preparation`, `inspect-publications`, `certify-publications` | Inspect historical commitment without marker/receipt repair. Unresolved attempted plans block certification; settle the exact original outcome through its publication owner. |
| Discussion search | `discussion-index`, `rebuild-discussion-index` | Rebuild derived account keys after actor and watch preparation, including retained deleted Cells. |

Repository commands take `--repository REPOSITORY_UUID`; framed mutations and
inspections take `--input-file`. Use the returned typed query, digest, revision
and continuation rather than inventing a cursor or replaying the latest UI state.
Source reports are private and may contain original identity claims. Resource
input files are bounded to 1 MiB; native transport retains its own byte limit.

An unbound service requires its exact original constructor witness and actual
native metadata. Integration scope includes the repository UUID and recorded
connection. Automation without a bound owner requires an unambiguous original
organization: an initial ownership epoch and a native identity in that same
organization. Current ownership after transfer/restoration does not establish
historical scope. Unknown or deleted metadata is a recovery case.

After child certification, advance the aggregate inventory. It captures and then
rechecks the complete ordered inventory, child certificates, catalog scope and
email consent state. Both passes must agree. Missing children, source changes or
invalid data leave admission closed. The status endpoint is the authority after
success, conflict or response loss. These resource-domain preparation routes refuse
changes while the aggregate certificate is complete; explicitly restart first.

Fresh unpublished repositories use real preparation protocols before catalog
publication. Empty lock namespaces capture and verify their inventory; unexpected
retained locks refuse automatic initialization. Publication initialization also
handles already committed import plans, using their durable outcomes. Interrupted
initializers resume their own checkpoints rather than writing ready markers.

## Pending commands and ownership

Account/local authority owns contribution edits, review decisions, reviewer keys,
private drafts, watched resources and lock operations. Provider/name fields remain
captured attribution. Linked aliases count as one reviewer; dismissal retains a
decision high-water mark so an older alias cannot restore approval. Service actors
retain explicit organization/repository scope and never acquire human roles from
synthetic issuer strings.

Repository Project receipts retain their existing account-v2 digest and keys.
Opaque older digests remain occupied. Project history retains its exact stored
events and reads a mandatory canonical owner companion for public enrichment.

Publication previews carry a signed snapshot bound to repository, operation,
request UUID, account/local authority and captured tips/version. Branch choices
remain authenticated caller input bound into the publication intent. Keep the
entire captured submission for retries. Unsigned historical requests require a
fresh preview; they are never rehashed under a new account domain. Already
committed historical plans remain readable through their exact durable proof.
Retained queued attempts require an explicit canonical plan binding or an inert
preparation disposition before another candidate publication.

Authenticated deployments derive preview signing from the existing auth state
key owner. Replicas need the same persistent configured key. Local development
uses the existing node private-key source and supports same-node restart;
node-specific local keys do not establish cross-replica preview verification.

## Direct-storage locks

The product CLI shares the same strict lock codec and publication lease:

```sh
crab doctor locks status --namespace lfs --json
crab doctor locks inspect --namespace native --json
crab doctor locks retire --namespace lfs --input reviewed.json --reason REASON --writers-drained --json
crab doctor locks certify --namespace native --input reviewed.json --reason REASON --writers-drained --json
```

These commands resolve the current worktree's direct-storage repository. Managed
repository URLs use private server administration. Retirement input contains only
`source`, `after` and `expected_frame`; certification input contains `source`,
`expected_revision` and `action`. Both files are bounded to 64 KiB. The CLI derives
its advisory operator from the actual Git identity; caller-supplied account or
operator authority is rejected. Original lock bytes and retirement evidence stay
in storage. Old local lock caches require explicit archival/removal and rebuild
after cloud certification, rather than serving-time adoption.

Direct-storage identity is advisory cloud authority. Its publication path does
not supply the hosted server's final lock/ref atomicity guarantee. Hosted Git
and lock mutations share the publication resource lease through their final
checks and effects.

## Platform connection runtime cutover (staged)

This Phase 2 procedure describes offline source under review. It has no completed
build, native/HTTP execution or live GitHub/Okta qualification receipt. Finish and
verify Phase 1 preparation first; do not deploy this packet from these instructions
alone. The existing development fixture, container image and chart still need
Phase 5/7 callback, bootstrap and upgrade qualification.

Keep one canonical root `auth.public_url`, forwarded `Host`, durable storage,
Directory authority and persistent `auth.state_key_file` across replicas. The
existing key option is mandatory even for authenticated loopback development;
there is no random-key authentication fallback. Mounted OAuth secret references
must identify the same material on every serving replica. Secret contents never
belong in JSON reports. `[auth]` identifies the original client for migration and
retained SCIM; editing it does not select the live login provider. Startup does
not discover OAuth endpoints or read the OAuth client secret.

Use the private mTLS operator boundary above. Choose a nonzero connection UUID
and register exactly these URLs with that registration, replacing `CONNECTION_UUID`:

```text
https://git.example.com/auth/connections/CONNECTION_UUID/callback
https://git.example.com/auth/connections/CONNECTION_UUID/backchannel-logout
```

The second route accepts OIDC signed logout only. The sign-in chooser reads
`GET /auth/connections`; its entries contain only UUID, name, protocol and tested
sign-up capability. Login is `GET /auth/connections/CONNECTION_UUID/login`.
There is no serving alias for the previous global login/callback/back-channel
endpoints. Browser `POST /auth/logout` remains separate.

1. Store a draft without enabling it. `identities import-configured-client
   --connection CONNECTION_UUID --input-file draft.json` copies only configured
   original metadata and mounted references. Its body is:

   ```json
   {"actor":"REGISTERED_OPERATOR_UUID","expected_version":0,"name":"Company sign-in","reason":"Prepare the reviewed original registration"}
   ```

   `expected_version` is the current draft revision, or zero for a new draft.
   `identities set-platform-connection` uses the same fields plus `client`. An
   OIDC `client` is `{"protocol":"oidc","issuer":"https://id.example/realm","client_id":"crab","client_secret_file":"/run/secrets/oidc"}`;
   public OIDC clients use `null` for the secret reference. A GitHub client uses
   `protocol:"github"`, issuer, client ID, a mandatory mounted secret reference,
   and its approved `endpoints:{authorize_url,token_url,api_url}`. Private trusted
   installation authority approves endpoint reachability; this is not a policy
   for accepting untrusted tenant URLs. Read back `identities platform-connection
   --connection CONNECTION_UUID` and retain its exact version.
   Protocol is immutable for both platform and tenant connection UUIDs. Changing
   OIDC to GitHub or the reverse requires a new UUID and its new callback
   registration. Existing bindings are not copied or reinterpreted; preserve an
   account only through explicit verified linking or operator binding. Test and
   activate the new platform connection before disabling the old one, keeping
   recovery access available. The original retained SCIM association remains fixed.
2. For the original connection, run `identities prepare-configured-client
   --input-file prepare.json`. The body has `actor`, `connection`,
   `connection_version` (the exact draft version) and `reason`. Read
   `identities preparation` and advance bounded batches until `complete:true`.
   Preserve original account UUIDs and finish existing account lifecycle
   certification; do not register replacements by email or provider claim.
3. Read `identities original-lifecycle-source`. Qualify the physical lifecycle/
   SCIM namespace with `identities qualify-original-lifecycle-source --input-file
   source.json`. Its fields are `expected_source`,
   `expected_preparation_digest`, `connection`, `actor`, `reason` and
   `writers_drained:true`. Copy source and digest exactly from inspection; the
   digest is a JSON array of 32 bytes, not a hex string. Stop on an existing
   foreign/mismatched receipt; never overwrite it or generate a fresh association
   over copied authority. Exact retries return the original recorded actor,
   reason and time. This step needs neither active login nor a user binding.
   The current unshipped source commitment also binds the physical
   `.crab/http-server/v1/logout-replays` authority namespace. Fresh qualification
   must use the full current inspection value. A retained earlier four-prefix
   certificate is preserved and refused, including by another qualification
   PUT; it is not silently re-certified or retargeted. Investigate such a
   mismatch under an explicit reviewed migration rather than overwriting proof.
4. Read `identities platform-connection-lifecycle --connection CONNECTION_UUID`.
   Start `identities test-platform-connection --connection CONNECTION_UUID
   --input-file test.json` with:

   ```json
   {"actor":"REGISTERED_OPERATOR_UUID","expected_version":0,"expected_draft_version":1,"reason":"Verify the reviewed provider registration"}
   ```

   Replace both revisions with actual status: `expected_version` is lifecycle
   state, while `expected_draft_version` is draft configuration. Open the returned
   one-use `authorization_url` in the operator's browser. It first binds the
   private test intent to a cookie on the canonical public origin, then performs
   actual provider authorization, code exchange and ID-token or `/user`
   verification. The test callback records evidence only: it never enrolls an
   account, links identities or issues a browser session. A test is not complete
   merely because discovery/JWKS endpoints respond. Read lifecycle status and
   `platform-connection-lifecycle-audit`; require the returned test UUID to be
   recorded before activation.
5. Activate with `identities activate-platform-connection --connection
   CONNECTION_UUID --input-file activate.json`. The body has `actor`,
   `expected_version` (latest lifecycle revision), `test` (exact recorded UUID)
   and `reason`. Activation rereads the mounted secret version and tested
   endpoint/capability contract, then performs native revision CAS. Changed
   material needs a new real test; stale or conflicting input stays inactive.
   Verify the chooser, perform a new ordinary login and observe a real authorized
   repository read/write before treating the path as working.
6. Stop with `identities disable-platform-connection --connection CONNECTION_UUID
   --input-file disable.json`, whose body is `actor`, current lifecycle
   `expected_version` and `reason`. Disable advances the generation, fencing
   captured flows and existing connection-bound credentials on their next check.
   Re-enabling requires explicit current test/revision authority and fresh
   credentials; it never revives an old generation. A draft edit also invalidates
   tested/active state. Inspect lifecycle and both draft/lifecycle audit commands
   after uncertain responses; do not replay a command with guessed revisions.

All commands above are beneath `crab-server --config server.toml identities`.
The private routes mirror them under
`/internal/directory/platform-connections/{UUID}` (`/import`, `/test`,
`/activate`, `/disable`, `/lifecycle`, `/audit`, `/lifecycle/audit`). Original-source
qualification is `GET/PUT /internal/accounts/original-source`; Directory source
preparation is `GET/POST /internal/directory/identity-preparation`.

Upgrade the complete serving fleet together. Format-5 OAuth flows and
connection-qualified browser/Git/PAT/S3 credentials retire earlier login and
credential namespaces; those old records stay inert and are not read, copied or
silently upgraded. Restart sign-in and reissue
human credentials. PAT/S3 retain their own requested lifetime, not the browser's
eight-hour/fifteen-minute ceiling. Issuance pins the exact current browser parent
and lifecycle revisions; every use checks current connection, binding, UUID hold
and qualified provisioning state. Account linking requires an explicit proved
binding; equal issuer/subject under another connection, email and display names
never merge accounts.

Shipped logout replay records are a deliberate exception to login/credential
retirement. The positively prepared original connection alone keeps alpha.1's
exact v1 replay key/hash/three-field format; pending delivery finishes current
qualified cleanup, while completed duplicate delivery cannot retire fresh sessions
or action proof. New independent connections keep their UUID-qualified replay
namespace even when issuer and JTI match. There is no try-both reader, copy-on-read
or missing-source default. Preserve all unknown retained replay/proof objects.

Retained `/scim/v2` remains one original-client connector with its existing bearer
and stored protocol. It proves the immutable original physical-source association
before reading or reconciling state. Provisioning/deactivation works before first
login and while login is disabled; it must not depend on an active Runtime.
Independent platform connections positively exclude that SCIM/group namespace;
UUID-global operator holds still apply. Tenant connection activation, customer SSO
and credential approvals, source-qualified worker scheduling/execution, and
per-tenant SCIM credentials/endpoints remain Phases 3/4. External IdP deployment,
multiple real replicas, failure recovery and the supported release remain open.
