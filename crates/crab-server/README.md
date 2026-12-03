# crab-server

Crab's repository HTTP application: one Rust server embeds the React UI and
serves repositories from the operator's object storage.

The Cargo package and executable are `crab-server`; Rust callers import
`crab_server`. Object-store keys, including `.crab/http-server/v1/`, and
authentication key derivation remain unchanged by the crate rename.

**Development status:** Cellar migration and production qualification are in progress.
Read [the native runtime contract and outstanding release gates](CELLAR.md)
before deployment. Historical runtime receipts do not qualify this implementation.

The server executable uses jemalloc so Cellar's allocator pressure accounting
and page reclamation observe the application's Rust heap. The SDK's Linux
allocator feature enables background purging. Applications embedding the library
must install that allocator at their own executable entry point.

The executable gives Tokio workers 8 MiB stacks so native Git publication can
run safely in unoptimized builds.

## Browse indexing

Capsule browse indexing is background work, independent of native Git receive.
Canonical attribution is available without a Cell projection; configured Cells
project one captured snapshot and promote only if its complete source identity
still matches. Missing/stale indexes return HTTP 202 with retry guidance;
corrupt derived records or path metadata return 503 and schedule repair. Native
Git and mutation validation do not load the optional browse-index record.

Browse readers retain verified immutable data while revalidating the root,
transaction-consistent refs, and derived index hashes every two seconds. Ref or
index changes open a new reader. Attribution uses that reader's captured source
identity instead of opening the capsule payloads again for the same request.
Conditional preview/blob requests probe that authority immediately before using
validators, including within the ordinary two-second browse freshness window.

Cold browse opens load complete control metadata; Git pack bodies stay in their
authenticated object-store sources and objects use verified bounded range reads.

Repository pages select their metadata with `/api/repos?owner=OWNER&name=NAME`
so unrelated repository Cell reads do not block browsing. The unfiltered catalog
still supplies the repository list and loads Git access scopes when that
selector is opened.

Membership reads check the catalog's current provider ETag/version and size on
every request. An unchanged identity reuses one validated decoded document per
configured root; a changed identity requires the bounded body read and complete
validation. Missing catalogs and provider errors never retain a previous grant.
Catalog mutations retain their exact conditional-write token.

Unchanged browse and background probes share the root/ref/index change probe.
Immutable descriptors are verified on identity changes and at the existing
hourly scrub boundary; explicit repair invalidates the cached proof.

One worker per repository retains completion only for the exact verified source, so idle
polling does not reimport the same Cell epoch. Tree APIs use the verified remote
reader; reconciliation imports only consumed ref, summary and attribution rows.
It streams authenticated path-state pages into provisional Cell epochs without
rereading raw Git commits. Retained summaries cannot authorize a revision: the
foreground reader still checks current ref visibility before querying the Cell.

New repository Cells use one canonical schema containing only consumed commit
summaries and attribution data. Only native Cellar application storage is
supported; no previous-runtime reader or importer is provided.

Projection reads and ingestion borrow runtime-owned Cells like collaboration
requests. Cold read completion does not drain the Cell or wait for ingestion.
Cellar owns retained Cells, idle eviction, pressure policy, and node shutdown.

The current unshipped path-state codec interns raw components per layer and
rejects aggregate writes above the reader budget before publishing any layers.
The full Next.js/RustFS idle and mixed-load qualification remains in progress.

## Architecture

