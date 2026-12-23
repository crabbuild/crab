# Architecture and ownership

Start with a repository URL such as `/team/models`. The name can change
or be reused. The repository UUID identifies the original destination.

![The catalog maps a public name to a Git storage prefix and a stable Repository Cell address.](../../../diagram/crab-server/cellar-repository-architecture.svg)

Follow [one issue write](#trace-issue-creation) or inspect the
[HTTP boundary](../src/server/http/boundary.rs) before changing a route.

## Bind browser mutations to repository identity

Repository catalog responses expose an immutable `id` UUID. Session-authenticated
and local-trust mutations under `/api/repos/{owner}/{name}/...` must send exactly
one `X-Crab-Repository-Id` header containing the UUID captured when the repository
was opened. Keep it with the original intent through retries; do not resolve a
new UUID just to make an old action pass.

After authentication, CSRF and durable membership checks, the HTTP
boundary compares the header with the repository at the decoded route.

| Request | Result |
| --- | --- |
| Unresolved route or revoked access | Hidden 404 |
| Authorized route, missing, malformed, repeated or mismatched UUID | 409 `repository_changed` before any mutation |
| Matching UUID | Keep the constraint through routing, grant refresh and case-insensitive membership resolution, including local trust |

**After a 409**, check the original outcome before retrying. The response
has no proven-rejection marker. An earlier attempt may have committed in
the original repository.

The embedded UI and browser clients send this precondition for discussion edits,
reviews/merge, metadata catalogs, settings, files, branches, uploads and releases.
Repository component state is keyed by UUID; a replacement cannot inherit the old
repository's draft or pending controller.

Account/organization APIs do not address
repositories by these routes. Native Git and status/check integration tokens
already bind their authenticated scope to a repository UUID and do not use this
browser header. This updates the unreleased browser/API contract; no name-only
mutation fallback or storage migration is introduced.

## Understand the runtime architecture

Crab owns HTTP authentication and authorization, repository policy, the durable
catalog, Git publication, and embedded browser assets. Cellar owns native Cell
routing, leases, activation, SQLite/LTX persistence, replication, and recovery.

### Know which component owns each boundary

| Owner | Responsibility |
| --- | --- |
| `crab-server` | Product HTTP, catalog, authorization, typed repository operations, and private mTLS transport |
| Cellar 0.3.0 | Native execution domain, ownership, persistence, output durability, and peer protocol |
| Shared Crab crates | Git objects, storage mechanics, read/write publication, and metadata contracts |

### Follow one repository read

The HTTP boundary authorizes the principal against the repository catalog.
`cells/client.rs` sends the typed operation through native ingress;
`cells/application/mod.rs` routes by repository UUID and executes a bounded SQL
transaction. The native SDK supplies the current owner and its output gate.
Read receipts bind repository identity and application revision. Serving never
creates missing application schema.

[How Crab Server models repositories in Cellar](cellar-architecture.md) maps the
catalog, Git storage, and Cell classes, then traces issue creation and transfer.

## Ownership

Git data and the server catalog live in Crab's object-store namespaces. Native
collaboration state uses Cellar's SQLite/LTX persistence under `.crab/cellar/`.
Discussion attachments and release asset bytes use dedicated paths under the
repository prefix. Preserve the node's local durability state through a restart
as described in [the Cellar lifecycle contract](../CELLAR.md#fleet-lifecycle).

The service account needs object reads plus conditional writes and deletes for:

- Repository metadata, manifests, refs, packs, visibility, and locator state
- Ref-journal transactions, prepared heads, and cleanup
- Per-ref, namespace, generation-owner, and GC coordination keys
- Cellar's `.crab/cellar/` namespace and the repository's attachment and release asset prefixes
- LFS objects, lock records, and multipart lifecycle
- The server catalog and shared OIDC/session/Git-token namespace

Preserve source errors across crate boundaries. Map them at the HTTP boundary only when the status code or client action changes.

## Integration sources

The interface follows these upstream contracts:

- [Git pack protocol](https://git-scm.com/docs/pack-protocol)
- [Git credential contexts](https://git-scm.com/docs/gitcredentials#_configuration_options)
- [Git LFS File Locking API](https://github.com/git-lfs/git-lfs/blob/main/docs/api/locking.md)
- [Git LFS extensions](https://github.com/git-lfs/git-lfs/blob/main/docs/extensions.md)
- [RFC 9110 HTTP range semantics](https://www.rfc-editor.org/rfc/rfc9110.html#section-14)
- [Pierre Diffs documentation](https://diffs.com/docs)
- [Pierre Trees documentation](https://trees.software/docs)
- [Primer React guidance](https://primer.style/product/getting-started/react/)
- [GitHub default-branch administration](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-branches-in-your-repository/changing-the-default-branch)
- [GitHub repository rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets)
- [GitHub classic branch protection](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/managing-a-branch-protection-rule)
- [GitHub repository archive behavior](https://docs.github.com/en/repositories/archiving-a-github-repository/archiving-repositories)

The OIDC dependency includes `rsa` for public-key signature verification. [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html) concerns private-key timing leakage. This relying party holds no RSA signing keys and decrypts no RSA ciphertext. The test issuer uses Ed25519 only in the test harness. No advisory suppression or dependency override is present; a complete dependency audit remains part of production qualification.

## Process notes

The Cargo package and executable are `crab-server`; Rust callers import
`crab_server`. Object-store keys, including `.crab/http-server/v1/`, and
authentication key derivation remain unchanged by the crate rename.

The server executable uses jemalloc so Cellar's allocator pressure accounting
and page reclamation observe the application's Rust heap. The SDK's Linux
allocator feature enables background purging. Applications embedding the library
must install that allocator at their own executable entry point.

The executable gives Tokio workers 8 MiB stacks so native Git publication can
run safely in unoptimized builds.

## Native Cells and product policy

The server embeds the published [Cellar 0.3.0](https://github.com/crabbuild/cellar)
native SDK. Crab owns HTTP authorization and product policy; Cellar owns Cell
execution, leases, routing, SQLite/LTX persistence, and output durability.

The [server/UI enterprise contract](../../../crab/docs/architecture/enterprise-server-ui.md)
maps common models, infrastructure, qualification, and remaining enterprise gaps.
The UI's common identity/access/organization/team types are generated from the
server's real Serde records; `api/contracts.rs` checks their freshness. HTTP
presentation uses typed records while native owners retain authorization and
durability. Keep UI and server changes in the same product change.

Issues, comments, labels, checks, branch protections, pull requests, reviews, releases,
and browse projections use one native Cell per repository. Git objects and the
catalog retain their existing Crab storage paths. Private peer traffic crosses
the existing mTLS boundary. See [CELLAR.md](../CELLAR.md) for initialization,
shutdown, provider configuration, and the native storage boundary.

Authenticated repository administrators manage the complete member list in
**Settings → Members** or through the conditional CLI replacement command.
Both paths commit the same catalog revision and durable membership audit event.

OIDC providers can also revoke an identity's Crab browser sessions and derived
Git tokens through the documented back-channel logout endpoint. GitHub OAuth
uses the same server-side browser session contract but does not provide signed
OIDC logout tokens. The exact API, catalog, and identity contracts are in
[Team sign-in](sign-in.md#team-sign-in).

## Trace issue creation

Use `POST /api/repos/{owner}/{name}/issues` to follow a collaboration request.
Read these sources in order:

| Source | Responsibility |
| --- | --- |
| [server/http/mod.rs](../src/server/http/mod.rs) | Route composition |
| [server/http/boundary.rs](../src/server/http/boundary.rs) | Host/session checks and mutation protection |
| [api/issues/mod.rs](../src/api/issues/mod.rs) | Route body limit, request extraction, HTTP contract, and typed command/query invocation |
| [app.rs](../src/app.rs) | Admission timeout, repository access, input validation, and HTTP error mapping |
| [cells/client.rs](../src/cells/client.rs) | Typed requests through native ingress |
| [cells/application/mod.rs](../src/cells/application/mod.rs) | Transaction, replay receipts, and native output gate |
| [cells/repository/issues/](../src/cells/repository/issues/mod.rs) | SQLite transaction, submission reservation, number allocation, and typed outcome |
| [Cellar SDK](https://github.com/crabbuild/cellar) | Native ownership, persistence, recovery, and output durability |

Example JSON body, subject to the server's authentication and mutation checks:

```json
{
  "request_id": "01931b9e-4b3c-7b2a-b9f0-0123456789ab",
  "title": "Document the repository setup",
  "body": "Include prerequisites and a minimal configuration."
}
```

Issue and PR create bodies optionally accept `metadata` with `label_ids`,
`assignee_ids` (stable actor UUIDs), and `milestone` (number or null). Triage access
allows initial metadata selection. Issue creation can also use a signed template
grant for its exact default labels and assignees. The native operation checks
that the selected targets are available. Metadata and milestone progress commit
atomically with the discussion at version one.

Generate a fresh submission ID for a new issue. If the response is lost, retry
with the same ID and entire original payload, including metadata: the reservation
preserves the issue number. Reusing that ID with different content or another
author is a conflict. A replay returns the current record and preserves later
metadata edits.

The Cell command commits and crosses Cellar's configured durability gate before
the handler loads label and assignee presentation data. A lost or failed HTTP
response leaves the outcome uncertain. Retry with the same submission ID and
payload. A new ID represents a new mutation. Unknown Cell outcomes remain distinguishable
from unavailable routing and contract failures in the HTTP error mapping.

## Admission ownership

A handler returning a response and a client finishing its response body are
different lifecycle events:

| Surface | Ownership |
| --- | --- |
| Collaboration middleware in [app.rs](../src/app.rs) | Holds an application slot while producing the response; applies a 30-second handler timeout |
| Release download in [releases.rs](../src/api/releases/mod.rs) | Moves a separate transfer permit and cancellation guard into the response stream |

Keep body-stream resources with the stream. The middleware timeout cannot stand
in for transfer deadlines or worker cleanup after a response has been returned.
The production server initializes eight process-local application slots in
[server/mod.rs](../src/server/mod.rs). It sizes the push slots and the shared
Git fetch, LFS, archive and release slots by process memory. Test fixtures use
smaller limits.

Archive downloads in [archive.rs](../src/api/archive.rs) use a channel-backed ZIP body.
Traversal cancellation must fail that body: finalizing ZIP state for cleanup
must not turn an incomplete archive into a successful download.

## Source layout

API, Git, and authentication owners assemble their own routes;
`server/http/mod.rs` applies the common security boundary after merging them.

Components with children use a single `<component>/mod.rs` entry point. Tests
live with their owner, including the HTTP authorization suites under
`api/<feature>/tests.rs` and `auth/<feature>/tests.rs`. Shared setup lives in
`src/tests/`; HTTP fixtures and their deterministic identity provider are
under `src/tests/http/`. Tests never import another feature's test suite.

The internal owners are:

| Owner | Responsibility |
| --- | --- |
| `cli/` | Command parsing/dispatch, management client, and ECS address discovery |
| `server/mod.rs` | Startup, shared application state, and ordered shutdown |
| `server/background.rs` | Catalog refresh and fair projection scheduling |
| `server/management/mod.rs`, `server/capacity.rs`, `server/storage.rs` | Private management, resource policy, and storage preflight |
| `repository/` | Pinned Git snapshots, maintenance, browse projections, and atomic catalog installation |
| `catalog/` | Durable catalog records and membership audit |
| `auth/` | Identity, durable sessions, UUID-bound current grants in `principal/`, login endpoints, and bounded provider transport |
| `git_import/` | Durable import leases and recovery, source validation, and isolated Git processes |
| `api/` | Browse HTTP orchestration, feature handlers, Git queries, and wire encoding |
| `git/` | Native Git protocol, object, receive, and LFS endpoints |
| `peer/`, `peer/tls/` | Private transport and mutual TLS |
| `app.rs` | Collaboration admission, authorization, mutation identity, and error mapping |
| `cells/` | Native ingress and durable transaction/replay boundary |
| `cells/repository/` | Typed domain facade and shared repository invariants |
| `cells/repository/pulls/` | Pull records, comments, reviews, merge commands, and review threads |
| `cells/repository/search/` | Query grammar, completion, transactional search projection, sorting/counts, and explicit index preparation |
| `cells/repository/{checks,settings,releases,labels,statuses,projection}/` | Feature commands, local persistence/validation, and tests |

Authentication always uses shared durable state, including in-memory object-store
test fixtures. A cached session supplies the marker and account addresses so all
three durable reads can overlap. The current session selects and validates its
marker and account revision. Git tokens also require attachment to the current
session.

See [account suspension](../deploy/operations.md#manage-membership-and-sessions).
Repository construction initializes private cache and maintenance state. Settings
policy stays in `repository/settings.rs`; repository reads do not forward HTTP
settings operations. HTTP mutation families share one request identity policy in
`app.rs`; projection retains its own non-HTTP error contract.
