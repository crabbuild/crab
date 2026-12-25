# Implementing one CLI for Crab Server and serverless Git

**Proposed engineering plan · 2026-12-16 · baseline `5cc15cae4ab`**

Read the [command map and migration table](crab-server-cli.md) for the scope
of all 35 upstream families and the existing Crab commands. This plan covers
hosted development, independent direct storage and coexistence in one Git
checkout.

## Implementation progress

![HTTPS uses a Crab Server account. A crab:// remote uses the Git helper and storage credentials.](../../../diagram/crab-cli/remotes.svg)

Use [routing](#git-and-command-routing) for command dispatch,
[the implementation sequence](#implementation-sequence) for dependencies
and [acceptance tests](#end-to-end-acceptance-tests) for proof.

**Implementation status.** Phase A has moved the storage and data commands
and removed the obsolete administration client and desktop picker. See the
[upgrade guide](../../../crates/crab-cli/README.md#upgrade-serverless-commands)
for the new spellings.

The [RustFS smoke test](../../scripts/e2e/run_serverless_git_rustfs.py)
covers native and ordinary Git publication, a lazy reader, a cold eager clone,
file integrity, profile rejection, logout scope and alias migration. Release
qualification still needs packaged builds, tagged upgrades, failure injection
and provider coverage.

Phase B adds personal access token login, online status, local logout and
authenticated REST and GraphQL requests. The account-switching part of E
keeps one active identity and saved identities per origin in the encrypted
map.

Signing in again replaces the token for that identity.
`auth switch --hostname HOST --user LOGIN` validates the target before
changing the generation shared by Git and the API. Logout forgets all local
identities for the selected host.

### Browser sign-in

Phase E also adds [browser approval](../../../crates/crab-server/docs/sign-in.md#crab-cli-browser-approval).
Interactive login defaults to `--web`. The [CLI](../../../crates/crab-cli/src/cmd/hosted/device.rs)
prints a code and a same-origin URL on stderr. Use `--headless` to skip browser
launch. The [consent page](../../../packages/ui/src/app/device-login.tsx) asks
for explicit approval. The [server](../../../crates/crab-server/src/auth/device.rs)
issues a one-day `repo read:org` token through the same authority as Settings.
Manual login with `--with-token` remains available.
See the [CLI reference](https://crab.build/docs/cli/reference/crab-auth).

Phases C and D now include [Git credentials](../../../crates/crab-cli/src/cmd/hosted/git.rs)
and [repository commands](../../../crates/crab-cli/src/cmd/hosted/repo.rs).
The CLI supports explicit Git setup, personal and organization creation,
`--clone`, owner lists, detail and HTTPS cloning. The
[hosted scenario](../../scripts/e2e/hosted_git.py) runs a standalone
`crab-server` process with native Cells, a local HTTPS reverse proxy, a
temporary certificate authority and a test OIDC issuer.

It enrolls a user,
creates an organization and issues a PAT through the regular browser APIs.
An isolated CLI home gets the PAT over stdin and no object-store credentials.
The test compares commit IDs and file bytes after a stock Git push and a second
clone.

With Git LFS on PATH it also verifies a pointer in Git and the full
payload on disk. It checks duplicate names and unknown owners, a local checkout
failure after confirmed creation, logout and server-side revocation.

The [collaboration scenario](../../scripts/e2e/hosted_collaboration.py)
uses two enrolled identities on a private organization repository, then a
public organization repository and a contributor's personal fork. It covers
`org list`, label definitions and copying, issue triage, repository-scoped
search, a draft PR, checkout and diff, head-bound reviews, checks, merge,
guarded cleanup and independent verification of the resulting Git history.

See [the CLI guide](../../../crates/crab-cli/README.md#collaborate-on-crab-server).
The check fixture publishes 100 runs and a status, crossing native and GraphQL page
boundaries. `pr checks` requires `StatusCheckRollup.crabComplete`. Older
servers could report a successful partial total after the first 30 runs.
The resolver follows native `before` cursors in pages of 50 runs, rejecting
an incomplete scan.

Each GraphQL page recomputes the rollup, so a read at
the native limit of 100 runs plus one status takes two queries, each with
two native check-run page reads. There is no polling unless `--watch` is requested.

For same-repository PRs, `--delete-branch` requires the Crab extension
`GET /api/v3/repos/{owner}/{repo}/pulls/{number}/head-branch` before merge.
After merge the CLI refreshes the preview and posts the source UUID, version,
saved head and request ID to the same path. A cleanup retry cannot merge a
second time. PR cleanup refuses to delete a fork or retarget stacked branches.

Phase I adds [hosted repository administration](../../../crates/crab-cli/README.md#administer-hosted-repositories)
and [guarded API operations](../../../crates/crab-server/docs/github-api.md#repository-administration).
The [administration scenario](../../scripts/e2e/hosted_admin.py) uses two
accounts, Git and Chromium. It checks initial files, versioned edits,
rename and name reuse, archived push rejection, fork synchronization,
private fork deletion, public fork detachment and restoration through
organization settings.

### Deletion previews

A token deletion preview binds the repository UUID,
name version and catalog revision. Any catalog change can require another preview.

Each administrative preview and submission performs one exact catalog
lookup before the native operation. Metadata edits add no per-file object
reads or writes at any repository size. Forks use the native import path
plus a default-ref preview and a status read every two seconds for up to
five minutes. The CLI stops polling on exit.

The RustFS scenario exercises the normal 30-second request deadlines.
During one run on a busy shared volume, invitation acceptance took 29.9 s.
A loopback proxy observed 587 GETs, 10 HEADs, 25 LISTs, 543 PUTs and 87
DELETEs in that window, including background work. This setup step uses
the [full catalog transaction](../../../crates/crab-server/docs/cellar-architecture.md)
for membership changes.

After HTTP 504 during invitation acceptance, the
two-account fixture resubmits the exact decision with bounded backoff for
HTTP 429 while the original operation holds the policy lease. It verifies
the accepted state, recipient and successor version before continuing.
Other runs timed out during initial publication. Run scenarios sequentially in fresh
buckets.

The collaboration and administration fixtures drop successful
organization creation responses at the HTTPS proxy. Before cloning, the CLI checks the catalog
reservation ID on the readable repository. It makes at most five recovery
reads after an ambiguous creation and six after an ambiguous direct merge,
each sequence bounded to 30 seconds.

Neither operation replays a write.
A matching name alone cannot confirm creation. When templates were requested,
the CLI also requires a match on the rebuilt initial Git commit. Activation
and initial publication share a tracked task so a disconnected caller cannot
interrupt the handoff between them.

Phase I-B begins with remote selection, hosted Git push and ship,
[`repo create --source DIR [--remote NAME] [--push]`](../../../crates/crab-cli/src/cmd/hosted/source.rs) and
[Git LFS qualification](../../scripts/e2e/hosted_publication.py). Use
`--publication` with Git LFS installed. The client receives no bucket
credentials.

The test compares a 129 MiB file and Git commit in a new
clone. It also verifies remote collisions, recovery from a rejected initial
push, and refusal to stage oversized files without LFS tracking.

Hosted reads accept the server HTTPS URL in `crab clone` and the fetch remote in
`crab fetch` and `crab pull`. The read scenario checks
a shallow clone, a mixed checkout whose push target is storage, ordinary
and lazy Git LFS checkout, and revoked access.

### Hosted Xet transfers

The hosted test also checks
[negotiated Xet uploads](../../../crates/crab-server/docs/git.md#upload-changed-chunks-with-crab),
a 4 KiB edit, rejection of invalid batches and session recovery. Recovery
covers object data within a live server process. Ref and expected-tip
receipts and reconciliation of uncertain Git publication remain open.

Phase J adds [issue and PR operations](../../../crates/crab-cli/README.md#manage-issue-discussions)
through [guarded discussion endpoints](../../../crates/crab-server/docs/github-api.md#issue-and-pull-request-operations).
The [two-account scenario](../../scripts/e2e/hosted_discussions.py) checks
lock enforcement, pin order, transfers, linked branches, retargeting,
reviewer races, inline anchors, author-private drafts and publication.
It changes permissions while a merge waits for the queue and uses Git to
verify the commit merged after checks pass on a newer head.

Each preview and submission adds one exact catalog lookup. Previews read
one or two native resources per operation or reviewer page. The adapter
adds no per-file storage operations. Diff evaluation, ref writes and
background jobs use native paths. Checking transfer or merge progress
requires an explicit read from the CLI.

Phase K adds [snapshot reads](../../../crates/crab-cli/README.md#browse-hosted-files),
[workspace search and personal work](../../../crates/crab-cli/README.md#search-and-check-personal-work)
using the [native read routes](../../../crates/crab-server/docs/github-api.md#browsing-search-and-personal-work).
The [discovery scenario](../../scripts/e2e/hosted_discovery.py) compares Git
object IDs and binary bytes across a branch update, searches a historical
revision without the default branch index, and revokes repository access
between catalog, code, discussion and personal work pages.

Each repository read uses two exact catalog lookups around one native
snapshot operation. A directory page performs the existing bounded blob
metadata reads. File transfers stream the native body. Each workspace page
uses one native request.

The status overview requests three personal work
feeds and a selected relation requests one. Native work queries check
visible repositories on the server. Workspace code search scans at most
four repositories and 32 paths per repository on the unindexed path.
There is no idle polling or client-side repository traversal.

Phase L adds [project operations](../../../crates/crab-cli/README.md#plan-work-with-projects)
and [effective rulesets](../../../crates/crab-server/docs/github-api.md#projects-and-effective-rulesets).
The [planning scenario](../../scripts/e2e/hosted_planning.py) reads a CLI-created
board in Chromium, races item updates, revokes access to linked work and compares
an inherited rule with protected and unrestricted Git pushes.

Each read uses one native resource. Repository reads add two exact catalog
lookups for identity and access. Definition changes use one preview and one
submission. Existing item changes also fetch the selected row.

Linked work is resolved by the native service for the current page. Rule evaluation uses
the receive policy and reads the default ref when a selector depends on it.
The adapter adds no object-store scans, per-file requests or idle polling.

### Release commands

Phase M adds [hosted Git releases](../../../crates/crab-cli/README.md#publish-a-git-release)
through the [Crab token routes](../../../crates/crab-server/docs/github-api.md#hosted-git-releases).
The [release scenario](../../scripts/e2e/hosted_releases.py) uses a writer,
a reader, native browser requests and a fresh Git clone. It tests a moving
branch, draft privacy, interrupted upload recovery, mismatched bytes, stale
versions, publication and deletion.

Each release metadata read adds two exact catalog lookups around a native
read. Target resolution reads one root tree page with limit one. A mutation
or asset transfer adds one identity lookup before native dispatch.

Upload hashing reads the input locally before streaming it once. Storage uses the
existing native multipart write and digest-addressed download (one object
GET per download before retries). The adapter adds no object writes, scans,
per-file checks or background polling.

The wider qualification matrix below remains open, including live multi-peer
failover, stacked-branch retargeting, interrupted
operations, packaged upgrades and provider-backed CI in N.

Build the UI as described in the [server README](../../../crates/crab-server/README.md#from-source).
Use Git, OpenSSL 3, Caddy, the AWS CLI and either RustFS or `moto_server`
on PATH. Set `TMPDIR` to the test volume. The launcher creates an isolated
local bucket for each invocation.

The first command below after the build
tests direct storage. The second runs the hosted scenario on RustFS.
The third runs that same scenario with an in-memory S3 emulator. It still
executes the real CLI, Git and Crab Server binaries. The fourth runs the
two-account collaboration test on RustFS.

The [browser scenario](../../scripts/e2e/hosted_device.mjs) needs Node.js,
the UI dependencies and Playwright Chromium. It uses an isolated HOME,
captures the OS browser launch and drives the embedded page. The test pauses
the terminal after preview so Crab Server can restart between approval and
redemption.

It checks denial, a private push and fresh clone, switching between
two accounts, and revocation for both Git and the API. The administration scenario
uses the same Chromium installation for restoration.

```sh
cargo build --locked -p crab-cli --bin crab -p crab-server --bin crab-server
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --moto
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --collaboration
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --publication
export PLAYWRIGHT_BROWSERS_PATH="$TMPDIR/crab-browsers"
packages/ui/node_modules/.bin/playwright install chromium --only-shell
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --web-login
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --repo-admin
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --discussions
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --discovery
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --planning
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --releases
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --team
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --direct-lfs
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --failover
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --node-loss
```

The [team workload](../../scripts/e2e/hosted_team.py) creates two repositories,
edits one and pushes a tree with 500 independent 8 KiB blobs. Eight separate
checkouts using one identity run unchanged and incremental Git fetches,
then Git and Crab pulls after single-file pushes. The checks cover remote
tracking refs, unchanged worktree heads after fetch, fast-forwarded heads
after pull, clean checkouts and Git object integrity.

Hosted `crab fetch`
runs authenticated Git fetch,
or Git LFS fetch at HEAD when given include or exclude patterns. Direct
storage keeps file prewarming. Fetch and pull share the branch upstream
and origin selection order. Push also honors push-specific configuration.

The `--direct-lfs` scenario repeats the publication test through a separate
HTTPS origin for RustFS. It checks a signed whole-object PUT, signed GETs,
incremental chunk reuse, lazy checkout, ref-only fetch and revoked access.
See [delegated transfers](../../../crates/crab-server/docs/git.md#delegate-large-lfs-transfers-to-s3)
for deployment requirements and costs.

The `--failover` scenario starts a second server on the same bucket with
its own Cellar data directory. After the initial push and four clones, it
kills the original owner. Only the read probe retries while leases expire.

The test requires the exact published tip and repository description,
then continues the incremental push, fetch and pull sequence against the
surviving peer. This uses object durability and a single HTTPS entry point.

The [`--node-loss`](../../scripts/e2e/hosted_node_loss.py) scenario runs three
nodes with `fleet` durability. Six writers and two readers keep working while
each node in turn is killed, stopped and frozen. Every acknowledged commit must
be in a mirror clone afterwards, and again after all nodes were killed.

For a complete local pass, use the same prerequisites and run

```sh
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --all-hosted
```

The [suite](../../scripts/e2e/hosted_suite.py) isolates each scenario and
checks successful invocations against the installed CLI's Crab Server help
tree plus hosted clone, push, pull and ship. It reports counts, median and
maximum elapsed times for successful measured CLI processes. Timings include
startup and Git subprocesses.

Browser-driven invocations and separate race
probes are checked by their scenarios and excluded from those samples.
A failed scenario or a command with no successful invocation fails the suite.
This checks public verbs. Provider deployments, network partitions and
exhaustive flag combinations still need separate qualification.

### Local integration measurements

Before the team and failover scenarios were added, a run of the debug
binaries against a single local Crab Server and RustFS passed ten scenarios,
with 346 measured successful invocations across 102 commands. The results
below use the nearest-rank median. Each command
can include several modes, such as creating a repository with or without
a clone, and direct and scheduled PR merges.

| Command | Successes | Median (ms) | Maximum (ms) |
| --- | ---: | ---: | ---: |
| `auth status` | 8 | 26 | 27 |
| `org list` | 12 | 46 | 63 |
| `repo list` | 8 | 48 | 1574 |
| `repo view` | 8 | 101 | 793 |
| `repo create` | 19 | 5113 | 12435 |
| `repo clone` | 13 | 695 | 6473 |
| `pr view` | 6 | 102 | 426 |
| `pr merge` | 5 | 343 | 6663 |
| `ship` | 5 | 5500 | 22964 |

For the 129 MiB model, the [publication test](../../scripts/e2e/hosted_publication.py)
verified the original Git commit and SHA-256 in a fresh clone, then checked
the bytes after a pull.

The Xet receipt recorded 135,266,304 bytes in 17
payload PUTs on the first upload and 71,385 bytes in one after a 4 KiB edit.
The delta depends on chunk boundaries. These figures exclude catalog,
metadata and background object-store requests.

With `--direct-lfs`, the client sent the initial 129 MiB in one signed PUT.
Four signed GETs returned the full 129 MiB across clone, pull and cache
warming. The 4 KiB edit still took one incremental Xet batch.

Before checksum verification, two local RustFS runs used identical 129 MiB
inputs, debug builds and a counting proxy. The second run reversed the route
order. The table counts requests under LFS payload, receipt and staging
paths per push.

Counts were identical across runs for each route.
It excludes Git, catalog, background work outside those paths and the
asynchronous staging cleanup (one DELETE). Neither route listed LFS keys.

| Route | GET | HEAD | PUT | POST | Storage response bodies | Push | Median of three clones |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Server | 1 | 2 | 18 | 2 | 129 MiB | 36.94 s, 37.44 s | 7.29 s, 6.12 s |
| Signed | 4 | 2 | 3 | 2 | 387 MiB | 20.24 s, 28.36 s | 9.25 s, 8.99 s |

Times are in run order. The three storage PUTs on the signed route
include the staging write, copy part and receipt write. Verification of
staging and destination added two full reads. Clones used two GETs and
one HEAD on either route. The host was compiling during both runs.

### Signed LFS verification and clone latency

Crab Server checks the provider's SHA-256 and length independently at
staging and at the canonical destination. Only the destination can supply
the validator for a verification receipt. Git receive still hashes the
canonical bytes before publishing the ref. The RustFS `--direct-lfs`
scenario counts internal LFS GETs through the first signed download and
checks the commit and SHA-256 in the checkout.

For eligible download batches, the server checks up to four objects
concurrently. A matching checksum HEAD avoids a receipt GET. Older objects
without a supported checksum require an extra HEAD before ordinary
verification. The [transfer contract](../../../crates/crab-server/docs/git.md#delegate-large-lfs-transfers-to-s3)
describes the supported checksums and the scope of signed actions.

On RustFS 1.0.0-rc.1 the 129 MiB signed push went from four GETs
(including a receipt miss) and two HEADs to one GET and three HEADs.
This removed 258 MiB of response data per initial push.

Both versions used three PUTs, two POSTs, one asynchronous staging DELETE and no LIST
under the measured LFS paths. Temporary staging still holds one extra
copy until cleanup. These counts exclude retries and background work.

A separate test published 24 distinct 1 MiB objects and added 25 ms to
LFS HEAD and GET requests. Both server versions used the same RustFS
bucket. After a warm-up, each ran three fresh clones. The test verified
the SHA-256 of every file and checked for a clean Git worktree.

| Server | HEADs | Receipt GETs | Payload GETs | Median LFS batch | Median clone |
| --- | ---: | ---: | ---: | ---: | ---: |
| Before | 24 | 24 | 24 | 1.436 s | 3.249 s |
| With checksum HEADs | 24 | 0 | 24 | 0.176 s | 1.839 s |

These are local debug builds. A single large file offers no batch
parallelism. In the earlier traces the signed GET could finish faster
while checkout still took longer. Git LFS writes the local object and
Git populates the worktree on the same contended disk. Measure the entire
clone on the target deployment before projecting a wall-clock improvement.

Disk contention changes these timings substantially. In an earlier run
on the same shared volume, median create time was 21,854 ms and a release
target read returned HTTP 502. Profile catalog reservation and activation
separately from initial Git publication and clone before setting latency
targets. The sparse catalog test bounds native reads independently of wall time.

### Team transfer and recovery measurements

Two paired four-reader RustFS runs compared the same debug CLI against server
revision `62985f8c8cb` and the catalog, pack and transfer changes. These
runs preceded the discovery queue and CLI changes. A loopback proxy added
100 ms to each successful PUT and DELETE response.

The order reversed on
the second pair. The first pair shared the disk with builds. Counts cover
all requests starting within the measured command windows, including
background work, retries and multipart traffic. Bytes sum known request
and response body sizes. Timings are medians. Counts and bytes are totals.

| Operation | Samples per server | Seconds before → after | GET | HEAD | LIST | PUT | DELETE | POST | Bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Private create | 4 | 11.93 → 8.17 | 725 → 636 | 33 → 28 | 99 → 79 | 580 → 472 | 64 → 54 | 0 → 0 | 915354 → 768969 |
| Description edit | 2 | 1.55 → 1.09 | 69 → 56 | 5 → 1 | 8 → 7 | 27 → 24 | 2 → 1 | 0 → 0 | 47205 → 38387 |
| Incremental push | 6 | 8.18 → 8.17 | 3967 → 947 | 89 → 88 | 184 → 200 | 465 → 466 | 0 → 0 | 12 → 12 | 44562269 → 3223484 |
| Four concurrent readers per fetch or pull | 6 | 1.29 → 1.58 | 723 → 707 | 14 → 16 | 128 → 125 | 140 → 158 | 0 → 0 | 0 → 0 | 1297059 → 830361 |

The six pushes eliminated 2,988 individual 12 KiB capsule range reads.
The second pair, after builds finished, had median incremental push times
of 8.27 and 7.16 seconds.

A separate pair without injected delay after
builds finished measured 4.24 and 3.04 seconds. Transfer admission and
durable writes remain material costs. Four-reader results varied and
showed no consistent wall-time improvement. These samples establish
request costs for this workload only.

Hosted `crab clone`, `crab fetch`, `crab pull` and publication check the saved account and
the remote in one GraphQL query. The selected Git URL stays local. The
query binds the viewer ID and login, canonical repository name, HTTPS URL
and visibility. Publication also requires the repo scope, an unarchived
repository and write permission.

Git and LFS still authorize each request.
This avoids loading stars, merge settings and default branch refs before
Git discovery. In two local bursts of eight simultaneous requests with
the same injected delay, the full REST repository view returned 16 HTTP
502 responses. All 16 transport queries succeeded. The full repository
view remains sensitive to overload.

The final debug binaries completed three eight-reader runs with no client
retries. Times below cover each wave until the last checkout finished.
Each pull used a different commit. Host load varied between runs.

| Eight checkouts | Unchanged Git fetch | Incremental Git fetch | Git pull | Crab pull |
| --- | ---: | ---: | ---: | ---: |
| RustFS through the loopback proxy | 2.03 s | 2.80 s | 5.59 s | 1.79 s |
| RustFS with the 100 ms delay | 0.34 s | 0.76 s | 0.96 s | 3.01 s |
| Local RustFS without the proxy | 0.20 s | 0.81 s | 0.59 s | 1.24 s |

Without the proxy the three incremental pushes took 3.36, 3.24 and
3.28 seconds. A separate publication run verified the 129 MiB file by
SHA-256 after clone and pull. The 4 KiB edit required one 78,682-byte
payload PUT.

Severe disk contention can still exceed the request deadline. During one
injected-delay run the 95th percentile RustFS PUT took 3.36 seconds across
the scenario. The second create exceeded 30 seconds and the CLI could
not verify the outcome.

It reported the uncertainty without issuing a
second write. In the completed eight-reader run with the same injected
delay, the two creates took 7.62 and 7.61 seconds.

In two local abrupt-loss runs the surviving server returned the original
tip after 9.43 and 9.00 seconds. All four checkouts subsequently converged and
passed `git fsck --strict`. Separately, the three-peer RustFS fleet test
verified mutual TLS routing, graceful handoff and replay of original
receipts. Neither result bounds recovery time on a deployed fleet.

The sections below describe the complete target, including remaining work.

## What counts as done

An engineer installs the packaged `crab`, signs into a self-hosted instance,
creates a private repository, pushes a change, and gets it reviewed and merged
by a teammate. A second clone sees the merged bytes. A revoked credential
loses API and Git access. The workflow needs no `gh` installation, cloud
credentials, local Crab project configuration or direct access to Cells.

With the same installation and no server connectivity, a developer configures
a bucket, publishes a tracked binary and reconstructs identical bytes in a
fresh clone. Both ordinary Git and native Crab pushes must pass.

Signing in,
switching accounts or logging out of one service leaves the other usable.
Existing direct-storage checkouts need no URL rewrite, storage migration
or fresh clone. Retire the planned service administration client outright.

Deliver in three increments. The first two form the target daily developer
experience. Ship later capabilities individually as they pass their own gates.

| Increment | User outcome | Required work below |
| --- | --- | --- |
| Repository access | Preserve serverless Git. Add token login, Git setup, personal and team creation, listing, clone, push and discovery. | A–D including the direct and mixed tests |
| Daily collaboration | Browser approval, multiple accounts, issue triage, review, checks, merge and safe branch cleanup | E–H plus A–D |
| Administration and delivery | Hosted lifecycle, search, projects, releases and provider runs | Independent domain changes in I–N, with their prerequisites |

Only expose an implemented verb in help and completion. Every verb needs a
parser test, an integration test at its owning boundary and a packaged-binary scenario
that observes its effect independently. Every mutation additionally needs a
denied or stale case proving no unintended change. Do not count an HTTP 2xx
alone as success. Keep deferred families out of the parser.

## Client architecture

```text
Installed executable
  ├─ git-remote-crab → validate direct locator → storage provider
  ├─ mount helpers, Git filters, selected Git forwarding → existing protocols
  ├─ configure / add / hydrate → direct storage
  ├─ push / ship → selected Git remote → authenticated HTTPS or direct storage
  ├─ clone / pull → existing Git wrapper and applicable hydration policy
  ├─ storage / data → relocated handlers with existing provider credentials
  └─ hosted command → parse → select origin, account and target → execute → verify → render
                       ├─ Git credential helper → isolated account lookup → Git protocol output
                       ├─ HTTPS REST / GraphQL → Crab Server → native admission → domain owner
                       └─ Git subprocess → smart HTTPS / LFS → Git receive and publication
```

### Code ownership

| Owner | Implementation |
| --- | --- |
| [CLI entry](../../../crates/crab-cli/src/main.rs), [help](../../../crates/crab-cli/src/cmd/help.rs) and [parser tests](../../../crates/crab-cli/src/tests.rs) | Parse the effective command once, accounting for symlink invocation and global options. Keep output mode and schema selection beside dispatch. Isolate hosted startup before project environment loading, logging and first-run output. Preserve the special Git forwarding, helper, coordinator and mount startup contracts. |
| [Hosted commands](../../../crates/crab-cli/src/cmd/hosted/mod.rs) | Keep clap definitions, prompts, validation, request sequencing and rendering per family. Add modules as each family lands. The command owns partial outcomes and decides whether a second side effect is safe. |
| [HTTP client](../../../crates/crab-cli/src/cmd/hosted/client.rs), [repository selection](../../../crates/crab-cli/src/cmd/hosted/repo.rs) and [Git](../../../crates/crab-cli/src/cmd/hosted/git.rs) | Share origin/remote selection, authenticated HTTP, pagination and Git execution. Use the existing Tokio cancellation path and [CLI dependencies](../../../crates/crab-cli/Cargo.toml). Deserialize narrow response types. Keep GraphQL documents beside the operation and send variables separately. |
| [crab-auth token storage](../../../crates/crab-auth/src/token_cache.rs) | Share locking, encryption and atomic persistence mechanics with a distinct typed opaque-credential store. No HTTP command or server policy in this crate. |
| [Server router](../../../crates/crab-server/src/server/http/mod.rs), [GitHub API](../../../crates/crab-server/src/github/mod.rs) and [native dispatch](../../../crates/crab-server/src/github/native.rs) | Keep one path per operation. Add missing GitHub-compatible translations here. Re-enter the native HTTP boundary with the delegated principal and resolved UUID. Native owners retain grants, revisions, lifecycle, audit and publication. |
| [Account credentials](../../../crates/crab-server/src/auth/account_credentials/authority.rs) and [profile UI](../../../packages/ui/src/features/profile/personal-access-tokens.tsx) | Own credential issuance and revocation. Add consent in the embedded UI and use the existing session and security audit authorities. |

Keep the CLI independent of `crab-server`, the storage SDK and any external
`gh` process for hosted operations. The existing CLI still needs its storage
dependencies for other commands. Test the wire boundary with HTTP fixtures
instead of importing private server types into the CLI.

### Git and command routing

Keep dispatch deterministic. Select the handler from executable name and
parsed command before consulting credentials. There is no global server
mode, network probe to select a protocol or retry via a different service.

| Invocation | Resolution and owner |
| --- | --- |
| `crab repo clone team/models` | Resolve a hosted origin and account, validate the server's HTTPS clone URL, then run Git. Do not pass the shorthand through the direct clone wrapper. |
| `crab clone team/models` | A relative path stays local. Use `crab repo clone` for hosted shorthand. [Clone](../../../crates/crab-cli/src/cmd/clone.rs) uses a scoped helper for HTTPS clone URLs on signed-in hosts. Other Git sources keep ordinary Git credentials. Only `crab://` invokes storage setup. |
| `crab configure s3://bucket/models` | [Configure](../../../crates/crab-cli/src/cmd/configure.rs) initializes Git and the remote repository, installs drivers and sets tracking. [Init](../../../crates/crab-cli/src/cmd/init.rs) selects `origin` if absent, otherwise `crab`. Hosted setup must never call this path or repoint an existing storage remote. |
| Git clone, fetch or push | Git uses its selected transport. HTTPS uses Git credentials. For `crab://`, Git invokes [the remote helper](../../../crates/crab-cli/src/main.rs). Keep protocol streams free of prompts and banners. Preserve configured hooks and Git LFS. |
| `crab push [REMOTE]`, `crab ship --remote NAME` | [Resolve the Git destination](../../../crates/crab-cli/src/cmd/hosted/publication.rs) before reading project configuration. Use scoped HTTPS credentials for Crab Server or the [native pipeline](../../../crates/crab-cli/src/cmd/push.rs) for `crab://`. [Ship](../../../crates/crab-cli/src/cmd/ship.rs) checks the destination before staging. Preserve `--no-push`. |
| `crab pull --remote NAME` | [Pull](../../../crates/crab-cli/src/cmd/pull/mod.rs) selects an explicit fetch remote, the current branch remote or `origin`. Ignore push-only settings. Check the effective fetch URL and use the selected host login or the direct storage URL. Apply native hydration only to changed storage pointers. |

Preserve the [locator](../../../crates/crab-git/src/url.rs) distinction
between direct buckets and retired service URLs. Reject the reserved
`crab://crab.build/…` authority and exact authorities already identified as
service profiles before opening a store. Report the unsupported locator
and suggest checking the target with `crab doctor`. Never substitute a
bucket or guess an HTTPS repository. Do not classify a direct bucket by
the list of signed-in Crab Server hosts.

In a checkout with HTTPS `origin` and `crab://` remote `crab`, use
`crab push origin main` for hosted Git and `crab push crab main` for storage.
Use `crab pull --remote crab --branch main` for the latter.

A hosted `repo set-default` must leave Git upstreams and storage settings untouched.
For CLI-initiated hosted writes validate the effective Git push destination,
including push URLs and URL rewrites. Refuse multiple destinations or a
different repository before submitting. Never rewrite user Git config to
force the match.

Merely adding two remotes must not enable replication. Preserve explicitly
configured [mirror hooks](../../../crates/crab-cli/src/cmd/mirror/pre_push.rs)
as a separate workflow. A hook can publish to storage before a collaboration
push. A rejected collaboration push can therefore leave a completed storage
write.

Do not promise atomicity across them. A Git pointer alone does not
transfer its underlying chunks to a different store. Keep server-owned and
direct prefixes separate, with distinct access grants.

### Hosted target and credential resolution

1. Validate flags before network access. Accept `--hostname HOST[:PORT]`
   on hosted commands and `-R [HOST/]OWNER/NAME` on repository-scoped ones.
   A positional repository and `-R` must agree. Require an explicit host on
   first login. Normalize to an HTTPS origin, including a nondefault port.
   Reject userinfo, paths in host arguments, fragments and insecure schemes.
2. For explicit targets use their host or the explicit selector. Reject
   conflicts. Require a repository argument or recognized remote for
   repository-scoped actions. A login alone cannot supply a repository.
   In a clone, prefer a validated default set by `repo set-default`, then the
   sole recognized HTTPS remote on a configured host. Exclude `crab://`,
   local paths and unrelated Git hosts. Recognize both [Git layouts](../../../crates/crab-server/docs/github-api.md).
   Prompt on ambiguity in a terminal and fail with candidate names in scripts.
   A default names a remote and must be revalidated if its URL changes.
3. Outside a clone, infer only a single signed-in host. `repo create NAME`
   means the viewer's namespace. `repo list` means the viewer's own repositories.
   Never infer an owner for a write from a directory name. An unrecognized
   remote, `crab://` locator or retired profile cannot authorize a hosted call.
4. Resolve one active account per origin. Save the returned viewer node ID
   and display login. Bind account changes to the selected origin. If live
   identity differs, require fresh authentication before writing. Recheck the
   selected account generation before starting another write or Git phase.
   Never redirect an operation in progress to a newly selected account.
5. Keep credentials and selection in a private user-owned directory outside
   any checkout, separate from provider records. Store a versioned
   encrypted map of HTTPS origins to active accounts. Each entry contains
   the stable viewer ID, display login, PAT and a fresh generation ID.
   Lock only around local reads and atomic updates. Validate remotely outside
   the lock and compare generations before committing a change. Refuse
   corrupt or inaccessible storage. Never fall back to plaintext.

The [entry point](../../../crates/crab-cli/src/main.rs) selects the command
before loading layered `.env` files for storage commands. Hosted login and the helper must ignore project
environment files, repository credential paths and project-selected CAs.
The current `TokenCache::store` parses ID-token claims and `delete_all`
sweeps encrypted files in its directory. Isolate opaque PATs from both.
Test malformed records, concurrent switch/logout and credential persistence
across restarts on each packaged platform.

### HTTP, errors and output

Use HTTPS certificate verification. Keep enterprise trust specific to the
selected origin and require Git to trust that origin too. Refuse redirects
for authenticated API requests. Reconstruct next-page requests from the
original endpoint and validated opaque cursor. Validate origin, path and
unchanged filters.

Detect missing or repeated cursors even on empty pages.
Limit metadata requests to 30 seconds, 32 MiB decoded per response and
512 KiB GraphQL request bodies initially. Stream file and asset transfers
separately. Cancel outstanding work on interrupt.

Use one typed operation per route or GraphQL document. For `crab api` accept
a relative v3 resource or `graphql`, an explicit method and optional input.
Reject absolute URLs, traversal, alternate authorization headers and browser
routes.

Emit the raw successful response for scripts. Report transport and
GraphQL failures nonzero, including partial data with errors. Raw bytes,
diffs and the helper protocol have exclusive stdout. Do not mix them with
progress or envelopes.

For typed `--json` commands, reuse [Envelope](../../../crates/crab-cli/src/core/output/envelope.rs)
and [ErrorInfo](../../../crates/crab-cli/src/core/output/error_info.rs).
Use `server.<family>.<verb>` at version `1.0`. Keep moved commands' old schemas.
The proposed `crab repo create team/models --private --json` result looks like this.

```json
{
  "schema": "server.repo.create",
  "version": "1.0",
  "timestamp": "2026-12-16T12:00:00.000Z",
  "data": {
    "host": "git.example.com",
    "nameWithOwner": "team/models",
    "visibility": "private",
    "url": "https://git.example.com/team/models",
    "cloneUrl": "https://git.example.com/team/models.git"
  }
}
```

List payloads contain `items` and `hasMore`. Apply the requested total limit
before rendering. Use a stable `number` and `url` for issue and PR creation,
`headOid` and `state` for PR detail and `mergeOid` for a published merge.
Default human output prints the resource URL or a table. Keep diagnostics
on stderr. Reject interactive input in machine mode. Retain clap's own usage
errors before dispatch.

Extend [CrabError](../../../crates/crab-cli/src/core/error/mod.rs) with typed,
redacted hosted errors and preserve their sources. Review the full rendered
source chain and tracing output. Do not echo arbitrary request bodies,
sensitive headers, credential URLs or untrusted error text.

| Observed outcome | CLI contract |
| --- | --- |
| Confirmed requested result | Exit 0. For reads, empty results are valid. Missing checks are distinct from passing checks. |
| Invalid target, missing selection or noninteractive input | Configuration exit 6 before side effects. |
| Missing, expired or revoked login, forbidden action | Exit 7. Distinguish sign-in from insufficient permission. Never turn a concealed 404 into an existence disclosure. |
| Absent resource, validation rejection, failed or pending required checks | Operational exit 1 with a stable reason. Check inspection through `pr view` remains a successful read. |
| Proven stale version or head, partial multi-step operation | Exit 3 with structured conflict or partial details. Show completed steps, resource URL and next safe command. |
| Transport failure | Exit 5. If a write may have reached the server, mark its outcome unknown and automatic retry false. |
| Unsupported operation or incompatible response | Exit 8. Identify the required capability. Never retry through another protocol. |
| Interrupt | Exit 10. Stop polling or terminate the owned child. Preserve evidence of any submitted mutation. |

Only retry safe reads on transient failures, at most twice within the deadline.
Treat `202` indexing as pending. A typed, bodyless GET that expects 200 can
retry the first HTTP 502 once, before streaming any bytes. Respect a numeric
`Retry-After` or wait 250 ms when absent. All attempts share the 30-second
deadline.

Raw `crab api` requests, asset transfers, GraphQL POSTs and mutations
never use this retry. The [resolver](../../../crates/crab-server/src/github/objects/mutations.rs)
generates native request IDs unless a supported mutation provides one.
`clientMutationId` alone does not deduplicate requests. After a lost reply,
query the target and require a matching receipt before claiming success.
Do not parse prose to infer a conflict.

For new revisioned writes, pass the caller's request UUID and captured
version or OID through to native owners that support those guarantees. A
repeat must bind to the same principal, target and canonical payload. Reuse
the owner's receipt where available. Otherwise return an uncertain result
and require inspection. Never replace another user's edit by automatically
refetching and resubmitting a changed version.

### Version negotiation

The CLI and server [release independently](../../../RELEASING.md). Base commands
use the existing REST and GraphQL subset. Do not gate them on a new endpoint
or infer support from the advertised Enterprise version. For later operations
that require stronger semantics, propose `GET /api/v3/crab/capabilities`
returning `{"version":1,"operations":["pull.head-branch.v1"]}`.

Check once per
invocation when needed. Report unsupported on a missing capability. Propagate
auth and network errors distinctly. Advertise an operation only when all
serving peers can honor it. A capability never grants permission.

Use distinct guarded routes for writes where an older server could silently
ignore new fields. Reject unknown mutation fields. Never retry an unsupported
guarded write against the unguarded endpoint. Validate both directions against
the baseline server and the existing GitHub CLI tests.

## Implementation sequence

Each letter is a reviewable outcome. Split server, client and qualification
changes when needed. Implement and test the server contract first where it
changes. Land public command registration with its working handler and proof.

### A. Retire administration commands and migrate local commands

Start with the [namespace migration](crab-server-cli.md#command-ownership-after-migration).
Nest the surviving storage and data argument types, dispatch and schema
selection. Preserve provider OIDC login and logout, `data status`, `repro`,
Git filter invocation and machine schemas for the moved operations.

Change the desktop sidecar, internal checkpoint calls, release smokes, scripts,
skills, examples and reference docs in the same breaking release. Search
for argument arrays, symlinks and subprocess calls as well as command strings.

#### Remove the planned administration client

1. Delete `managed_admin.rs`,
   its module registration, the old `repo`, `organization`, `member` and
   `service-account` variants, dispatch and output selection. Remove the
   service branches of [login](../../../crates/crab-cli/src/cmd/login.rs)
   and [logout](../../../crates/crab-cli/src/cmd/logout.rs), service-only
   flags and active-profile expansion during clone. Leave the hosted names
   unregistered until their new implementations land.
2. Remove the [desktop entry points](#desktop-migration), obsolete CLI-only
   schemas and tests, examples, service-discovery suggestions, completion
   entries and planned-service documentation. Remove links and generated
   references in the same release. Replace administration examples with
   qualified server commands only. Do not introduce a replacement namespace,
   alias, wrapper, background migration or service deployment requirement.
3. Audit [shared auth](../../../crates/crab-auth/src/managed/mod.rs),
   [store resolution](../../../crates/crab-auth-store/src/managed_repository/mod.rs),
   [Git helper](../../../crates/crab-cli/src/git/remote_helper.rs),
   [protected push](../../../crates/crab-cli/src/git/protected_push.rs),
   LFS, mounts, replication and [SDK](../../../crates/crab-sdk/src/managed.rs)
   before deleting dependencies. Remove administration-only code once its
   last caller is gone. Keep separately consumed contracts and direct
   provider access intact. Test all affected feature sets.
4. Reject retired service targets consistently on clone, fetch, push,
   hydration and mount. Keep only the existing locator rejection needed
   to prevent accidental bucket access in these CLI paths. Let doctor
   identify obsolete profile configuration locally. Do not delete user
   files, translate credentials or make discovery requests during upgrade.

#### Migrate surviving commands

1. Inventory every command, alias, flag, hidden entry and output schema
   from clap before moving code. Compare the generated command tree with
   the [ownership table](crab-server-cli.md#command-ownership-after-migration).
   Run clap validation and test representative invocations on both sides
   of each collision. Ensure recursive `-R` cannot become a hosted target.
2. Reuse [workflow status](../../../crates/crab-cli/src/cmd/status_workflow.rs)
   for both old spellings. Drop the selector `--workflow` and use
   `--recursive` for its former short flag. Preserve the `workflow.status`
   schema. Keep [data status](../../../crates/crab-cli/src/cmd/data.rs) and
   [storage status](../../../crates/crab-cli/src/cmd/status.rs) distinct.
3. Replace the [shared logout sweep](../../../crates/crab-cli/src/cmd/logout.rs)
   with deletion by owner. Enumerate exact provider token keys. Preserve
   unrelated entries and externally supplied cloud credentials. Fail visibly
   on incomplete enumeration. Hosted logout uses its own encrypted store.
4. Migrate the desktop command arrays, installed `git crab-status` alias,
   workflow subprocesses, checkpoint and help paths before releasing the
   renamed CLI. Keep existing filter, remote-helper, mirror and mount
   entry points. Reject retired arguments without starting network work.

Before cutting over, capture the tagged input, exit status and sanitized JSON
shape for each moved command. Compare with the new path on equivalent fixtures.
Run [workflow experiments](../../../crates/crab-cli/tests/workflow_exp.rs) and
[workflow status](../../../crates/crab-cli/tests/workflow_status.rs), a desktop
hydration and provider-status scenario, and a direct-storage clone and push.
For deleted commands test absence and rejection. No service fixture is
needed for the retired client.

Build the CLI as a separate executable. Add a process test alongside the
[server HTTP harness](../../../crates/crab-server/src/tests/http/mod.rs) that
starts authenticated Crab Server with deterministic identities and isolated
storage. Launch the exact staged binary via a test-only argument or harness
input.

Never resolve `crab` from the developer's PATH. Use private homes, Git
config, disposable trust roots and isolated credential stores. Keep the
[Unix gh comparison](../../../crates/crab-server/src/github/tests/gh.rs)
independent. Native Crab tests must also work without Unix sockets or `gh`.

**Exit gate.** The moved commands preserve their behavior. Reclaimed spellings
with obsolete write flags fail before an HTTP request. Every visible top-level
command appears once in root help. Tests fail if the intended binary or
helper is absent. Pass the [serverless round trip](#serverless-git-round-trip)
without a running server before starting the hosted rollout.

#### Desktop migration

Change the arguments passed to the bundled CLI at these call sites. Keep
surviving RPC method names, job events, response schemas and SDK reads stable.
Do not change calls to Git's own `status` or `git hook run`.

| Sidecar owner | Replacement calls | Packaged test |
| --- | --- | --- |
| [Worktree handlers](../../../packages/desktop/agent/src/handlers/mod.rs) | `storage auth status --json` and `storage status` | Open a direct clone, inspect the provider and confirm hydration changes appear. |
| [Cache settings](../../../packages/desktop/agent/src/cache.rs) | `storage cache stats/budget/clean` | Read usage, set a budget and preview cleanup. Preserve `cache.*` payloads. |
| [Workflow editor](../../../packages/desktop/agent/src/workflow/mod.rs) | `data run --jsonl --recursive` and `data workflow status --json --recursive` | Execute a nested stage, verify progress events and refreshed stage state. |

Remove the planned-service picker (`ManagedRepositoryPicker.tsx`)
and its launch points, [renderer RPC methods](../../../packages/desktop/src/ipc.ts),
six associated `managed_*` dispatch arms and `managed_service.rs` sidecar module
together. Remove the profile list, selection, login, organization list,
repository list and creation flows. Verify no dangling UI actions or RPC
calls. Keep direct clone, open, cache and workflow operations functional.
Do not map these calls to the new server API by name.

### B. Token login and authenticated requests · after A

Implement the client, protected store, `auth login --hostname HOST --with-token`,
`auth status`, `auth logout` and `api` together. Read a bounded PAT from stdin
with `--with-token`. Use a hidden prompt for interactive token entry.
Call `GET /api/v3/user` with Bearer auth. Require a verified viewer and the
server's token scope header.

An unauthenticated local operator response must
never validate a supplied PAT. Show account, origin and scopes without secrets.
Check status online and preserve a working selection if new login fails.
Logout removes only selected local credentials. Explain server-side revocation
in Settings. No implicit login against a public host.

**Exit gate.** After process restart, `crab api user` and `auth status --json`
agree with the browser identity. Try a Git-only token, wrong host, expired
token, missing scope, suspended account and invalid certificate. Revoke in
Settings and prove a subsequent private read fails. Check all output streams,
trace sinks and persisted metadata for accidental secret disclosure.

The [authentication test](../../../crates/crab-server/src/github/tests/server_auth.rs)
runs the CLI against the Crab Server router through a loopback HTTPS relay with an ephemeral test CA,
an isolated home, a local identity provider and an in-memory object store.

It needs OpenSSL and the built UI. Run from a checkout on the build volume.
Use the same 8 MiB worker stack as the server binary and Rust CI. The default
test worker stack can overflow in debug builds.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build --locked -p crab-cli --bin crab
RUST_MIN_STACK=8388608 CRAB_TEST_CLI="$PWD/target/debug/crab" cargo test --locked -p crab-server --lib github::tests::server_auth:: -- --ignored
```

Run the same login, rotation and revocation checks against the standalone
server with RustFS. This scenario uses the real server process, browser
token endpoints and CLI. The local OIDC issuer supplies the test identity.
It needs the standalone binaries and tools listed above.

```sh
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab target/debug/crab-server --auth-only
```

Both tests force the private file key to avoid changing the developer's
Keychain. Packaged platform tests must cover the default key store separately.

### C. Git credential integration · after B

Implement `auth setup-git` with a hidden, protocol-only `auth git-credential`
entry. Follow the [Git helper protocol](https://git-scm.com/docs/gitcredentials).
Keep the helper read-only. For `get` require an exact HTTPS authority and
matching selected account when a username is supplied. Respond only on the
Git-owned pipe. Decline mismatches. Ignore unsupported operations, including
`store` and `erase`. Keep account changes in explicit auth commands.

Limit installation to the selected origin. Account for Git's helper ordering
and empty reset entry. Detect an existing conflicting host configuration,
explain the conflict and leave it unchanged without approval. Never write
credentials to Git config.

Record ownership of edits, make setup repeatable
and restore only entries still owned by Crab on last-account logout.
Use a command-scoped helper for `repo clone`, so it also works before persistent
setup. Invoke Git with argument arrays, validate refs and destinations, forward
cancellation and capture child output separately in JSON mode.

**Exit gate.** Setup twice, then use stock Git with prompting disabled to
clone, push, fetch and transfer an LFS object. Verify a second host cannot
obtain a credential. Confirm no prompt, welcome text or tracing appears on
the helper pipe. Logout and verify private Git access fails in the isolated
home while unrelated helpers still work.

### D. Repository access · after B, with C for Git operations

Implement [the base request table](crab-server-cli.md#repository-commands-and-request-contracts)
including `org list`, `repo create/list/view/clone` and `browse`. Follow up
with `repo set-default` for multiple remotes. For `browse --no-browser` print
the validated URL. Resolve the owner type before creating.

Explicitly send visibility. Require scope `repo` and check current membership on the server.
Surface organization visibility policy, required properties, billing refusal
and missing creator access. Never retry an organization failure as personal.

Create and clone are separate steps. Record the response before Git starts.
Compare returned canonical owner, name and visibility with the intended
target. If the response is lost, inspect that target and report uncertainty.
If clone fails, keep the repository and give its URL.

For `--source DIR`
validate the Git worktree and remote name before creating. Add the remote
only after confirmed creation. Push only on `--push` with an explicit branch
refspec. Reject incompatible `--clone`, bare mirroring and existing conflicting
remotes. A failed push must leave the user's commits intact.

**Exit gate.** Create a personal and a team repository. Compare listing
and browser visibility across two users. Clone an empty repository, push
and read from a fresh clone. Include duplicate names, unknown owner, a
dropped create reply, failed local checkout and an existing remote.

Test pagination, rename and sparse filters with the [catalog cases](../../../crates/crab-server/src/api/catalog_browse/tests.rs).
No unbounded catalog scan or per-result detail fetch is allowed. Pass the
[coexistence tests](#migration-and-coexistence-tests) for the shipped verbs.

### E. Browser login and account switching · after B

Make interactive `auth login` use browser approval when available. Support
`--web` and a headless code display without auto-opening a browser.
`--with-token` remains an explicit mode. Do not silently change modes if
approval fails. Add `auth switch --hostname HOST --user LOGIN`, validating
the selected credential before atomically changing the active account.

Use [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628.html) with a public CLI
client. The following routes are new. Use the existing browser sign-in,
[session verification](../../../crates/crab-server/src/auth/state.rs) and
[account issuance](../../../crates/crab-server/src/auth/account_credentials/authority.rs).
Keep credential creation authorized by the approving browser session only.

| Stage | Device login contract |
| --- | --- |
| Start | `POST /login/device/code` accepts client ID and bounded scopes. Return a one-time device code, user code, same-origin verification URI, 600-second expiry and 5-second interval. Use no-store responses. |
| Verify | `GET /-/login/device` opens the embedded UI. The unprefixed `/login/device` remains available to a repository named `device` under `login`. After sign-in and code entry, a session-bound `POST /api/cli/device/preview` returns host, identity, scopes, lifetime and a confirmation reference bound to this attempt. Require explicit consent. Do not approve on page load. |
| Decide | `POST /api/cli/device/decision` requires browser session, Origin and CSRF proof. Bind the approved request to the account, sign-in, account revision, credential request UUID, scope and expiry. A PAT cannot approve, list or mint credentials. |
| Redeem | `POST /login/oauth/access_token` accepts the device grant type, client ID and device code. Only one claimant may redeem approval. Revalidate the original session and lifecycle at issuance. Return a short-lived scoped PAT once as the Bearer access token. Verify it with `/api/v3/user` before storing. |
| Stop | Pending polls respect the interval, increasing by five seconds on `slow_down`. Back off on timeouts. Denial, expiry and interruption stop the client. When the flow is unavailable, the CLI reports the unsupported operation and instructions for explicit token login. |

Keep hashed code lookups and bounded expiring state in the server's shared
auth store. Use conditional transitions from pending to approved or denied,
then approved to claimed. Bind the code pair to one origin and client.
Rate-limit initiation, user-code attempts and polling.

Apply machine request rules only to the start and redemption POST endpoints. Require
Origin and CSRF checks on preview and decision. Consume the confirmation
reference on decision. Limit outstanding flows and reclaim
expired records with bounded work. No background client polling after exit.

**Storage budget.** Each origin uses 4,096 fixed slots under its auth prefix,
each capped at 2 KiB on read. No per-repository work, background cleanup or
idle requests. At either repository size a typical approved flow adds four
slot GETs and three conditional PUTs for start, preview, decision and claim.
Allocation allows up to four attempts on collisions.

Each additional pending
poll adds one GET and zero writes, with at most 120 scheduled polls per flow.
No slot HEAD, LIST or DELETE is required. These counts exclude transport
retries, session and account checks, credential issuance and API verification.
The [request-count test](../../../crates/crab-server/src/auth/device_tests.rs)
checks the pending path at the storage boundary.

At redemption load the approving session through its stored internal
reference. Use the existing issuance authority with the frozen request.
Never save the raw browser cookie, PAT or device code in a flow record.

A competing claimant or lost issuance response cannot retrieve the secret
again. Expose non-secret status and allow the owner to cancel or revoke an
orphan in Settings before starting over. Keep the existing [credential
recovery rules](../../../crates/crab-server/docs/sign-in.md#exact-pats3-request-recovery).
No refresh token is issued for a PAT.

**Exit gate.** Drive an actual browser and terminal through approval and
denial. Redeem on another peer, race two claimants, restart mid-flow, expire
a code, revoke the approving session before redemption and lose the final
response. Verify at most one credential and no secret replay. After switching
accounts, recheck both API and Git identity. Revoke the PAT and test both.

### F. Labels, issues and repository search · after D

Use the [REST label routes](../../../crates/crab-server/src/github/rest.rs)
for list, create, edit and delete. Implement clone as a bounded comparison
of source and destination with per-label results. Refuse overwrites without
explicit intent. Use GraphQL `createIssue`, `updateIssue`, `addComment`,
`closeIssue` and `reopenIssue` with typed node IDs.

Use `repository.issues`
and `issue(number:)` for list/view. For `search issues`, `search prs` and
repository status, scope the query to one repository and the correct type.
Resolve labels and assignees there. Treat numeric IDs as repository-local.
Reject unsupported filters and duplicate-close reasons before writing.

**Exit gate.** Create an issue and PR with the same number, then comment,
edit, label, close and reopen only the issue. Inspect both from another
account. Test label clone conflict, pagination and permission loss halfway
through a batch. Use [role boundaries](../../../crates/crab-server/docs/sign-in.md)
to distinguish participation from label definition management and deletion.

### G. PR authoring and review · after C and D

Implement `pr create/list/view/status/checkout/diff/edit/comment/ready/review/close/reopen`.
Use the [GraphQL operations](../../../crates/crab-server/src/github/schema.graphql)
and the [PR sequencing rules](crab-server-cli.md#second-release-delivery-order).
Resolve explicit numbers or URLs first. Without an argument, resolve the
current pushed branch and exact head repository. Refuse ambiguous matches.
Require a pushed branch in scripts.

For forks bind both repositories.
Checkout fetches from the validated source and verifies the fetched OID
against PR detail before switching. Never overwrite dirty work or reset a
diverged branch. Keep unified diff bytes separate from human commentary.

For approval and change requests, take the inspected OID from the verified
checkout or a Crab-specific `pr review --match-head-commit OID`. Require
the flag when the checkout cannot establish the reviewed commit. Compare
it to live PR detail and send that exact `commitOID` in the [review mutation](../../../crates/crab-server/src/github/objects/mutations.rs).

Omitting it would let the server select a newer head. Support immediate
comments. Use the separate Phase J operations for base changes, pending
review and reviewer selection. Read back state after a multi-field edit
and report partial changes.

**Exit gate.** Alice opens a draft, edits it and marks it ready. Bob checks
out the exact commit, inspects the diff, requests changes, then approves a
new head. Reject self-approval and a stale review. Run the same sequence on
a fork with a missing remote and then with a verified one.

### H. Checks, merge and cleanup · after G

Use the head commit's `statusCheckRollup` for `pr checks`. Paginate contexts
and prove the [resolver](../../../crates/crab-server/src/github/objects/discussions.rs)
does not silently truncate its bounded native scan. If incomplete, report
unknown until continuation is supported. Watch only when requested, with
a deadline and cancellation. A moved head invalidates the original result.

For `pr merge` resolve the PR ID and request a supported merge method.
Send `expectedHeadOid` from `--match-head-commit` or the inspected head.
Check the merged flag and resulting commit. Keep queued, rejected and
uncertain outcomes distinct. Do not infer permission from a green rollup.

For `--delete-branch` validate support before merging. Add a protected
adapter to the [native head-branch operation](../../../crates/crab-server/src/api/pulls/head_branch/mod.rs)
using the preview's source UUID, PR version, saved head OID and request ID.
Require separate confirmation for any stacked-PR retargeting. A cleanup
failure after merge reports the merge OID and retries cleanup only.

**Exit gate.** Test missing, failed, pending and successful checks, a new
commit after approval, a policy rejection and a lost merge response. Prove
the accepted commit is reachable on the base branch. Advance the source
branch before cleanup and verify its new tip survives. Confirm a successful
cleanup by querying remote refs independently.

### Phase I-B. Unified hosted and serverless publication

This phase builds on C and D and uses the repository policies from I.
A developer can use the same `crab push` and `crab ship` commands in a
Crab Server clone and a serverless checkout.

The selected remote determines
the transport. Only the server receives hosted credentials and only the
direct storage client opens a bucket. Crab negotiates Xet chunk uploads
through Git LFS and stores the reconstructed file as a standard LFS object.

| Increment | Contract | Independent verification |
| --- | --- | --- |
| I-B.1 Remote selection | Resolve the explicit remote, branch push remote, Git push default, branch remote, then `origin`. Check the configured and effective push URLs before loading any project environment. Reject ambiguous or rewritten destinations. Keep the direct storage selector for checkouts without a Git default. | Use a checkout with HTTPS and `crab://` remotes. Switch the push destination. Test invalid overrides, multiple URLs, a missing login and revocation. No implicit mirroring or cross-transport retry. |
| I-B.2 Existing local repositories | Add `repo create --source DIR [--remote NAME] [--push]` with the Phase D preflight. Bind publication to the confirmed clone URL and the selected local branch. | Reject a remote collision before creating. Verify that a rejected first push preserves the local history and reports the already-created repository. |
| I-B.3 Git operations | Keep the native concurrent push and staging pipeline for storage. For HTTPS, pin the login generation, use Git receive and respect branch rules. Hosted ship uses Git filters before committing. Use the signed-in HTTPS transport for clone and pull without reading direct storage configuration. Keep Git branch tracking, cancellation and conflict detection. | Verify the commit in a fresh clone. Reject unsupported storage flags before local mutations. Check dry-run, local-only ship, JSON output, protected branches and a failed push after commit. |
| I-B.4 Large files | Use installed Git LFS filters and pre-push hooks for tracked files. Require the server to verify content before publishing refs. Detect oversized untracked blobs early and explain tracking without rewriting history. | Push a file larger than the [128 MiB Git object limit](../../../crates/crab-server/docs/git.md#apply-receive-limits). Check the pointer in Git and SHA-256 of the reconstructed file. |
| I-B.5 Native Xet | Add a server-authorized, repository-bound upload session for batched missing-chunk queries, bounded payloads and integrity-checked recipes. Bind content to the repository before publishing refs. Do not expose storage credentials or deduplication results for inaccessible data. | Repeat a large upload, change a small region and measure bytes and requests. Reject corrupt or absent content and verify access revocation before commit. |
| I-B.6 Recovery | Persist resumable transfer receipts bound to host, repository UUID, account, ref and expected tip. Report transfer progress and reconcile uncertain publication before retry. | Interrupt upload and publication separately. Resume verified bytes only and reject stale refs or changed accounts. |
| I-B.7 Qualification | Exercise Git history and multi-GB content on RustFS and supported providers. Track per-operation requests, bytes, staging disk, memory and latency under contention. | Run clean and incremental pushes, failed transfers, mixed remotes and cold clones. Verify object IDs, file digests and untouched alternate remotes. |

Hosted clone and pull verify the account and canonical repository before
Git. Check the selected fetch URL independently of push rewrites. Reject
a rewritten or multiple fetch URL before handing credentials to Git.
Use Git LFS checkout filters for content.

`clone --lazy` and
`pull --no-hydrate` set `GIT_LFS_SKIP_SMUDGE` for one child process.
For storage pulls, keep the native clean filter active and defer smudge
downloads during the Git subprocess. Otherwise an automatic checkout
filter can open the project bucket before pull has applied the selected
fetch URL.

After Git completes, hydrate only changed paths matching the
checkout policy from the selected bucket. Skip this phase for
`--no-hydrate`. The direct RustFS test changes the project URL to an
uninitialized repository and verifies the selected remote's bytes.
Report a single terminal `pull` or `pull.event` result. Its `hydrated`
field counts native hydration only.

For both a code commit and a large model update, budget one account check
and one repository detail read per hosted push or ship. The CLI makes zero
direct bucket requests for hosted remotes and does no idle polling.
Creation reuses its authenticated response for the initial push.

Compare server-side GET, HEAD, LIST, PUT and DELETE counts to ordinary
Git and Git LFS on the same history. A new 129 MiB LFS object adds 129 MiB
of client upload and 129 MiB on a full fresh checkout, excluding protocol
overhead and retries.

An unchanged object should add no payload upload.
Measure server storage overhead separately in I-B.7. A negotiated upload adds
one recipe request, one PUT per packed batch of missing chunks and one
completion request. The local receipt samples the last completed object
to skip unrelated bases.

A matching edit costs at most one additional
full base read (at most twice the new size) and a full new multipart
write, with one full object of temporary disk. Count provider range GETs,
metadata operations and retries separately. No bucket scan or per-chunk
storage lookup is required. Keep storage and hosted tests in isolated
buckets with separate client homes.

The 2026-12-17 local Crab Server and RustFS run with Git LFS 3.8.1 sent
135,266,304 payload bytes in 17 PUTs for a random 129 MiB file and
52,762 bytes in one PUT after replacing 4 KiB at offset 64 MiB.

Pull reproduced the new SHA-256. Chunk boundaries vary with content. The test
checks for one incremental PUT below 2 MiB. These figures exclude recipe
requests, Git traffic and server-to-storage transfers.

## Extended server operations

Each row is a server change, client change and binary test, in that order.
I–N are independent after the stated prerequisites. Scope selectors below
are repository-relative unless otherwise specified. Use GitHub-compatible
paths where the semantics match.

For Crab-only contracts, use the versioned
`/api/v3/crab/` prefix and explicit scope checks. Route to a fixed native
operation, never an arbitrary caller-supplied path. Recheck permissions
after enrichment and before publication.

| Work and prerequisites | Proposed API and CLI behavior | Independent proof |
| --- | --- | --- |
| I. Repository administration after D | Expose `repo edit/rename/archive/unarchive` through guarded metadata, name and archive operations. Use current field versions. Add initial-file options to creation from the native template catalog. Support `repo gitignore` and `repo license` list/view only for that catalog. Wrap [fork creation](../../../crates/crab-server/src/git_import/mod.rs) and [sync](../../../crates/crab-server/src/api/fork_sync.rs) with preview and captured upstream/fork OIDs. | Clone an initialized repo and check file contents. Rename without changing UUID, deny push while archived, then unarchive. Fork and fast-forward from upstream. Reject diverged tips and stale versions. |
| I. Deletion after guarded identity is available | Add a deletion preview and conditional submit. Return UUID, canonical name, version, eligibility and private-fork impact from [deletion](../../../crates/crab-server/src/api/repository_deletion.rs). Require `delete_repo`, current rights, explicit target and confirmation. Abort on any change in confirmed identity or scope of deletion. | Deny personal repositories, wrong roles and missing scope. Race rename/name reuse. Confirm deletion removes only intended catalog entries and exercise restoration through the existing organization UI. |
| [I-B. Publication](#phase-i-b-unified-hosted-and-serverless-publication) after C and D | Select the transport by Git remote and keep hosted writes under server policy. | Compare commit IDs and payload digests in fresh hosted and direct checkouts. |
| J. Collaboration after F and G | Add repository-scoped `issue develop/lock/unlock/pin/unpin/transfer`, `pr lock/unlock/update-branch`, reviewer requests, base change, inline/pending review and [auto-merge](../../../crates/crab-server/src/api/pulls/auto_merge/mod.rs) as separate operations. Bind source, destination, author and comparison to current revisions. | Inspect created branch and linked issue, transferred destination and old link. Verify a locked discussion blocks an unauthorized reply. Review a specific diff position. Race reviewer removal, tip movement and revocation during queued merge. |
| K. Browse and discovery after D and F | Map `repo read-dir/read-file` to commit-pinned tree/blob reads. Expose `search code/repos`, workspace `search issues/prs` and `status` through [catalog, search and personal work](../../../crates/crab-server/src/api/mod.rs). Use server cursors and honor indexing. | Compare bytes to Git at the pinned commit. Detect changed cursors, disabled indexing and mid-page revocation. A user's inbox must exclude inaccessible repositories without enumerating them client-side. |
| L. Planning and policy after F | Add `project` list/view/create/edit/copy/close, field and item commands, links and templates only for supported [repository](../../../crates/crab-server/src/api/projects/mod.rs) or [organization](../../../crates/crab-server/src/api/organizations/projects/mod.rs) scope. Preserve item versions and collection revisions. Add `ruleset list/view/check` with server-computed inherited policy. | Read a CLI-created board in the UI. Simultaneously edit one item and show a conflict. Verify redaction on a linked private issue. Compare an effective rule result with a real protected push. |
| M. Hosted releases after D | Map `release list/view/create/edit/delete` to [release](../../../crates/crab-server/src/api/releases/mod.rs) records by tag and number. Resolve the exact target OID. Stream `upload/download/delete-asset` operations with version, request ID where supported, size and SHA-256. | Verify draft privacy, tag OID in a fresh clone and attachment bytes by independent download. Interrupt upload, reject stale edit and digest mismatch, confirm deletion from another client. |
| N. Hosted CI after H | Expose `workflow list/view` and `run list/view/watch/rerun` against [provider connection history and retry](../../../crates/crab-server/src/api/integrations/mod.rs). Bind repository, connection, provider, run and commit. Only expose actions the provider supports and the account may perform. | Dispatch a real test run, observe provider and Crab state, retry exactly one failed run, cancel the watcher without cancelling the job and check access revocation. Qualify each provider independently. |

The [delegation helper](../../../crates/crab-server/src/github/native.rs)
streams file and release bodies through the protected router. Keep bounded
JSON metadata separate from these transfers. Preserve content
length, media type, range semantics where supported, cancellation, admission
and integrity checks.

Never buffer an entire release asset in the CLI or
translation layer. Write downloads to a sibling temporary file and publish
only after verification. Reject unsafe destination names and unintended
overwrites.

## End-to-end acceptance tests

Use a dedicated fixture with staged binaries, test-only trust roots, isolated
Git configs, private homes and independent request counters for the hosted
API, Git HTTPS and direct store. Check the actual child
executables invoked.

Disable ambient helpers, global filters and prompts
unless the scenario installs them. Collect sanitized outcomes and compare
refs and file bytes outside the originating process. All scripts below
describe release tests to implement.

### Crab Server collaboration

Use a disposable authenticated server. Give the client no cloud credentials
or route to the backing bucket. Prepare a fresh team with two members. Alice can create private
repositories and write labels. Bob can approve and merge. Grant both access
to the new repository through team policy or a fixture setup step.

Set the initial branch to `main`, allow merge commits and disable automatic
branch deletion so the test observes the CLI cleanup. Use a trusted HTTPS
origin. Set `init.defaultBranch=main` in each isolated Git config and
`GIT_TERMINAL_PROMPT=0` in each test environment.

Run each block in a new, empty working directory with its own home, Git
author and controlled PATH containing the staged binary, Git and jq. Set
`host` to the HTTPS authority, `team` to the organization handle, `repo` to
`$team/models` and `handoff` to an absolute path in the isolated fixture.

Run each script from a file, with its own account's PAT on stdin. Grant
`repo` and `read:org` for this scenario. The handoff contains only the issue
number, PR number and commit OID.

**Alice, after A–G**

```bash
set -euo pipefail
: "${host:?}" "${team:?}" "${repo:?}" "${handoff:?}"
crab auth login --hostname "$host" --with-token
crab auth status --json
crab auth setup-git
crab org list
crab repo create "$repo" --private --json
crab repo list "$team" --json | jq -e --arg r "$repo" '.data.items | any(.nameWithOwner == $r)'
crab repo clone "$repo" alice-copy
cd alice-copy
printf 'first commit\n' > README.md
git add README.md
git commit -m "Initialize repository"
git push -u origin main
crab label create triage --color 0052cc
issue=$(crab issue create --title "Add a guide" --body "Document setup" --label triage --json | jq -er .data.number)
git checkout -b guide
printf 'Install Crab.\n' > GUIDE.md
git add GUIDE.md
git commit -m "Add guide"
git push -u origin guide
pr=$(crab pr create --base main --head guide --title "Add guide" --body "Fixes #$issue" --json | jq -er .data.number)
head_oid=$(git rev-parse HEAD)
printf '%s %s %s\n' "$issue" "$pr" "$head_oid" > "$handoff"
```

**Bob, after H** — configure the fixture to publish a passing required check
for the exact pushed head before invoking `pr checks`.

```bash
set -euo pipefail
: "${host:?}" "${repo:?}" "${handoff:?}"
read -r issue pr head_oid < "$handoff"
crab auth login --hostname "$host" --with-token
crab auth setup-git
crab repo clone "$repo" bob-copy
cd bob-copy
crab issue view "$issue" --json | jq -e '.data.title == "Add a guide"'
crab pr checkout "$pr"
checked_out=$(git rev-parse HEAD)
test "$checked_out" = "$head_oid"
crab pr diff "$pr" > ../review.diff
grep -F '+Install Crab.' ../review.diff
crab pr checks "$pr"
crab pr review "$pr" --approve --match-head-commit "$head_oid" --body "Verified setup"
crab pr merge "$pr" --merge --match-head-commit "$head_oid" --delete-branch
crab pr view "$pr" --json | jq -e '.data.state == "MERGED"'
cd ..
crab repo clone "$repo" verification-copy
git -C verification-copy merge-base --is-ancestor "$head_oid" origin/main
printf 'Install Crab.\n' | cmp - verification-copy/GUIDE.md
remaining=$(git -C verification-copy ls-remote --heads origin refs/heads/guide)
test -z "$remaining"
```

The harness must separately verify the issue, label, review actor, published
merge and branch absence through server reads. Revoke Bob's credential and
require his private Git and API reads to fail. Verify Alice still has access.

Repeat with device approval, a changed head, denied merge and dropped replies.
Fail the test on any unexpected subprocess status. Run cleanup through
fixture teardown for the isolated server and store only.

### Serverless Git round trip

Run [the native RustFS smoke test](../../scripts/e2e/run_serverless_git_rustfs.py) with `python3 crab/scripts/e2e/run_serverless_git_rustfs.py target/debug/crab`. It requires Git, the AWS CLI and RustFS on `PATH`. Set `TMPDIR` to the test volume. For release qualification, run in an empty directory against a private RustFS bucket with a
fresh prefix.

Stop Crab Server and deny hosted and discovery traffic.
Use the packaged `crab` and matching `git-remote-crab` on a controlled PATH.
Provide only direct S3 test credentials and endpoint via the fixture.
Set `GIT_TERMINAL_PROMPT=0`.

Prepare three empty, isolated homes with Git
author config, independent default caches and no shared XDG or Crab overrides.
Export their absolute paths as `writer_home`, `reader_home` and `fresh_home`.
Set `bucket` and `prefix` to the disposable target. Place two distinct
multi-chunk files `v1.bin` and `v2.bin` in the fixture root.

```bash
set -euo pipefail
: "${writer_home:?}" "${reader_home:?}" "${fresh_home:?}" "${bucket:?}" "${prefix:?}"
remote="crab://$bucket/$prefix"
export HOME="$writer_home"
git init -b main writer
(
  cd writer
  crab configure "$remote" --provider s3 --track '*.bin'
  configured=$(git remote get-url origin)
  test "$configured" = "$remote"
  git add crab.toml .gitattributes
  cp ../v1.bin model.bin
  crab add model.bin
  git commit -m "Store first model"
  crab push origin HEAD:refs/heads/main
)
first=$(git -C writer rev-parse HEAD)
export HOME="$reader_home"
crab clone --branch main --lazy "$remote" reader
(
  cd reader
  observed=$(git rev-parse HEAD)
  test "$observed" = "$first"
  crab storage status --json | jq -e '.schema == "status" and .data.pointer == 1'
  git show HEAD:model.bin | cmp - model.bin
  crab hydrate model.bin
  cmp ../v1.bin model.bin
  crab storage status --json | jq -e '.data.hydrated == 1'
  crab storage cache stats --json | jq -e '.schema == "cache.stats"'
)
export HOME="$writer_home"
(
  cd writer
  cp ../v2.bin model.bin
  crab add model.bin
  git commit -m "Update model through the Git helper"
  git push origin main
)
second=$(git -C writer rev-parse HEAD)
test "$second" != "$first"
export HOME="$reader_home"
(
  cd reader
  git fetch origin
  fetched=$(git rev-parse origin/main)
  test "$fetched" = "$second"
  crab pull --remote origin --branch main
  crab hydrate model.bin
  cmp ../v2.bin model.bin
)
export HOME="$fresh_home"
crab clone --branch main --no-lazy "$remote" fresh
published=$(git -C fresh rev-parse HEAD)
test "$published" = "$second"
cmp v2.bin fresh/model.bin
```

Verify the fixture observed actual helper negotiation, storage writes and
cold reads for the published versions. Require zero hosted and discovery
requests. Repeat with `crab ship`, then a standard `git clone` after installing
the Git drivers.

Check dehydrate and rehydrate, selective hydration, an
unchanged pull and a dirty worktree. Run the provider-specific setup and
round trip for each claimed backend in dedicated environments. RustFS alone
qualifies only the tested S3-compatible setup.

Extend the [RustFS scenario](../../scripts/docker/run-mount-large-rustfs-smoke.sh)
using its seed and fresh-clone pattern without requiring mounts. Retain
[helper transcripts](../../../crates/crab-cli/tests/remote_helper_transcript.rs)
and [staging coverage](../../../crates/crab-cli/tests/e2e_add_commit_push.rs)
as focused checks. Inject a denied write, interrupted chunk upload and a
competing ref update.

Verify no dangling published pointer, no overwritten
winner and no leaked lock. Restart and retry from retained staging. Corrupt
a disposable cold-read object and require an integrity error. Never run
bucket-wide cleanup. Tear down only resources owned by this fixture.

### Migration and coexistence tests

Run migration cases at A, account isolation at B–C, mixed remotes at D
and account switching at E. Repeat affected cases when reclaiming a name.
For each negative case assert the expected diagnostic and exit status,
unchanged unrelated refs, files and credentials, and zero requests to the
wrong service. Use one home for coexistence and separate homes for witnesses.

| Fixture and action | Required observation |
| --- | --- |
| Upgrade a tagged direct checkout with an existing `crab://` remote, staged bytes, provider records and Git aliases. Run the migration twice. | Same remotes, filters and worktree contents. Publish existing staging and hydrate from a fresh clone. The repaired `git crab-status` still reports hydration. A custom alias survives. Compare old and new JSON, JSONL and porcelain outputs where supported. |
| Exercise every row of the [migration table](crab-server-cli.md#command-ownership-after-migration) through the packaged binary. Run a pipeline and checkpoint, check status recursively, create and verify a dataset release, open the desktop worktree. | Inspect lockfile, checkpoint, manifest and desktop status. `data status` still reports source freshness. `storage cache` uses local cache only. New hosted names never return old schemas. Reclaimed writes with obsolete flags or missing required intent fail before mutation. |
| Exercise bare `login` and `logout`, `organization`, `member`, `service-account`, `managed`, `repo info/restore` and `repo create --service HOST ORG/NAME`. Check help, completion, the desktop picker and RPC registry. | Retired commands fail before I/O. No replacement namespace, obsolete help, RPC or service-discovery calls. Hosted creation uses only the selected server and requires explicit visibility in scripts. |
| Log into a server and a provider in both orders. Run each logout separately, including `storage auth logout --all`. Revoke each credential at its issuer. | Independently check private Git/API access and an uncached bucket read. Only targeted credentials lose access. Ambient cloud credentials stay external. No credential appears in URLs, logs or the other store. |
| Give a server the same host string as a direct bucket. Test a local `team/models` path with a stale profile for another authority. Try reserved and previously configured service locators. | `repo clone` reaches HTTPS, direct clone reaches storage and local paths stay local. Retired locators fail before any network or store access. Provider and hosted records remain unchanged. |
| Configure HTTPS `origin` plus direct `crab` without mirror hooks. Push distinct small text commits to separate test branches with Git and native Crab. Pull each explicitly. Run `repo view` and `storage status`. | Independent remote ref listings show only the intended branch on each destination. The hosted view resolves HTTPS. Storage status stays local. Repeat with the remote names exchanged and explicit targets. |
| Test [push selection](../../../crates/crab-cli/src/cmd/push_tests.rs) with two unrelated storage remotes, two hosted remotes, a changed default URL and a conflicting push URL. Try `crab ship --remote origin` with both valid and revoked HTTPS logins. | Ambiguous selections fail without prompting in scripts. An explicit valid selection works. Invalid ship leaves index and HEAD untouched. A hosted write never follows a changed or additional destination. |
| Enable mirror mode deliberately on an isolated pair. Push via the collaboration remote, then deny direct publication and retry with another commit. Also deny the hosted push after a successful storage write. | Check the hook's exact ref batch. Storage failure blocks collaboration publication. Hosted rejection leaves the published storage ref observable. No recursive invocation or implicit rollback. |
| Disconnect the server, then restore it and deny only client access to direct storage. Add conflicting project environment settings. | The serverless round trip succeeds offline from the server. A hosted-only clone, push and API read still succeed without client storage access. A failed path never retries with the other credentials. |

## Qualification and release

- **Every change.** Run format, targeted Rust tests, strict Clippy and the
  command parser suite. Exercise [error codes](../../../crates/crab-cli/tests/error_codes.rs),
  [schema generation](../../../crates/crab-cli/tests/generate_schemas.rs),
  [drift](../../../crates/crab-cli/tests/schema_drift.rs) and
  [validation](../../../crates/crab-cli/tests/schema_validate.rs). Preserve
  existing schema fixtures. Register new types as part of the API change.
  Run the affected [server contract tests](../../../crates/crab-server/src/github/tests/mod.rs).
- **Dedicated integration gate.** Build the embedded UI from its lockfile
  before the server. Run UI type, unit and browser tests for consent. Run
  the staged CLI with real Git, an HTTPS server, native Cells and an isolated
  RustFS store. Include privilege changes, host isolation, interruptions,
  process restarts and two-peer recovery. Run the opt-in `gh` fixture
  independently on Unix. Validate examples, website links and the desktop
  bundle on namespace changes. Run the serverless job independently of
  server and UI builds. Require both jobs and the mixed fixture before release.
- **Cost gate.** Count HTTP requests and object-store GET, range GET, HEAD,
  LIST, PUT, DELETE, retries and bytes per scenario. Compare a 30-row list
  and a 1,000-row list with the [catalog budget](crab-server-cli.md#repository-commands-and-request-contracts).
  Compare create and merge with the same native browser operation, separating
  authentication and verification reads. Forbid added per-file requests or
  unrelated repository scans. A ten-minute device flow at five-second
  intervals allows at most 120 polls, targeting one keyed flow read per
  pending poll. Stop on terminal states. Measure large transfers with
  bounded resident memory. For direct Git compare the same cold and warm
  configure, push, clone, pull and hydrate operations before and after the
  change on one 16 MiB file and 1,000 tracked files. Count retained bytes
  as well as transfers. Budget zero additional object-store requests or
  retained objects for command routing, zero idle polling and no server
  discovery. Record the counters in regression tests and publish the measured
  counts before release.
- **Packaged gate.** Extend [CLI release CI](../../../.github/workflows/release.yml)
  and [server CI](../../../.github/workflows/http-server-container.yml).
  Verify every claimed OS and architecture with the packaged binary. Retain
  sanitized command transcripts, exits, request counts, commit IDs, artifact
  digests, client/server revisions and test versions. Keep secrets, private
  bodies, helper responses and user homes out of evidence.
- **Rollout.** Ship additive server changes before dependent CLI operations.
  Check old `gh` against the new server and new `crab` against the baseline.
  Publish a breaking CLI prerelease with the migration table, updated
  completions, CLI and desktop artifacts together. Preserve the independent
  [server publication gates](../../../RELEASING.md). Do not advertise browser
  login or a domain feature on an unqualified deployment.
- **Rollback.** Restore the previous CLI, sidecar and matching automation
  together. Restore only migrated Git aliases still matching the installed
  value and regenerate matching completions. Remove only helper configuration
  still owned by this install before downgrade. Revoke newly issued
  credentials via Settings if needed.
  Withdraw capability advertisement before reverting dependent server code.
  Drain or expire pending grants. Do not roll back durable catalog, Git or
  credential state. Test downgrade with old clients before opening rollout.