The server embeds the published [Cellar 0.1.2](https://github.com/crabbuild/cellar)
native SDK. Crab owns HTTP authorization and product policy; Cellar owns Cell
execution, leases, routing, SQLite/LTX persistence, and output durability.

The [server/UI enterprise contract](../../crab/docs/architecture/enterprise-server-ui.md)
maps common models, infrastructure, qualification, and remaining enterprise gaps.
The UI's common identity/access/organization/team types are generated from the
server's real Serde records; `api/contracts.rs` checks their freshness. HTTP
presentation uses typed records while native owners retain authorization and
durability. Keep UI and server changes in the same product change.

Issues, comments, labels, checks, branch protections, pull requests, reviews, releases,
and browse projections use one native Cell per repository. Git objects and the
catalog retain their existing Crab storage paths. Private peer traffic crosses
the existing mTLS boundary. See [CELLAR.md](CELLAR.md) for initialization,
shutdown, provider configuration, and the native storage boundary.

Authenticated repository administrators manage the complete member list in
**Settings → Members** or through the conditional CLI replacement command.
Both paths commit the same catalog revision and durable membership audit event.

Managed team links distinguish **Sync existing members** from explicit
**Enroll organization members** consent by a current owner. Manual membership,
managed generations and human removal holds remain separate. Bounded projection
frames and the catalog journal recover exact admitted changes, including fork
and direct-grant retirement; source retirement preserves manual or other-source
membership. A durable issuer worker continues pending work without another IdP
request. Existing issuer state requires explicit private preparation with old
writers stopped. See [source preparation](CELLAR.md#membership-source-preparation)
and [current limits](REFERENCE.md#membership-source-foundation-development).

Validation passed: 72 affected native/HTTP server checks, one isolated RustFS
Auth/Catalog/issuer component check, and UI typecheck, 8 unit tests, 9 focused
browser tests and production build. Production-process and Kubernetes
qualification remain open. Auth construction performs no provider requests, so
same-root restart can retain valid durable sessions and continue SCIM/audit work
while the IdP is unavailable. New sign-in and provider-logout verification still
require live, verified provider discovery and signing keys; no stale-key fallback
or offline enrollment is provided. Full process outage qualification remains a
separate gate.

OIDC providers can also revoke an identity's Crab browser sessions and derived
Git tokens through the documented back-channel logout endpoint. GitHub OAuth
uses the same server-side browser session contract but does not provide signed
OIDC logout tokens. The exact API, catalog, and identity contracts are in
[Team sign-in](REFERENCE.md#team-sign-in).

## Browser file command recovery

File create/update/delete and multi-file upload require one nonnil `request_id`.
The Repository Cell freezes qualified actor, canonical input digest, catalog-relative
placement, first Git author/time and one intended ref edit. Content stays in the
HTTP/Git owners; no file bytes enter native command envelopes or documents.
Only the canonical capsule plan receipt proves commitment. A matching retry checks
current authorization, archive and captured placement before returning the original
commit, ahead of mutable HEAD/path checks. An attempted plan without proven
commitment remains uncertain; never replace its UUID or infer rejection from a
missing response. Exact recovery does not repeat publication hooks.

Stop old writers and back up the full root/external keys before running private
`cells prepare-file-commands --owner OWNER --name NAME` on existing repositories.
New Cells initialize the metadata directly. Preparation creates no historical file
receipts; tagged clients without request UUIDs must refresh after coordinated UI
upgrade.

Before submission, create/edit text drafts retain their name, text, message and
commit target in this account’s tab storage. Automatic restoration requires the
same repository UUID, operation, branch, head, path and blob; stale-source drafts
stay available from root recovery for review/export/discard. Unsaved text remains
exportable in memory when storage fails, and no command is sent until both draft
and submission checkpoints are durable. Exact acknowledgement clears only the
captured draft copy, including after the editor has unmounted.

The account-bound tab journal retains exact text commands and compact upload
manifests; binary bytes stay in memory. Upload recovery requires reselecting the
original files and verifying their names, sizes, SHA256 and reconstructed wire
identity before HTTP. Reload never retries automatically. Storage failure blocks
HTTP and keeps an exportable volatile copy; access failures retain the original.
The UI typecheck, nine draft/journal units, thirteen focused file browser checks and normal
production build passed. Native/server and real-process Chromium regressions are
authored but unrun; actual RustFS/process and repository-GC qualification remain open.

## Browser navigation

`GET /api/repos/{owner}/{name}/file-preview` is the first-party inspection route.
It returns pinned identity, Git representation size/mode/classification, and an
explicit preview state. Above 1 MiB it returns `omitted_size` using bounded object
metadata without reconstructing the full blob or guessing its encoding. Smaller
representations are verified before returning inline UTF-8, binary or unsupported
encoding state. Pointer previews contain their Git bytes, and symlinks are not
followed. Raw/asset reads keep their existing limits. Released `/file` and Diff
keep their inspected-text/truncation contract.

Metadata retains the tagged reader's full encoded-entry CRC verification. It
can therefore download complete compressed entries, and delta descriptors require
their existing bounded validation. Size omission avoids reconstructed blob bytes
and their response charge; it does not promise zero payload I/O.

Preview and raw `/blob` responses opt into `Cache-Control: private, no-cache`.
Quoted strong ETags identify each representation separately. Preview identity
includes its policy, mode/classification, commit and generation; raw identity
identifies exact Git bytes. Both use identity coding, without content negotiation
or compression. `If-None-Match` supports weak comparison, lists and `*` after
current authorization and visible-path resolution. `If-Range` requires an exact
strong ETag; other values return the complete verified body. Unsatisfiable raw
ranges reject against authenticated size before reconstruction. Cold packed-Git
ranges still require a complete verified object. Other responses retain their
existing cache policy, normally `no-store`; browser Fetch owns revalidation and
retained response bodies.

Unconditional full Git downloads use their existing single verified-body read;
they do not issue an extra metadata CRC fetch. `Server-Timing` separates capture
(`open`), query (`read`), encoding including CPU admission (`encode`), and handler
total. The HTTP qualifier retains these independently from headers, first body
byte and completed client latency. Its observer records provider operations,
process RSS, managed bytes and work drain. RSS plateau qualification requires
at least 600 seconds; shorter functional checks retain peaks without claiming
steady-state proof.

Browse admission remains 16 requests, with at most 12 bulk reads/followers.
Refs, tree/name search and bounded previews retain four slots under bulk load.
Excess work fails immediately with the existing busy response. Response frames
retain admission until their last transport owner releases them. Shared blame
uses one producer with independent waiter budgets; serialization retains its
managed result and byte admission, rendering one range at a time.
Preview and blame JSON use bounded 64-KiB output chunks under the unchanged
8-MiB response limit. Typed previews and blame replies reserve an escaping-aware
output bound, rounded to chunks, including blame's lossy text and message hex.
Replies bounded to one chunk encode on the request task, so bulk CPU work cannot
delay their serialization; larger replies retain CPU
admission. Each transport-held chunk retains the complete output reservation
until its last owner.

CPU admission follows measured process job credits, capped at 16. Disposable Git
cache byte caps scale to at most one eighth of effective process memory, up to
their existing defaults; the shared reader adds 128 MiB transient capacity.
The 1 GiB minimum therefore admits at most 256 MiB of managed Git allocations
with one CPU job when one job credit is available. This excludes Cellar,
provider/TLS internals and other process overhead; it is not a whole-process RSS
guarantee. Private metrics expose admission by class, active CPU/origin/blame
work, managed resident capacity and cache-map occupancy separately.

Repository pages use GitHub-style paths. **Code**, **Issues**, **Pull requests**,
**Activity**, and **Settings** appear in that order; commit history lives under Code.
**Go to file** (keyboard `T`) opens file search, and **Add file** offers the
existing create and upload actions.

Captured workflow Results, comparisons and report authoring live in Crab V2
Desktop. Exported immutable HTML reports remain viewable offline. The Git web UI
does not expose a Results workspace or repository Results route.

Issue and pull-request list rows show their opening, closing or merge-completion
time, with relative dates and keyboard-accessible exact-time tooltips. Later
edits keep the original closure time; reopening clears it. Prepare existing
native repositories with `cells prepare-pull-state --owner OWNER --name REPO`
before reopening traffic. Historical times come only from matching activity;
missing evidence stays unknown. No discussion-index rebuild is needed.

Pull requests can be created as drafts, converted to drafts, and marked ready
for review. Draft badges appear in lists and details; merge admission rejects
drafts and stale readiness changes. Authors or writers manage readiness, and
conversion is blocked while a merge is pending.

Writers can dismiss an approval or change request with a required explanation.
Protected branches require an administrator. The conversation retains the review
and reason; merge requirements and list/sidebar summaries stop counting that
exact decision. An uncertain retry keeps its original intent, including after
archive or loss of Write access while Read access remains. Prepare existing
repositories with `cells prepare-review-state --owner OWNER --name REPO` before
reopening traffic. No discussion-index rebuild is needed.

The reviewer sidebar searches current members by public handle or display name,
selects stable actor UUIDs, and links public profiles. Triage or write authority
is required to request, cancel or re-request reviews. Submitted reviews fulfill
matching requests; stale changes require explicit reload. Fulfillment does not
imply approval or current-head validity. The sidebar includes uninvited reviewers,
keeps approval decisions separate from later comments, and distinguishes an
outdated review from a missing head. Existing discussion indexes require
`cells rebuild-search` for current format 13 before serving. Branch protection rules stay separate.
The “Review changes” dialog keeps submission stable while the diff loads and
pins a review to the inspected commit. A changed head requires comparison
reload and explicit draft rebasing; retries use the native submission ledger.

Stable qualified account UUIDs now exist independently of public profiles.
Private `cells register-accounts --identities-file` registration creates no
username or permissions; later enrollment keeps the same UUID. Existing native
Directory format 1 needs explicit `cells migrate-directory`, which preserves
profiles and resumes bounded work after interruption. `cells directory-status`
reports preparation state. Update peers together; repository records and the
search index are unchanged. Assignment and native grant migrations remain work.
See [account preparation](REFERENCE.md#prepare-and-use-account-profiles).

Issue/PR authors share public profile links across lists, details, comments,
reviews and inline conversations. Renaming keeps the actor UUID and historical
source attribution. Prepare Directory before serving these responses; missing
preparation produces a visible error, and profiles grant no access.

Issue navigation separates personal filters from Views, Projects, Milestones and
Labels. Views save each account’s issue queries, sort and direction in native
Directory storage; they remain private and sync across browser sessions.
Version checks reject concurrent edits without discarding the draft. Mentioned
opens repository-scoped mention notifications; Recent activity sorts open issues
by latest update.

Issue and PR lists include a searchable Labels menu with colors, descriptions,
multiple selections, exclusions and a no-label option. Choosing labels requires
all selected labels; Alt+click or Alt+Enter toggles exclusion. The menu stays
open across result refreshes, while stale counts and rows clear. Native choices
preserve other filters and conditional boolean groups. Recent personal label
suggestions remain unfinished.

Issue and PR lists include a searchable Milestone filter with open/closed
choices and a no-milestone option. It preserves boolean queries, sort and
pagination semantics and searches the complete native catalog. The search box
also accepts `milestone:"title"`, `-milestone:"title"` and `no:milestone`, with
native suggestions. Existing indexes need explicit `cells rebuild-search`
preparation for discussion index format 3; canonical collaboration data remains
unchanged.

Search also accepts `author:username`, `-author:username` and `author:@me`.
Usernames resolve through current public profiles; `@me` works before enrollment.
Created by me and Authored by me are native filtered views with URL/reload,
state and sort support. Author suggestions search indexed public handles; names
never act as identities or grants. Format-1/2 indexes need an explicit rebuild
before serving the new lists; update fleet peers together.

Repository members can receive Triage access in Settings → Members. It permits
issue/PR state changes, existing metadata assignment and review requests while
code publication, merging, catalog definitions and administration retain their
separate permissions. Issue state controls use `can_close` independently of
`can_edit`. Existing schema/index data needs no rebuild; deploy peers together
for the updated native edit input. Full role and organization authority parity
remains tracked in the collaboration plan.

Pull request conversations show merge requirements above the comment editor.
Choose a merge method, review the commit message, and confirm the merge; an
uncertain publication can be retried using the original submission.

Request timing widgets are hidden by default. Add `?powerbar=1` to a browser
page (or `&powerbar=1` when it already has a query) to show component timings.
Each timing badge outlines its complete widget; hover the badge to highlight
that boundary. Nested outlines identify nested requests contributing to a view.
Expand a widget to inspect its API URL and the server's `Server-Timing` header.

The displayed duration includes network transfer and JSON parsing, not React
rendering. In-app navigation retains the flag; `powerbar=0` disables it.

| Page | Path after `/{owner}/{name}` |
| --- | --- |
| Repository default branch | Root |
| Directory or file | `/tree/{ref}/{path}`, `/blob/{ref}/{path}` |
| File blame | `/blame/{ref}/{path}` |
| Commit history or detail | `/commits/{ref}/{path?}`, `/commit/{oid}` |
| Issues or new issue | `/issues`, `/issues/{number}`, `/issues/new` |
| Pull requests or detail | `/pulls`, `/pull/{number}` |
| Pull request tabs | `/pull/{number}/commits`, `/pull/{number}/files`, `/pull/{number}/checks` |
| Original commit on a merged pull request | `/pull/{number}/commits/{oid}` |
| Repository activity | `/activity` |
| New pull request | `/compare/{base}...{head}` |
| Releases or release detail | `/releases`, `/releases/tag/{tag}` |
| Release creation or editing | `/releases/new`, `/releases/edit/{tag}` |
| Branches, tags, or labels | `/branches`, `/tags`, `/labels` |
| Settings | `/settings`, `/settings/branches`, `/settings/access` |
| File creation, upload, editing, deletion | `/new/{ref}/{directory?}`, `/upload/{ref}/{directory?}`, `/edit/{ref}/{path}`, `/delete/{ref}/{path}` |

Account pages live outside repository routes: `/-/profile` edits the signed-in
account's public profile; `/-/users/{actor-uuid}` shows its stable public URL.
The header's profile icon opens account settings. Initialize the shared directory
before serving profiles or nonempty issue/PR lists, using
`cells initialize-directory` against the running private mTLS listener. Existing assignment data also requires explicit
`cells migrate-assignments` and a current-format `cells rebuild-search`; nonempty records
need qualified-identity mappings. See [assignment preparation](CELLAR.md#assignment-preparation).
Users choose a username and display name; authentication claims are
never published as profile fields. Changing a profile grants no repository or
organization access. `-` is reserved as a server route owner.
Issue/PR list authors link enrolled profiles by stable UUID and show their current
handle; unenrolled authors keep their recorded display name. Detail/comment/
review attribution and additional participant predicates remain unfinished.
Assignee metadata links public profiles; list filters support usernames, `@me`,
`*`, `no:assignee` and explicit `actor/UUID` values. The searchable Assignee menu
and assigned-to-me sidebar use native queries. Existing derived indexes require
a format-8 rebuild; canonical assignments remain format 2.
PR lists also support `review-requested`, `reviewed-by`, `review-involves` and
`user-review-requested` with a public username or `@me`. The Reviews filter and
Review requests sidebar use those native relationships; submitted reviews leave
pending results and retain review participation.
`commenter:username` and `commenter:@me` find conversation comments, submitted
reviews (including empty approvals), inline threads and replies. Opening an issue
or PR alone does not count. Public username completion uses the same current
qualified identity as author/reviewer filters. Mentions and `involves` remain unfinished.
Text searches include titles, descriptions and all five contribution types. Use
`in:title`, `in:body`, `in:comments`, or `in:title,body` to select fields. Native
FTS updates with comment edits and deletion cascades. Author names require the
explicit `author:` filter.
Issue and PR search also accepts `comments`, `reactions`, and `interactions`
counts: `comments:>=3`, `reactions:0`, `interactions:5..20`, `comments:10..*`,
or `-reactions:>0`. Interactions sum conversation comments and reactions on the
issue/PR itself. Inline review replies and reactions to individual comments are
not included. These filters use the existing transactional index without a new
preparation step; search completion offers examples.

Generated links encode a slash-containing ref as one URL segment. Pasted paths
with unescaped ref slashes resolve against the longest known ref. Raw Git
filename bytes are percent-encoded without UTF-8 replacement; literal percent
signs remain distinct from escaped bytes. A tag sharing a branch name retains
its full ref namespace.

Named-ref navigation keeps its branch or tag while data
reads remain pinned to the resolved commit OID. On a file page, keyboard `Y`
replaces the ref with that OID, preserving the path and line fragment, following
[GitHub's permanent file link convention](https://docs.github.com/en/repositories/working-with-files/using-files/getting-permanent-links-to-files).

Deep links survive direct reloads through the embedded asset handler; service
and asset namespaces retain their own 404 behavior. List filters and pagination
stay in query parameters.

Browser navigation query selectors (such as `view`,
`rev`, and `path`) and numeric release pages are rejected with “Page not found”.
Release pages address tags directly. The release tag API uses the existing
unique tag index and the same repository permissions and draft visibility as
numbered reads.

## Repository stars

`GET /api/repos/{owner}/{name}/star` returns `count`, `starred`, and `version`.
Anonymous public readers see the count without an account choice.
`PUT` accepts `{ "starred": true, "version": 0 }` through the browser session,
CSRF, current repository access, and UUID boundary. Read access is sufficient;
archiving does not freeze personal stars or notification preferences.
The Repository Cell commits the qualified account's desired state and aggregate
count together. Repeating the same choice is idempotent; a stale opposite choice
returns a conflict. GitHub-compatible repository metadata reports the same count
and viewer state. GitHub star mutation/list APIs are not exposed.

Uploaded SARIF reports remain available at `/<owner>/<repo>/settings/security`;
Crab does not schedule a scanner itself.

## Build and run

For a new S3-backed Cell deployment that requires every acknowledged mutation
to have an exact object root, set `durability = "object"` in `[cells]` on every
node. This uses the existing object publication proof and does not recruit
durability-log followers. The default `fleet` profile can acknowledge a
follower-fsynced cut before the object root is published.

Switching a running fleet requires draining its old owner sessions, proving object coverage of
their accepted cuts, and retiring their logs before relying on the all-node-loss
contract.

Reads use the authoritative owner; configurable replicas and explicit replica
reads are retired in the Cellar migration.

To run one private container with your own S3 bucket, use the
[single-container quick start](deploy/README.md#run-one-container-with-your-aws-bucket).
Only `AWS_BUCKET` and standard AWS credentials are required. The image generates
configuration and a persistent peer identity, discovers the region, prepares the
account directory, and runs the embedded UI through its bundled proxy. Publish
only on host loopback; team deployments require explicit browser authentication.

For the fastest local start, use Docker Engine with Compose v2:

```sh
docker compose --file crates/crab-server/deploy/compose.yaml \
  up --detach --build --wait
```

Then open <http://127.0.0.1:8788/demo/hello>. The stack creates a persistent
local object store and demo repository automatically. See the
[Compose operations guide](deploy/README.md#start-locally-with-docker-compose)
for repository commands, configuration overrides, and safe teardown.

To build outside Docker, run from the repository root. You need Node 22.12+,
Rust, an existing bucket, and storage credentials. Build the frontend first:
`build.rs` embeds its output.

Choose a unique Cargo target directory for this checkout on the mounted workspace
volume, following root `AGENTS.md`. This example uses `/Volumes/Workspace`:

```sh
export CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-server-dev
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build -p crab-server --release --locked
```

Create a configuration using the
[development example](REFERENCE.md#run-the-current-development-build). Select
one `s3://`, `gs://`, or `az://` storage root and configure ambient workload
credentials. Then create a cataloged repository and start:

```sh
"$CARGO_TARGET_DIR/release/crab-server" --config /path/to/server.toml \
  repository create --owner team --name project --prefix team/project
"$CARGO_TARGET_DIR/release/crab-server" --config /path/to/server.toml \
  storage-probe
"$CARGO_TARGET_DIR/release/crab-server" --config /path/to/server.toml \
  cells capacity --json
"$CARGO_TARGET_DIR/release/crab-server" --config /path/to/server.toml serve
```

`repository create` publishes the initial native Cell before marking its catalog
entry ready. `repository adopt` initializes an empty collaboration Cell for an
existing Git repository; it does not import application data from another runtime.
`cells capacity --json` reports admission limits. `cells runtime` reports the
native runtime version. Existing native repositories require
`cells rebuild-search --owner OWNER --name NAME` against the running private
mTLS listener before admitting traffic with the indexed discussion lists. The
command resumes an interrupted rebuild without changing domain records.
Before serving account profiles or nonempty issue/PR lists, run
`cells initialize-directory` against that same running listener. It initializes
a separate native Directory and leaves
repository records unchanged; users enroll their own profiles afterward.
The supported management surface and retired commands
are listed in [CELLAR.md](CELLAR.md).

The bucket or container must already exist. `repository adopt` can publish an
existing canonical repository; it does not convert arbitrary objects into a
Crab repository. Every replica discovers catalog changes without a restart.

Existing Git root format 1 requires an explicit offline upgrade before this
release can write it. Stop and drain **all** serving replicas, mirrors, gateways,
maintenance, direct CLI/SDK and coordinated writers using that repository,
including older binaries. Keep object storage available and preserve the complete
storage root and matching external secrets before the transition. From a process
with the deployment's configuration and workload credentials, run:

```sh
"$CARGO_TARGET_DIR/release/crab-server" --config /path/to/server.toml \
  repository upgrade-format --owner team --name project
```

The command resolves one existing catalog placement; no prefix override is accepted.
It preserves the repository's existing identity, Git history and native content,
upgrades through exclusive writer admission and the conditional root publisher,
and prints JSON containing the resulting `format`, `root_digest` and `ref_epoch`.
Retain that receipt with the exact binary/source version. SIGINT/SIGTERM requests
cancellation and awaits owned cleanup; after a lost reply, repeat the same command
while writers remain stopped. A current-format repository is an idempotent no-op.
Pending creation/import entries with an existing root are supported; their
application and job state remain unchanged. A reserved import root must match its
existing repository UUID identity contract. Missing roots fail actionably and
are never initialized by this command. A format upgrade alone cannot restore an
older import's missing full ref snapshot. Unpublished legacy jobs do not execute
Git; keep their pending root unupgraded and use the offline inspection procedure
in [Git imports](REFERENCE.md#legacy-imports-and-offline-unpublished-retirement).
A matching already-ready catalog outcome can still reconcile read-only. New
full-snapshot jobs may resume through their original UI after any separately
required format upgrade.
The metadata/frontier bound is 2 GiB, matching repository adoption. This operation
does not prepare collaboration schemas, start Cellar/listeners, or provide a
rollback. Reopen traffic only with compatible binaries after every selected
repository has a successful receipt; see the
[coordinated replacement procedure](deploy/operations.md#replace-a-version-or-restore-a-deployment).

Without authentication, the server accepts only loopback listeners and trusts
the local operator. Team deployments need [OIDC or GitHub OAuth configuration](REFERENCE.md#team-sign-in)
and a canonical HTTPS origin. For container deployment, use the
[deployment profiles](deploy/README.md),
[container instructions](REFERENCE.md#run-the-container), and
[example configuration](deploy/server.example.toml).

## Browser downloads

Browser downloads can also use the separate [logical-file CDN deployment](deploy/downloads/README.md).
Set `[downloads].url` after deploying its edge authorization gate. Download
actions redirect LFS and native Crab/Xet payloads to the edge; previews and
S3 readers retain their byte responses. The directory table shows logical sizes,
storage badges and commit-pinned download links. This browser delivery path
uses the existing readers and does not promote physical-storage CDN scopes.

Without `[downloads]`, both formats stream directly from Crab to the browser's
download manager. The ignored `browser_downloads_large_lfs_and_xet_without_cdn`
qualification clicks the real directory actions against local RustFS/S3 storage,
downloads 2 GiB + 12,345 bytes per format, checks the saved SHA-256 and filename,
and verifies two-request range resume, HEAD metadata, invalid ranges and denied
anonymous access. It prepares nonrepeating bytes with the native Xet publisher;
payloads are not mocked or assembled in browser JavaScript.

Run with built UI assets, `agent-browser`, Docker and the AWS CLI, using this
checkout's external Cargo directory. Allow 16 GiB of scratch space. The runner
starts an isolated RustFS container bound only to loopback, stores its data on
the mounted workspace, and removes its container and payload data on exit.
It retains `browser-origin-downloads.json` and a directory screenshot in that
target directory on success. No cloud account or CDN is needed.

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-your-worktree" \
  python3 crates/crab-server/tests/qualify_browser_downloads.py
```

This local origin proof does not qualify a cloud provider, proxy timeout,
deployed CDN, or a browser engine other than the Chromium used by the harness.
The native CloudFront runner, isolated AWS resources, required credentials and
cleanup command are documented in [live AWS browser qualification](deploy/downloads/README.md#live-aws-browser-qualification).

## Provider CDN qualification

Build with `--features provider-cdn-qualification` to test CDN delivery for
verified repository reads. Bind the exact physical catalog prefix, including the
root from `storage.url`. For example, a server rooted at
`gs://team-repos/repositories` can configure this private binding.

```toml
[storage.cdn."repositories/org/models"]
origin = "gs://team-repos"
base_url = "https://downloads.example.com"
access = "private"
approval_sha256 = "<reviewed private-binding receipt SHA-256>"

[storage.cdn."repositories/org/models".issuer]
endpoint = "https://auth.example.com/v1/credentials"
oidc_issuer = "https://login.example.com"
client_id = "crab-server"
token_cache_directory = "/var/lib/crab/server/issuer-tokens"
```

Use an installed Crab Auth login for the server process that authorizes
the exact full repository and deployment. Pin the same private approval
digest in the issuer. Explicit `access = "public"`
requires `export_origin` for a separate approved bucket or container in the
same cloud. To accelerate a public binding, add `publication` with the
absolute receipt `path` and publisher-reported `sha256`. Unlisted objects
use native storage. Storage origins can
be native S3, GCS, or Azure Blob Storage. Browser and native Git read
handlers authorize the requesting user, then verified immutable Git and full
LFS downloads can use CDN. Complete eligible LFS downloads can populate a
verified disk cache within the Cellar data directory. The service reserves
up to 512 MiB from its measured disk capacity for this cache while preserving
capacity for a Git receive. Partial LFS requests keep their native version
proof. Catalog and Cellar operations, ref controls, writes and maintenance
use the native storage paths. Container builds include `provider-cdn` and
enable only qualified scopes. Pass the checkout's full commit as the
`GIT_SHA` Docker build argument to capture build identity for qualification.
See [Plan 021](../../plans/021-provider-cdn-support.md) for the live
qualification requirements.

The repository HTTP smoke test covers full Git and LFS delivery with native
body reads blocked, a verified LFS cache repeat, native LFS ranges, and
Git and LFS rollback with the same ETags.
Run `ordinary_http_reads_use_verified_edge_bodies_and_keep_native_controls`
from the library test suite after building the embedded UI.

## Find the relevant contract

Read [CELLAR.md](CELLAR.md) for the native runtime, storage, and lifecycle
boundary. [DESIGN.md](DESIGN.md) covers Git publication ownership.

| Task | Read |
| --- | --- |
| Configure catalog, storage root, temporary space, and credentials | [Development setup](REFERENCE.md#run-the-current-development-build) |
| Start locally with Docker Compose | [Local Compose stack](deploy/README.md#start-locally-with-docker-compose) |
| Deploy on EKS, GKE, AKS, or ECS | [Deployment profiles](deploy/README.md) |
| Probe readiness and drain the service | [Container operation](REFERENCE.md#run-the-container) |
| Scrape metrics and define alerts | [Operations runbook](deploy/operations.md#observe-requests-and-capacity) |
| Understand browser APIs and publication ownership | [Application behavior](REFERENCE.md#repository-browser-and-application-apis) |
| Configure identity, membership, sessions, and protection | [Team sign-in](REFERENCE.md#team-sign-in) |
| Clone and fetch with scoped Git tokens | [Git HTTP reads](REFERENCE.md#git-http-reads) |
| Transfer LFS objects | [Git LFS](REFERENCE.md#git-lfs-transfers) |
| Push, handle uncertain publication, and inspect limits | [Native push](REFERENCE.md#native-git-push), [write design](DESIGN.md) |
| Work on issues, pull requests, reviews, or merges | [Collaboration](REFERENCE.md#issues-pull-requests-and-reviews) |
| Report CI results or enforce merge checks | [Statuses and checks](REFERENCE.md#commit-statuses-and-required-checks) |
| Use the GitHub CLI and GitHub API clients | [GitHub API](REFERENCE.md#github-api-and-the-github-cli) |
| Read and write catalog repositories with S3 clients | [Serve S3 to accounts](REFERENCE.md#serve-s3-to-accounts) |
| Serve gateway buckets from the same process | [Host the S3 gateway](REFERENCE.md#host-the-s3-gateway) |

Pull request Files changed views support durable inline review threads in
addition to the existing summary review. Members can anchor a comment to an
old or new line range, reply and edit their own messages, resolve or reopen a
conversation, and keep exact-commit conversations visible when a later push
makes them outdated. New-side suggestions use the existing exact-head
`/contents` mutation, so applying one creates the normal Git commit and keeps
branch/blob conflicts authoritative.

### Durable personal-token and S3-key preparation

After the account/session preparation below, stop old authentication writers,
back up the whole object root and external state key, then run
`accounts prepare-credentials` through private mTLS management. Inspect with
`accounts credential-status`. The existing `auth.state_key_file` must be durable
and identical on every replica; preparation pins its derivation key. Key mismatch
blocks request-based credential operations rather than creating a new namespace.
Loopback browser sign-in without a state key remains available; durable PAT/S3
issuance requires the key and completed preparation.

Preparation preserves format1 credential IDs, PAT digests, S3 salts, scope,
expiry and account revision without historical issue events. Already expired or
account-fenced records retain an explicit denied baseline, with no invented
revoker/time/event. Ambiguous unindexed material or more than50 currently valid
legacy credentials stops with a private family/credential-ID diagnosis. Review or
revoke those exact legacy records explicitly; preparation never repairs a grant
from a missing index. Restart resumes admitted conversion. Rollback restores the
whole previous root, state key and binary together; serving has no legacy reader.

PAT/S3 issuance now requires a request UUID and original `expected_sign_in_id`.
Only the acknowledged first invocation can receive its in-memory secret.
Duplicates and exact status/cancel return non-secret state; a lost secret requires
explicit cancellation/revocation followed by a new request UUID. The account's
complete inventory has at most50 reserved credentials per family, enforced by one
CAS index. Its read-only inventory separates issued credentials from indexed
Pending admissions, including their real request time, scope and expiry. A later
sign-in of the same account can cancel or revoke a listed credential by ID without
its lost request checkpoint. Activation can win that race, so this fences the
credential rather than promising it was never issued. S3 inventory and negative
recovery remain available with its listener off; new S3 issuance remains disabled.
A missing index is reported as `missing`, not an empty complete list.
Permanent terminal request records fence delayed writes; they have no TTL.
Retain credential authorities/material/indexes until their exact audit ACK and
canonical cleanup permit release. Ordinary browser logout leaves already-issued
PAT/S3 credentials valid; account revision changes and explicit revoke deny them.
Status and discovery cancel Pending admissions only after actual credential expiry
or an irreversible account fence, without fabricated issue/revoke events or browser
attribution. Such never-issued terminals may release reservations immediately;
Active revocations retain material/reservations until exact audit acknowledgement.
A Pending request not yet indexed consumes no inventory slot and cannot grant;
listing cannot cancel an unobserved delayed POST whose original request was lost.

### Account security audit preparation

Update all peers together and stop old authentication writers before this persistent-format upgrade. Remove
TTL rules for sessions, identity markers and Git children first; retain them until
exact audit acknowledgement and cleanup. Initialize/migrate
Directory, then run `cells prepare-security-audit` and
`accounts prepare-security-audit` through private mTLS management. The latter
converts legacy account objects in restartable eight-record frames, preserving
revision and independent operator/managed holds. It creates no historical events
and cannot recover qualified identities from old hashed keys. Such records remain
unbound until a future qualified mutation binds the same object. Serving reads
accept only AccountV3, MarkerV2 and the new static session/Git formats; they do
not migrate legacy records. New session/Git issuance and provider logout effects
require completed source preparation. The same command explicitly prepares sessions, Git
children, provider replay records and FlowV2 attempts in bounded resumable frames.
This upgrade retires outstanding legacy login attempts without historical events;
users start a fresh sign-in. Existing prepared sessions remain unchanged. Remove
bucket lifecycle expiry from `flows/` before enabling the new producer. Claimed
attempts discard their persisted nonce/verifier; terminal source/outbox records
remain until exact acknowledgement and canonical cleanup. No state key is added
to the existing loopback browser-login contract. Preparation
retains valid old parent/marker authority and does not reactivate orphan children.

Operator hold and managed lifecycle changes retain compact security events in the
same account CAS as the credential fence. Background reconciliation publishes them
to the explicitly prepared Directory sink. A negative change succeeds even during
an audit outage; a positive change waits while earlier events remain pending.
Private mutation replies distinguish committed `state` from `audit_delivery`.
Run `accounts security-audit-status`, `accounts reconcile-security-audit` (one
bounded frame), or `cells security-audit-status` to inspect preparation/delivery.
`cells export-security-audit` streams every page as JSON; `--csv` protects formula
cells, and paired `--issuer`/`--subject` flags filter an exact qualified target.
The export captures a recorded-sequence bound, so later outbox deliveries belong
to a subsequent export. The scope covers account changes, session activation/revocation, Git issuance and
batch fences, and identity-session fences from verified provider logout.
Git issuance records the exact repository UUID/access/close-issue scope, using
opaque credential/sign-in IDs. PAT/S3 issue and revoke events use their own
credential authority revisions. Admitted browser-bound login attempts record a
single known pre-admission rejection, with configured issuer, an opaque attempt ID
and fixed stage/outcome only. Unknown/unbound/replayed callbacks have bounded
counter telemetry, never an invented claimed identity. Once session admission
begins, an interrupted result is not reported as rejection. Repository deploy-token
issue/revoke events commit with their native ledger and identify the repository
UUID and actual browser sign-in, without an account target. Provider/process qualification of the
new credential formats is still required. For authenticated native/team/container
installs, run both commands before public ingress and run `team-preflight` to
verify sink/source readiness. Container entrypoint does not migrate authentication
state automatically; local-trust containers have no human credential preparation.

Deploy-token audit uses native ledger format2. Stop old writers and retain the
whole root before preparing each existing live or deleted Repository Cell:

```sh
crab-server --config server.toml cells deploy-audit-status --repository REPOSITORY_UUID
crab-server --config server.toml cells prepare-deploy-audit --repository REPOSITORY_UUID
```

Prepare the shared security-audit sink first. Conversion preserves token IDs,
digests, versions and expiry and creates no historical events. Ordinary serving
requires prepared state; a new Repository Cell initializes the empty format.
Issuance reserves one future revoke event/revision per grant within64 total
outbox-plus-grant slots and128KiB. Pending delivery can backpressure issuance;
revocation uses its reservation without waiting for the sink. Acknowledgement
removes only the exact event ID/digest after a nonzero native sequence reply.

The existing background/private reconciliation shares a16-visit frame:
Account, Session and SCIM each receive up to three visits; PAT, S3 and Flow each
receive up to two; one Repository Cell gets one pending-event attempt. Failures rotate too. Repository delivery stays
active with authentication disabled and includes deleted/personal-fork tombstones;
restore-window expiry is not physical purge. Fleet sweep latency and capacity
remain unqualified. The new deploy regressions and real RustFS process smoke
require reviewer execution; source existence alone is not working qualification.
### SCIM desired User deletion audit

SCIM Snapshot format2 commits one deletion delta with the false-to-true desired
User tombstone, including an already-inactive User. Its qualified private target,
resource UUID and deleted resource version are attributed to provisioning; this
adds no account activity transition. Stale If-Match and duplicate404 behavior is
unchanged. Every undeleted User reserves a future deletion event and version, retaining
queued requirements and actor/proof checkpoint space until the admitted work
finishes; recreating the same resource UUID waits for the previous exact audit ACK.

Stop old provisioning writers and back up the whole root plus external keys,
then run `provisioning status` and `provisioning prepare` through private mTLS
management before enabling format2 writers. `team-preflight` requires this issuer
readiness when `auth.scim_token_file` is configured; a fresh empty issuer is Ready
without creating source state. Preparation alone reads format1,
preserves captured work, consent, counters and evidence, and adds empty audit
slots without historical events. Unreservable source bytes or resource versions
require operator review; serving does not decode the old format.

Delivery is independent of projection settlement. Exact event-ID/digest/nonzero
sequence ACK clears only delivery metadata by Snapshot ETag CAS, without spending
provisioning or resource revisions. The ordinary Snapshot revision counter remains
finite; this change does not remove its existing exhaustion boundary. Focused
source tests and the ignored RustFS process smoke still require execution before
claiming this slice works.

## SSO and repository access

Browser login supports a generic OpenID Connect provider. Configure a dedicated
client with a tenant/realm-specific issuer, Crab's external root URL and
`https://YOUR_CRAB_HOST/auth/callback` as the exact redirect URI. For example:

```toml
[auth]
provider = "oidc"
issuer = "https://sso.example.test/realms/company"
client_id = "crab"
public_url = "https://crab.example.test/"
client_secret_file = "/run/secrets/crab/oidc-client-secret"
state_key_file = "/run/secrets/crab/state-key"
```

IdP configuration belongs to the deployment's server TOML, rather than a
repository settings page. Restart the server after changing it. For local
browser login, use the [Keycloak development fixture](deploy/oidc/README.md),
which imports a public PKCE client, sample users and signed group claims.

Login metadata initializes on request with bounded single-flight discovery;
failed or cancelled initialization can retry. Session reads never query the IdP.
Registration is not offered until verified metadata has initialized in this
process; a direct registration request initializes it before checking support.
Service/storage readiness does not prove provider availability: verify a normal
sign-in separately, including on first enrollment.

Keep secrets outside the repository. The existing OIDC flow verifies the signing
key, issuer, audience/authorized party, expiry, nonce and PKCE exchange. Identity
is the provider's stable subject, qualified by the issuer; an email, display name
or group label never becomes a user identity.

In **Settings → Members**, keep explicit individual grants and add **SSO group
access** grants. Map the provider's group IDs or full paths to the signed ID
token's `groups` array. Matching is exact and case-sensitive. Individual and
group grants combine using the highest of Read, Triage, Write and Admin. These
repository grants do not confer organization ownership or team administration.
The administration UI remains unavailable to repository Git credentials.

Read permits browsing/cloning and normal member discussion participation. Triage
adds discussion metadata/state management; Write adds code publication and
writer review/merge actions; Admin adds repository settings and access management.
Existing branch protections and archive policy still restrict these actions.
A Git token is limited by both its requested scope and current repository access.

Crab requests `groups` only when discovery advertises that scope, and requests
its optional ID-token claim. Configure the provider to actually include the claim:

- **Keycloak:** add a Group Membership mapper to the client's effective scopes,
  name the claim `groups`, and enable **Add to ID token**. Use full group paths
  when names could collide. See the [provider administration guide](https://www.keycloak.org/docs/latest/server_admin/).
- **Okta:** configure the application's/custom authorization server's ID-token
  group claim and an appropriate group filter. See [Okta's group-claim guide](https://developer.okta.com/docs/guides/customize-tokens-groups-claim/).
- **Microsoft Entra ID:** use the specific tenant's v2 issuer and configure
  application-relevant group object IDs in the ID token. Entra omits the group
  list above its token limit; restrict emitted groups to those relevant to Crab.
  See [Microsoft's claim reference](https://learn.microsoft.com/en-us/entra/identity-platform/id-token-claims-reference).

Missing groups grant no group access. Malformed or oversized membership lists
fail sign-in; distributed or overage claims grant no group access, and Crab never follows their
supplied URLs. Login group claims do not create organizations or teams. SCIM
organization enrollment requires separate explicit owner consent described below.
Assignee/reviewer candidate lists still use the explicit individual repository roster. The deployment currently has one configured identity issuer.

ACL edits apply at the next authorization check, including existing Git tokens.
IdP membership in an established session is a signed snapshot: sessions carrying
groups last at most **15 minutes**, bounded further by ID-token expiry. A new
login refreshes the groups; the existing subject-based back-channel logout can
revoke sessions and their Git tokens sooner. This does not claim instantaneous
IdP synchronization or atomic cancellation of already-admitted Cell mutations.
Keep at least one individual administrator; a group administrator cannot remove
the last one.

The revision-checked `PUT /api/repos/{owner}/{name}/members` replaces the complete
access list: `{expected_revision, members, groups}`. Each group is
`{group, access}`. Omitting `groups` is rejected, preventing an older client from
silently erasing new grants. The response includes current groups, `can_admin`
and `groups_supported`. Access changes and their audit outbox commit together.
The private `repository set-members` command deliberately preserves group grants.

## Trace issue creation

Use `POST /api/repos/{owner}/{name}/issues` to follow a collaboration request.
Read these sources in order:

| Source | Responsibility |
| --- | --- |
| [server/http/mod.rs](src/server/http/mod.rs) | Route composition |
| [server/http/boundary.rs](src/server/http/boundary.rs) | Host/session checks and mutation protection |
| [api/issues/mod.rs](src/api/issues/mod.rs) | Route body limit, request extraction, HTTP contract, and typed command/query invocation |
| [app.rs](src/app.rs) | Admission timeout, repository access, input validation, and HTTP error mapping |
| [cells/client.rs](src/cells/client.rs) | Typed requests through native ingress |
| [cells/application.rs](src/cells/application.rs) | Transaction, replay receipts, and native output gate |
| [cells/repository/issues/](src/cells/repository/issues/mod.rs) | SQLite transaction, submission reservation, number allocation, and typed outcome |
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
`assignee_ids` (stable actor UUIDs), and `milestone` (number or null). Setting any
initial metadata requires triage access. The targets must be available when the
native creation runs; selected metadata and milestone progress commit atomically
with the discussion at version one.

Generate a fresh submission ID for a new issue. If the response is lost, retry
with the same ID and entire original payload, including metadata: the reservation
preserves the issue number. Reusing that ID with different content or another
author is a conflict. A replay returns the current record and preserves later
metadata edits.

The Cell command commits and publishes before the handler loads label and
assignee presentation data. A lost or failed HTTP response therefore does not
prove that the write failed. Retry with the same submission ID and payload; a
new ID represents a new mutation. Unknown Cell outcomes remain distinguishable
from unavailable routing and contract failures in the HTTP error mapping.

## Admission ownership

A handler returning a response and a client finishing its response body are
different lifecycle events:

| Surface | Ownership |
| --- | --- |
| Collaboration middleware in [app.rs](src/app.rs) | Holds an application slot while producing the response; applies a 30-second handler timeout |
| Release download in [releases.rs](src/api/releases/mod.rs) | Moves a separate transfer permit and cancellation guard into the response stream |

Keep body-stream resources with the stream. The middleware timeout cannot stand
in for transfer deadlines or worker cleanup after a response has been returned.
The production server initializes eight process-local application slots and
four deployment-wide Git/LFS/archive/release transfer slots in
[server/mod.rs](src/server/mod.rs); test fixtures use smaller limits.

Archive downloads in [archive.rs](src/api/archive.rs) use a channel-backed ZIP body.
Traversal cancellation must fail that body: finalizing ZIP state for cleanup
must not turn an incomplete archive into a successful download.

## Work on this crate

Start with [AGENTS.md](AGENTS.md) for entry points, ownership, and invariants.
The main source path is `src/main.rs` → `src/cli/mod.rs` → `src/server/mod.rs` → request handlers;
publication continues into `crab-write`. The frontend lives in
[`packages/ui`](../../packages/ui).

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
session. See [account suspension](deploy/operations.md#manage-membership-and-sessions).
Repository construction initializes private cache and maintenance state. Settings
policy stays in `repository/settings.rs`; repository reads do not forward HTTP
settings operations. HTTP mutation families share one request identity policy in
`app.rs`; projection retains its own non-HTTP error contract.

Build the frontend before Rust checks. Focused HTTP authentication coverage:

```sh
cargo test -p crab-server --locked --lib auth::http::tests
cargo clippy -p crab-server --locked --all-targets -- -D warnings
```

Root `AGENTS.md` owns build directories and caching. Broader protocol, browser,
live-storage, and container qualification belongs in CI or a dedicated test
environment. See the
[verification commands and evidence](REFERENCE.md#current-verification);
component tests alone do not establish production readiness.

## Repository projects

Open `/{owner}/{name}/projects` to create a project from Team planning, Kanban,
Feature release, Bug tracker, Iterative development, Product launch, Roadmap,
Team retrospective, or a blank Table/Board template. Existing repository ACLs
apply: Read to view, Write to manage. Projects use native Cellar persistence.

Projects support saved table/board/roadmap views, validated custom fields,
workflow status/priority/dates, draft notes, current issue/PR references and links,
settings/README, archival and reusable repository templates. Repository Triage
access allows creating and linking sub-issues, changing or removing their parent,
and reordering siblings with the issue page's move buttons. Completion progress
updates as children close or reopen.
Creating/converting a project draft into an issue and assigning a parent are
atomic. Workflow status does not close issues or merge PRs automatically.

Both project scopes can filter item pages by priority. In the UI, **Settings**
→ **Views** saves a default priority for a table, board or roadmap view.
Matching item totals include the entire filtered result before pagination.

For an existing repository, update peers and explicitly run:

```sh
crab-server --config server.toml cells prepare-projects --owner OWNER --name NAME
```

See `CELLAR.md` for schema ownership, command recovery, bounds and access rules.

## Shared projects

Open an organization's Projects tab or
`/-/organizations/ORGANIZATION_UUID/projects` to plan across multiple repositories.
Members create projects; their creator and organization owners manage planning.
Link accessible repositories, add their current issues/PRs, and organize draft
notes with statuses, priorities, dates, custom fields and saved views. The
overview contains a project brief, lead, delivery status/health and timeframe.

Repository permissions remain independent. Shared readers without source access
see redacted items; linking a repository grants no access to it and never moves
or copies its issues. Existing repository projects retain their own ACL/model.
Fresh organization bootstrap prepares shared projects. Existing organizations
require `cells prepare-organization-projects --organization UUID --actor OWNER_UUID`
through the private mTLS listener after updating all peers; prepare teams first
when upgrading an organization that predates team authority. See `CELLAR.md`.

Both project scopes use independent item revisions: new items start with
`version: 0`; edits/removals carry the row's `version`. Collection revisions
still protect pagination and project settings. A same-item conflict retains the
browser draft and offers a saved-value comparison before an explicit retry.

The History view records actor, time, collection revision and changed fields.
`GET .../projects/{id}/history` reads newest first; `before=REVISION` reads older
entries and `after=REVISION` reads forward for workers, ten per page. Repository
access and organization membership still apply; restricted source references
and private identity claims are not returned.

Existing project Cells require the preparation commands above for item revision
format 2, even when the original project tables already exist. Preparation
resumes in bounded frames and does not invent history for earlier edits. Deploy
all peers and the embedded UI together.

Unconfirmed submissions are checkpointed before sending in account-bound,
per-tab session storage. Reload offers recovery with the original UUID, route
and payload; another account cannot replay it. Storage failure prevents a new
write. Closing the tab clears this browser checkpoint; permanent server decisions
remain available to an identical request. Unsubmitted item, creation, settings
and planning-property drafts retain their fields and captured revisions in the
same account's tab session. Resume, export or discard them from the project
workspace. A confirmed applied result clears only its matching draft; a rejected
or cancelled submission retains it. Storage failures preserve the current form
and expose retry actions before any new submission.

A new full-snapshot import into a format-1 destination requires the offline
repository format upgrade before writing. It refuses before saving a mirror token,
staging a new pack, or copying LFS bytes. An already-ready catalog outcome can
reconcile read-only. A legacy digest-only unpublished job cannot resume Git
execution; inspect its unchanged pending root before any format upgrade, as
described in the offline import recovery procedure above.

Release-asset uploads require the original request UUID, expected release version,
name, declared byte size and lowercase SHA256. Native reservations bind those
bytes before canonical storage writes. Existing repositories require explicit
`cells release-assets-status --owner OWNER --name REPO` and
`cells prepare-release-assets --owner OWNER --name REPO`: stop every old writer
and back up the complete root plus external keys first. Preparation converts
attached receipts in bounded frames and permanently retires old unbound Pending
IDs; it does not reconstruct requests deleted by an older version or fence an
old binary. New repositories initialize prepared. Current reads/downloads remain
authorized independently of preparation.

Writer-only numeric/tag release detail includes `pending_assets` (null while
preparation is required), containing only ID, name and original expected version.
The existing asset DELETE can cancel unfinished or not-yet-arrived requests by
ID using a reviewed current release version. Metadata-only cancellation releases
the filename and capacity without changing the release version or emitting an
asset event. Attached removal retains permanent request identity. Old UUIDs never
recreate removed/cancelled uploads; a deliberate replacement uses a new UUID.
Active and Pending reservations share the 96-asset bound. Content-addressed bodies
are not blindly deleted by cancellation/removal because other assets may share them.
