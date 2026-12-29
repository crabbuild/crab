# Repository browser behavior

| What you see | Where to look |
| --- | --- |
| A tree is still loading | [Browse indexing](#browse-indexing) |
| A file looks different across revisions | [Navigation](#browser-navigation) and [file previews](repository-apis.md#asset-previews) |
| A table or dataset | [SQL workbench](#iceberg-sql-workbench) or [Data Studio](#data-studio) |
| A saved repository | [Stars](#repository-stars) |

## Browse indexing

Indexing runs in the background, independently of native Git receive. It
publishes a commit graph and a path-state index to object storage. Directory
pages read the last commit of each path from there. The repository Cell keeps
only the [refs of the indexed source](browse-projection.md), for pull request
filters.

```text
Tree request
  ├─ Current index or proven first root page → serve rows
  ├─ Missing or stale index → 202 with retry guidance
  └─ Corrupt record or path metadata → 503 and schedule repair
```

The early page applies only to the default branch. Native Git and mutation validation do not load the optional browse-index record.

Browse readers retain verified immutable data while revalidating the root,
transaction-consistent refs, and derived index hashes every two seconds. A
refresh checks the ref inventory before and after reading the heads. If the
root or refs changed, the new reader uses that same verified capture. This
costs two LISTs for a stable, single-page inventory, with additional requests
for pagination or retries.

Index publications for the same captured state
reuse its verified view until path state, the last index, arrives.
Attribution uses that reader's captured source
identity instead of opening the capsule payloads again for the same request.
Conditional preview/blob requests probe that authority immediately before using
validators, including within the ordinary two-second browse freshness window.

Cold browse opens load complete control metadata; Git pack bodies stay in their
authenticated object-store sources and objects use verified bounded range reads.

Code search and dataset discovery skip completed work when the last verified
source still matches. On a cold or invalidated reader, each worker checks the
source as part of its own read. Code search revalidates after admission.
Dataset discovery records the source it used to resolve the splits.

Only the current repository Cell owner starts a missing default-branch code
search index. Other nodes retry on later passes and can reuse the published
index for the same tree. A handoff may overlap an older build. Each builder
still revalidates the tree and publishes conditionally.

Repository pages select their metadata with `/api/repos?owner=OWNER&name=NAME`
so unrelated repository Cell reads do not block browsing. The unfiltered catalog
still supplies the repository list and loads Git access scopes when that
selector is opened.

Membership reads check the catalog's current provider ETag/version and size on
every request. An unchanged identity reuses one validated decoded document per
configured root; a changed identity requires the bounded body read and complete
validation. Missing catalogs and provider errors never retain a previous grant.
Catalog mutations retain their exact conditional-write token.

A confirmed peer skips periodic discovery of pending issue closures, development
branches and references, and drops its projection poll schedule. The Repository
Cell owner checks these queues and polls for projection changes. An owner lookup
failure still permits queue recovery.

Foreground probes and explicit recovery
do not depend on this scheduling hint.
Unchanged browse and background probes share the root/ref/index change probe.
Immutable descriptors are verified on identity changes and at the existing
hourly scrub boundary; explicit repair invalidates the cached proof.

One worker per repository retains completion only for the exact verified source,
so idle polling does not build the same indexes again. Trees and attribution use
the verified remote reader. An index can still name commits that a force push
removed. That authorizes nothing: the reader checks current ref visibility
before it consults the index.

The browser and hosted `crab repo read-dir` share the directory reader.
It resolves the path once, batches missing blob metadata for the selected
page, and classifies small Git representations without hydrating pointer
targets. The owner process caches representation facts under the pinned
repository identity, generation and object ID.

Symlink semantics and
literal intent are applied to the selected entries. The cache shares the
parsed-object limits and is disposable on eviction or owner handoff.
`crab_git_cache_events_total` reports hits, misses, evictions and shared
fills by operation and cache class.

Only native Cellar application storage is supported; no previous-runtime reader
or importer is provided.

Projection reads and builds borrow runtime-owned Cells like collaboration
requests. Cold read completion does not drain the Cell or wait for a build.
Cellar owns retained Cells, idle eviction, pressure policy, and node shutdown.

The path-state codec interns raw components per layer and rejects aggregate
writes above the reader budget before publishing any layers.
The full Next.js/RustFS idle and mixed-load qualification remains in progress.

## Browser navigation

`GET /api/repos/{owner}/{name}/file-preview` is the first-party inspection route.
It returns pinned identity, Git representation size/mode/classification, and an
explicit preview state. Above 1 MiB it returns `omitted_size` using bounded object
metadata without reconstructing the full blob or guessing its encoding.

Smaller representations are verified before returning inline UTF-8, binary or unsupported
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
current authorization and visible-path resolution.

`If-Range` requires an exact
strong ETag; other values return the complete verified body. Unsatisfiable raw
ranges reject against authenticated size before reconstruction. Cold packed-Git
ranges still require a complete verified object. Other responses retain their
existing cache policy, normally `no-store`; browser Fetch owns revalidation and
retained response bodies.

Unconditional full Git downloads use their existing single verified-body read;
they do not issue an extra metadata CRC fetch. `Server-Timing` separates capture
(`open`), query (`read`), encoding including CPU admission (`encode`), and handler
total.

The HTTP qualifier retains these independently from headers, first body
byte and completed client latency. Its observer records provider operations,
process RSS, managed bytes and work drain. RSS plateau qualification requires
at least 600 seconds; shorter functional checks retain peaks without claiming
steady-state proof.

### Browse admission

Browse admission remains 16 requests, with at most 12 bulk reads/followers.
Refs, tree/name search and bounded previews retain four slots under bulk load.
Excess work fails immediately with the existing busy response. Response frames
retain admission until their last transport owner releases them.

Shared blame uses one producer with independent waiter budgets; serialization retains its
managed result and byte admission, rendering one range at a time.
Preview and blame JSON use bounded 64-KiB output chunks under the unchanged
8-MiB response limit.

Typed previews and blame replies reserve an escaping-aware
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
**Go to file** (keyboard `T`) opens file search, and **Add file** offers
**Create new file** and **Upload files**.

Captured workflow Results, comparisons and report authoring live in Crab V2
Desktop. Exported immutable HTML reports remain viewable offline. The Git web UI
does not expose a Results workspace or repository Results route.

Issue and pull-request list rows show their opening, closing or merge-completion
time, with relative dates and keyboard-accessible exact-time tooltips. Later
edits keep the original closure time; reopening clears it. Prepare existing
native repositories with `cells prepare-pull-state --owner OWNER --name REPO`
before reopening traffic. Historical times come only from matching activity;
missing evidence stays unknown. No discussion-index rebuild is needed.

### Upload files and folders

1. Open **Code → Add file → Upload files** in the destination directory.
2. Choose files or a folder, or drag them onto the page. Review the paths
   and **Git LFS** badges. Remove unwanted files, including hidden files.
   The browser skips `.git` and empty directories. It does not apply `.gitignore`.
3. Enter a message and commit. The selected folder keeps its name and
   hierarchy under the current directory. All new files appear in one
   commit. Existing paths cannot be overwritten.

| Limit | Behavior |
| --- | --- |
| 1,000 files | Larger selections are rejected as a whole. |
| 900 KiB per inline file | Larger files use Git LFS. |
| 4 MiB total inline content | The largest eligible files move to LFS until the rest fit. |

The commit adds literal tracking rules to each affected directory's
`.gitattributes`. The browser streams large files twice, first to compute
SHA-256 and then to upload each distinct object. The server needs temporary
disk space for each file. The [Git LFS limits](git.md#apply-lfs-limits)
for storage and transfer time apply. A proxy may impose a smaller limit.

If a transfer fails or the reply is lost, open **Saved file command** in the
same tab. Reselect the original files or folders and retry the original command.
Each distinct LFS file uploads again from the beginning.
See [file command recovery](repository-apis.md#browser-file-command-recovery).

### Drafts and reviews

Pull requests can be created as drafts, converted to drafts, and marked ready
for review. Draft badges appear in lists and details; merge admission rejects
drafts and stale readiness changes. Authors or writers manage readiness, and
conversion is blocked while a merge is pending.

Writers can dismiss an approval or change request with a required explanation.
Protected branches require an administrator. The conversation retains the review
and reason; merge requirements and list/sidebar summaries stop counting that
exact decision.

An uncertain retry keeps its original intent, including after
archive or loss of Write access while Read access remains. Prepare existing
repositories with `cells prepare-review-state --owner OWNER --name REPO` before
reopening traffic. No discussion-index rebuild is needed.

The reviewer sidebar searches current members by public handle or display name,
selects stable actor UUIDs, and links public profiles. Triage or write authority
is required to request, cancel or re-request reviews. Submitted reviews fulfill
matching requests; stale changes require explicit reload.

Fulfillment does not
imply approval or current-head validity. The sidebar includes uninvited reviewers,
keeps approval decisions separate from later comments, and distinguishes an
outdated review from a missing head. Existing discussion indexes require
`cells rebuild-search` for current format 13 before serving.

Branch protection rules stay separate.
The “Review changes” dialog keeps submission stable while the diff loads and
pins a review to the inspected commit. A changed head requires comparison
reload and explicit draft rebasing; retries use the native submission ledger.

Stable qualified account UUIDs now exist independently of public profiles.
Private `cells register-accounts --identities-file` registration creates no
username or permissions; later enrollment keeps the same UUID. Existing native
Directory format 1 needs explicit `cells migrate-directory`, which preserves
profiles and resumes bounded work after interruption.

`cells directory-status`
reports preparation state. Update peers together; repository records and the
search index are unchanged. Assignment and native grant migrations remain work.
See [account preparation](collaboration.md#prepare-and-use-account-profiles).

Issue/PR authors share public profile links across lists, details, comments,
reviews and inline conversations. Renaming keeps the actor UUID and historical
source attribution. Prepare Directory before serving these responses; missing
preparation produces a visible error, and profiles grant no access.

### Issue filters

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
separate permissions.

Issue state controls use `can_close` independently of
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
`cells initialize-directory` against the running private mTLS listener.

Existing assignment data also requires explicit
`cells migrate-assignments` and a current-format `cells rebuild-search`; nonempty records
need qualified-identity mappings. See [assignment preparation](../CELLAR.md#assignment-preparation).
Users choose a username and display name. After GitHub sign-in, Crab suggests
the GitHub username when creating a public profile. Edit the suggestion before
creating the profile, or change the username later in Public profile settings.

The profile is saved only when the user submits it. Changing a profile grants
no repository or organization access. `-` is reserved as a server route owner.
Issue/PR list authors link enrolled profiles by stable UUID and show their current
handle; unenrolled authors keep their recorded display name. Detail/comment/
review attribution and additional participant predicates remain unfinished.

Assignee metadata links public profiles; list filters support usernames, `@me`,
`*`, `no:assignee` and explicit `actor/UUID` values. The searchable Assignee menu
and assigned-to-me sidebar use native queries. Existing derived indexes require
a format-8 rebuild; canonical assignments remain format 2.
PR lists also support `review-requested`, `reviewed-by`, `review-involves` and
`user-review-requested` with a public username or `@me`.

The Reviews filter and
Review requests sidebar use those native relationships; submitted reviews leave
pending results and retain review participation.
`commenter:username` and `commenter:@me` find conversation comments, submitted
reviews (including empty approvals), inline threads and replies. Opening an issue
or PR alone does not count.

Public username completion uses the same current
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

## Iceberg SQL workbench

Open **Tables** and choose a namespace. Filter the current catalog page by
name or object type. **Connect** shows the REST catalog and S3 settings for
the selected Git revision. Open **Table maintenance** in the catalog to see
its schedule, interrupted runs and replay cleanup times. Closing it stops
status polling.

**Find tables** searches fully qualified names at a pinned commit. Each
request returns up to 100 matches and indexes up to eight new catalog
pages. Choose **Continue** while results are partial, even if a page has
no matches. Each server reuses up to four in-memory indexes with an 8 MiB
accounting budget per repository and commit pair. After eviction or failover,
restart the search if the continuation expires. For a catalog over budget,
browse a namespace directly.

Choose a table to inspect it. The URL records the active panel. Switching
panels keeps your SQL editor and loaded rows in memory for that table version.

- **Overview** shows the Iceberg format version, schema ID, storage location
  and writer-reported snapshot statistics. Search top-level fields by name,
  type or comment. Open **Schema JSON** to inspect nested fields.
- **Preview** offers **Preview on server** with compute access. It runs
  `SELECT * FROM data LIMIT 100` at the displayed revision. The row limit
  bounds the result. The scan may still read the full input. Search and sort
  apply only to the sample. **Open rows and SQL** runs DuckDB locally and
  downloads the complete physical snapshot, including deleted row contents.
- **History** lists retained snapshots in pages of 50. Open an ID to pin the
  commit, inspect the recorded schema and compare totals. **Back to current
  table** stays at that Git commit. Use the revision picker to return to a
  branch. **Table actions** lets writers rename or drop a table, preview a
  retained snapshot for restore, edit the schema or prepare a data PR.
  A restore changes the current snapshot and keeps the current schema.
  [Review changes and recover lost replies](../../../packages/ui/docs/browsing.md#review-table-writes)
  before making a second submission.
- **SQL** opens the workbench. Choose **Run on server** to execute a query.
  See [native SQL limits](../../../crab/docs/architecture/iceberg-query.md#native-worker-preview).
- **Profile** measures a supported scalar column at the selected snapshot.
  **Profile column** requests up to two server scans. Repeated values count
  non-null occurrences after the first. Shares include rows with nulls.
- **Compare** matches columns by field ID across commits and snapshots.
  Choose **Rows**, select a unique non-null key, then **Compare rows**.
  **Server** requires compute access and compares two versions of the same
  Iceberg table. **Browser** downloads both snapshots for local processing.

Server comparisons default to a 45-second deadline and 1 GiB of reads per
version. **Run in background** allows 12 minutes and 4 GiB per version with
the same native worker memory and spill limits. After admission, leave the
page and use **Saved comparisons** to track progress or open a result.
If the server becomes unreachable, Tables retries the status read twice.
If a worker was interrupted, **Retry comparison** starts a new background
scan with the original commits, snapshots and ordered key. Review these
inputs before retrying. The earlier receipt stays in history.
Results must fit 250,000 changes, 16 MiB total and 64 KiB per change.
Exceeding a limit fails the comparison without publishing partial counts.
**Cancel** requests cancellation. Keep **Compare** open for foreground work.
Filtered pages contain up to 25 changes each. Foreground results expire
after five minutes or a restart. **New comparison** releases the foreground
result. **Download changes** saves [all changes as NDJSON](../../../crab/docs/architecture/iceberg-query.md#server-row-comparison).
An incomplete download can be retried without running another scan.

In **History**, **Storage trends** compares the newest and oldest snapshot
on the displayed page. Totals come from writer summaries. They cannot
tell you how much physical space deletion or compaction would reclaim.

Choose **Analyze files** for a size histogram from the selected snapshot's
manifests. On the current snapshot, the compaction planner considers up to
four groups of 128 files and 128 MiB each. It supports unpartitioned,
unsorted Iceberg v2 Parquet tables with up to 4,096 live files and no
deletes or encryption. The manifest list and combined manifests each have
a 32 MiB limit. Analysis reads table metadata, the list and each listed
manifest once before retries. It opens no Parquet files.

Enter monthly full scans and an optional price per 1,000 GETs. The estimate
assumes one GET per file and compatible encodings. For example, combining
100 files into two saves 2,940 file opens across 30 full scans. Range reads,
pruning, caches, rewrite costs and retained snapshots can change actual costs.

Expand **Iceberg table changes** in a file diff to inspect schema changes.
**Migration preview** also works in **Compare**. Its advisory checks cover
top-level fields. If every original ID survives, choose **Copy SQL** and
**Open target in SQL**. Paste the projection in the new tab, pinned to the
target commit and any selected snapshot. It restores original names and
order while retaining target types and nullability. Review nested types
and consumers separately.
Same-repository PRs with compute access also offer **Rows** and **Quality**.
**Check impact** inspects up to 20 SQL and dashboard files under `queries/`
at the target commit. SQL matches are lexical hints. Dashboard matches
identify a table binding, not proof that a changed column is used.

**Quality checks** compares one column across the selected revisions using
up to two server scans. The target must meet the row minimum, null rate
and optional uniqueness rules. A missing base field shows a dash. Empty
targets fail the null-rate check. On a writable branch, **Commit new rules**
creates `queries/<namespace>.<table>.checks.json`. Select **Load rules from Git**
before editing existing rules. **Commit updated rules** checks the branch head
and file version so another writer's changes cannot be overwritten.
See [required quality checks](checks.md#require-a-crab-tables-quality-check).

### Review repository quality

Open **Quality** in Tables to see scheduled checks across the repository.
Administrators see all active rules. Other users need compute access and see
only shared checks. Filter by status or search for a table, column, branch
or owner. Select a table name to open its configured branch or the commit
link to inspect the exact revision that was checked. A changed rule
stays pending until it has a result for the new policy.

**Watch alerts** shows a banner in Tables. Dismiss it to silence the current
results. A later failed check can notify you again. Watching ends when you
turn it off, leave Tables or reload. No email or desktop notification is sent.

The dashboard reads one schedule index and up to 64 policy records. It
opens no table files. While visible, the open dashboard or an active watch
refreshes once a minute. Closing it with watching off stops polling.
Catalog and dashboard reads retry transient connection errors and HTTP
502–504 up to three times. This covers Finder pages, snapshot history,
comparison revisions, file diffs, scheduled column selection and the
second table in SQL. Each retry keeps the original request parameters.
Canceling a search stops retries. SQL execution and edits are never
resubmitted by this policy.

### Monitor a table

1. Open **Quality & access** beside the table name. On phones, use the
   shield or alert icon. Administrators can edit **Settings**.
2. Enter an owner and classification. Enable **Schedule server checks**
   and select a branch. The editor loads columns from that branch, even
   when you opened a historical snapshot. Choose a column and thresholds.
3. Optionally choose **Test rule**. This runs one foreground SQL scan at
   the displayed commit and leaves the schedule unchanged. Adjust the row
   and null thresholds to reuse those counts. **Refresh branch** loads the
   latest commit and clears the preview.
4. Save to queue a check. **Checks** shows alerts and the last 20 results.
   Open a linked commit to inspect the table as checked. Links require
   the matching policy in the current settings or retained audit history.

Drafts survive switching tabs and closing the dialog on the same table.
Reloading the page or leaving the table can discard them. If another
administrator saves first, choose **Review saved settings** before
discarding the draft. **Audit** shows the last 20 policy changes.

On save, the server checks that the selected column still exists in the
branch's current schema. A missing column leaves the previous policy and
schedule intact. Refresh the branch, select a current column and save again.
Checks follow the column by name. Review the schedule after schema changes,
including replacing a column under the same name.

Each enabled save schedules a SQL scan under the saving administrator.
The repository owner runs one due check per maintenance pass. Hourly,
daily and weekly intervals start at completion. A repository can monitor
64 tables. Checks verify current administrator access, match the original
table UUID on the branch and query the pinned commit. Empty tables fail
the null-rate check. Uniqueness excludes nulls. A failed check stays in
history. Fix the schedule or turn it off in **Settings**.

Each run consumes normal foreground SQL capacity and history. Budget for
a full scan per interval, up to the foreground query limits. An interrupted
run can be retried after a two-minute lease. Idle schedules use a bounded
Cell calendar without opening table files. These checks do not publish CI
statuses or send external notifications.

### Table access

Owner and classification are labels scoped to the table UUID across Git
revisions. Results default to administrators. Sharing exposes retained
checks to members with SQL access. **Admin-only SQL and row comparisons**
restricts new server executions, including plans and profiles, for this
table. This control leaves active work, saved results, Git, S3, local
queries and file downloads unchanged. Use repository permissions to
control access to the underlying data.

Repository administrators can open **SQL compute access** in the Tables list
to grant or revoke compute for direct members. Users also need current table
and S3 access. Removing membership pauses a grant until the account rejoins.
Set **Weight** from 1 to 8 to adjust a member’s share of background worker
time during contention. The change applies to new saved submissions.
A higher weight does not increase concurrency limits.

- Start with the sample query or enter one read-only SELECT against `data`.
  Add a second table by name, such as `analytics.customers`, to join it as
  `other` at the same commit. Use Ctrl+Space for completions or insert fields
  from the schema. Run with Ctrl+Enter or Command+Enter.
- Use up to eight query tabs. **Save SQL** stores the name and statement in
  this browser for the signed-in account and table. On a writable branch,
  **Commit new SQL file** adds a new `queries/<name>.sql` at the displayed
  head. Check the statement before sharing it with repository readers.
- **Explain** previews the physical plan without running SQL or adding
  history. **Scan cost** uses your USD rate per decimal TB of selected
  data files. It excludes metadata, delete files, requests and compute.
  Column and row group pruning can reduce actual reads. After a run,
  reopen **Explain** on unchanged SQL to compare the recorded read volume.
- **Query profile** shows the executed SQL and each input's schema, snapshot,
  manifests, files, row groups, physical rows and storage reads. Elapsed time
  includes network transfer and decoding. Chart the result or export CSV or
  JSON. **Stop query** aborts the request. A retry starts a fresh execution.
- **Run in background** submits the same pinned inputs. You can leave the
  page after acknowledgement. If the reply is lost, Tables checks private
  history for the original SQL or comparison request. Check for the run
  before resubmitting an unconfirmed request. Open **Query history** and choose
  **Refresh history** to see status, commit, input snapshots, scan bytes and retained
  size. **View result** loads up to 1,000 rows. Navigate with **Next page**
  and **Previous page**. Charts, filters and downloads apply to the current
  page. Select **Load all rows** to work with the full result up to 4 MiB.
  For larger results, **Download Arrow** saves the complete stream. Retry an
  interrupted download from the beginning. Local background queries can
  return up to 4,096 pages within the shared 1 GiB repository budget.
- History holds up to 24 runs per account and repository. Active runs and
  up to six favorites keep their slots. Background SQL and comparison
  results expire after 24 hours, including favorites. Ordinary history
  expires after seven days or earlier on rotation. A favorite keeps the
  receipt and any saved SQL until you remove it. **Delete run** removes a
  finished receipt, its saved SQL and retained results.
  Saved background SQL can wait in the queue for up to two minutes.
  SQL result IDs remain usable through the API after history rotation.
  **Cancel run** stops a queued or running background query. If completion wins,
  the result stays available. Refresh history after a failed cancellation
  to check the winning state before retrying.
  **Reopen** copies a retained statement into a fresh tab. For a different
  binding, use **Open original revision** first. Edit and run explicitly.
  SQL includes literal values. Clear **Keep SQL in my private server history**
  before running to omit saved statements. Saved SQL also lets the server
  restart a lost local background attempt at its original commit while
  the query is eligible for recovery. This preference stays in this browser
  per account and repository. Save important SQL before its receipt rotates.
- **Column lineage** traces an executed result to its input fields. Choose
  a source to trace affected outputs or a result to trace its inputs.
  The graph shows up to ten columns per side. The list below includes
  every match. Columns used to decide which rows, groups or ordering
  appear are listed separately. Select one to inspect its influence even
  when it has no direct output. **Check impact** scans up to 20 team files
  at the executed commit when the original bindings are available. It
  verifies the revision and file identities before displaying matches.
  Dashboard bindings identify tables. Panel and SQL matches include simple wildcard projections. These hints
  can miss complex expressions or include comments. No SQL runs during a scan.
- **Team library** reads SQL and dashboard definitions under `queries/` at
  the displayed commit. On a writable branch, select **New dashboard**,
  name it, choose query tabs and set each to chart or table. **Commit
  dashboard** publishes those statements and bindings to repository readers.
  Copy the shared link to open that revision. **Refresh dashboard** runs
  one server query per panel, sequentially, with the viewer's permissions.
  **Stop refresh** cancels the active query and skips remaining panels.
- Copy **Pinned revision** to share the commit and table selections. The link
  excludes SQL and results. A historical selection keeps its snapshot ID and
  recorded schema. The default selection uses the current schema and snapshot
  at that commit. Recipients need access and the revision must still be retained.

## Data Studio

### Publish a dataset

1. Open **Datasets** on a writable branch with no detected dataset, or in
   an empty repository. Select **Create dataset**. Visibility stays unchanged.
2. Enter a title and configuration. Optionally add a description, language
   codes and a license. Select **Choose data**.
3. Choose up to 128 nonempty files in one format (CSV, JSONL, Parquet,
   Arrow or TXT) with lowercase extensions. Check each suggested split.
   Paths stay under `data/` with up to 30 subfolders in total.
4. Select **Review dataset**. Check the Git and Git LFS destinations and the
   generated README. Existing plain README text stays below the card. If it
   already contains front matter, edit its metadata in the file editor.
5. Commit the files and card together or propose changes on a new branch.
   Select **Open dataset** to check preparation and inspect the committed rows.
   For a proposal, use **Review changes** to open the pull request form.

If the reply is lost, open **Saved file command** in the same tab. Reselect
the original files or folders. The saved command includes the generated card.
Retry the original request after checking the paths.

### Find a dataset

Open **Browse datasets** in the repository catalog or visit `/-/datasets`
to search repositories by name or description. Select **Filters** to combine
formats, modalities, languages, licenses, tasks and sizes. Choosing French
and English plus MIT finds either language under the MIT license. Counts
reflect the other groups applied across the catalog. During indexing or
on a continuation page, **in checked results** marks partial counts.
When a page is empty during indexing, the browser checks up to two more
windows automatically as the index advances. It stops on a match, a read
failure or a repeated cursor. Choose **Next page** to keep the same filters.

Sort by repository address, relevance or repository metadata update time.
Switch between grid and list without losing your place. **Save search** keeps
up to 20 searches for this account in the current browser. Saved links
include the search text, tags, sort and layout. They reopen on the first page.
Use **Unsave search** to remove a saved link.

Open a result to inspect its pinned revision. Expand the configuration and
split counts to read the description, reveal metadata on mobile or jump to
another split. Select a metadata chip to find
other datasets with the same tag.

In **Rows**, expand **Dataset overview** to see the selected split's row
count and converted Parquet size when available. Follow a field to its
profile at the same commit. A shortened profile counts only the fields
shown. Converted size excludes the original files and index.

The comparison lists up to 16 splits at a time. **Refresh** updates the
other splits. **Unknown** means there is no confirmed status in the
comparison. Open that split to check directly. **Files only** means the
split has no row viewer. A dash indicates an unavailable measurement.

Open **Datasets** in a repository to browse and query data. The revision
picker switches branches and tags. The adjacent commit link pins the selected
file or split to an exact Git commit for sharing. Private datasets use the
same repository access checks as the file browser.

A [Hugging Face push](huggingface.md#push-and-stream-a-dataset) can supply
configurations and splits through the YAML header in `README.md`. Crab resolves
them at the selected commit and automatically queues eligible default-branch
splits. Open **Dataset card** for the rendered description. **Import provenance**
opens the committed `huggingface-source.json` when present. Its upstream
revisions can differ from the local Git commit.

While Crab prepares a split, check its revision, attempt and verified
shard count. A retrying worker resumes automatically. After cancellation
or failure, writers can **Retry preparation** at the same commit and reuse
verified checkpoints. For a source error, fix the files on a branch and
select the new commit. Readers can use **Check status** at any time.

**Rows** and the browser Python sample preserve large JSON integer IDs,
including nested IDs. If your browser lacks exact JSON support, update it
before opening these rows. Cell edits accept only safe numeric literals.

In **Rows**, declared class labels show a name and the stored numeric ID.
Expand **Page distribution** for counts of recognized classes on the current
page. Select a class there or in the column menu to filter by ID. Copying a cell and
exporting JSONL keep the raw value. A missing or inconsistent class dictionary
leaves IDs visible. Open a repository image, audio clip or video in its cell
to load it at the selected commit. Inspect a row to expand structured fields,
read conversations and compare the original row JSON.

In **Grid settings**, **Save layout** keeps column widths, pins, hidden
columns and compact mode in this browser for the same account, repository,
commit, configuration, split and ordered fields. **Reset layout** clears it.

Choose **Gallery** for rows with repository media. Each group of six
previews loads images up to 2 MiB each. Open a card to zoom, play video,
inspect audio waveforms or copy a pinned row link. Larger images and
audio and video files load only when opened. Press Escape to return.

Without README mappings, Crab recognizes conventional names such as
`data/train-00000-of-00002.parquet`, `validation.jsonl`, and `test/data.csv`.
If no split names match, discoverable files form a single train split.
Discovery examines at most 32 directories and 5,000 entries. For larger trees,
use explicit paths in a manifest.
Use the file browser for individual files. To override discovery, commit a
root `crab-datasets.json`. Its optional `card` names a committed file.

```json
{
  "version": 1,
  "card": "README.md",
  "configurations": [
    {
      "name": "default",
      "splits": [
        {
          "name": "train",
          "files": ["data/train/0000.parquet", "data/train/0001.parquet"]
        },
        { "name": "test", "files": ["data/test/0000.parquet"] },
        { "name": "evaluation", "files": ["data/evaluation.sqlite"] }
      ]
    }
  ]
}
```

For version 1, list up to 128 distinct files of the same format and compression
per split. Use exact repository-relative UTF-8 paths. Crab resolves every file
at the selected commit. A single SQLite file opens in the browser only.

For larger collections, use a [version-2 inventory](repository-apis.md#browse-sharded-parquet).
It accepts up to 16,384 native or Git LFS Parquet shards. In **Rows**, project
columns, jump to a one-based row number or filter on the indexed integer and selected profile fields.

**Profile** shows the total row count and available indexed-field statistics.
Open **Profile → Quality report** to check a split for empty fields, mixed
types, constant values and missing data. Change **Missing limit** to flag
fields above that percentage of null or absent values. Select a field for
details. **Download report** saves the counts, findings, coverage and limit
as JSON pinned to the repository ID, commit, configuration and split.
The report uses the loaded profile without scanning rows. Unprofiled
fields remain unknown.

**Check duplicates** reads small pinned splits locally (up to 10,000 rows,
100 pages and 16 MiB). Larger or sharded splits run on the server. Match complete records or a non-null
scalar field. Open example row links to investigate. Download after a
successful scan to require the same check on future reports. The report
includes the field and duplicate count without row values.

Select a trusted **Baseline quality report** to require identical field
names and observed types. Choose the maximum allowed increase in missing
rates in percentage points. PR comparisons run this schema check against
the base profile with zero tolerance. It is advisory in the browser.
Class label changes are reviewed separately.

For a repository rule and scheduled monitoring, [require a dataset quality
check](checks.md#require-a-dataset-quality-check). Downloading the workflow
leaves repository settings unchanged.

For CI, use trusted reports from the same repository and split. Run with
Node 24 from the repository root, substituting the candidate commit for
`$HEAD_SHA` and the allowed increase for `1`.

```sh
node packages/ui/scripts/dataset-quality.mjs baseline.json candidate.json "$HEAD_SHA" 1
```

Exit 0 means the contract passed. Exit 1 means drift or a uniqueness
violation. Exit 2 means missing, partial, invalid or mismatched evidence.
The command compares local reports and does not authenticate their origin.

**Server SQL** can count the split or group by the indexed field when its
values are in 0–511. The browser SQL workbench requires a version-1 split.

**Rows** opens by default for indexable splits. For version-1 splits, search text across the split,
or filter by text, number, boolean, or null. Use **Add condition** to combine up
to eight comparisons with AND. Select a histogram bar or category in a column
header to filter by that interval or value.

Distributions summarize the full
split even when the table is filtered. Select a column heading to cycle through
ascending, descending and source order on SQLite indexes. For larger indexes,
sort arrows open a SQL draft. Review the scan and run it explicitly.

Select a source row number for a side inspector with previous and next controls,
JSON and **Copy row link**. On small screens it opens above the table.
**Copy view** shares filters, projection or SQL at the pinned commit. Links
include literal filter values and query text.

Keep secrets out of both.
**Views** saves named links in this browser for the current account and
repository. Recipients need repository access and run shared SQL themselves.
**Download Parquet** appears when Crab has published a conversion. While the
index builds, **SQL workbench** is available for querying the committed files.

**Lineage, quality and releases** shows a copyable training reference. It
pins repository ID, commit, configuration, split and source paths, including
the upstream record path for imports. Compare a branch or tag to see full
split row counts, observed types, missing values, ranges and top categories.
Checks highlight empty splits, mixed types, missing values and increases in
the missing rate.

For columns with class names in both profiles, expand the changed IDs to
see each old and new label. A dictionary on only one side leaves the mapping
unknown. Checks are advisory and cover profiled fields only.
On a writable topic branch, use **Open dataset pull request** under
**Lineage, quality and releases** to review the branch against the default
branch before submitting.

**Dataset changes** on a pull request lists splits across both commits.
For a shared, non-sharded split with a viewer, enter a one-based starting
row and choose **Compare rows**. The review reads up to ten source positions
on each side. Reordering can shift records. Follow a base or head link to
inspect the original row. A matching window says nothing about later rows.
For reordered data, choose shared primary key fields and **Compare by key**.
Only unique, non-null scalar keys qualify. The browser reads each pinned
split on demand (up to 10,000 rows, 100 pages and 16 MiB per side). An
incomplete scan gives no totals. Download the JSON report for all changed
records including their values and zero-based source indices.

For larger or sharded splits, the server compares up to 16 key fields in
one repository. The server returns complete totals and links to up to 20
examples. Both server checks require prepared revisions and stop without
totals above 250,000 rows, 512 pages or 256 MiB per side, or after 25 seconds.
Use smaller splits if a review exceeds those limits.

Open a profile in Data Studio to prepare an unindexed revision. On a writable
branch, **Draft dataset release tag** opens the existing release form with
the selected commit and training reference. Review the tag and publish there.

For version-1 splits use a JSON pointer such as `/metadata/language` for
nested object fields. In the row inspector, expand an image, audio or video
path to load that file at the same commit. Use a repository-relative path
or an object with a `path` field. Media previews use the file viewer's
50 MiB limit.

Conversation messages and named trace events show up to
100 entries alongside the original JSON. Writers viewing a branch can edit
top-level scalars in a single inline Git JSON Lines file. Enter a JSON
literal of the same type or null. Choose **Stage change** to edit more
fields or use **Next row** to continue on the current page. Review up to
100 staged changes and remove unwanted ones before leaving the table.
Staged values stay in memory and are discarded when the table closes.

Enter a new branch name and choose **Commit and review**. Crab checks
the original commit and blob before writing all changes in one commit
and opening the pull request form. If the branch has moved, reopen the
latest revision and review the affected rows again.

After a completed split SQL query, open **Reproduce analysis**. Review the
executed SQL and choose **Copy analysis link** or **Download analysis record**.
The link includes SQL literals. Keep secrets out of shared queries. Recipients
need repository access and must run the query themselves.

The SHA-256 fingerprint covers repository ID, commit, configuration, split,
engine, scan mode, executed SQL, column names and ordered result values
as represented by the workbench. Use a deterministic query with a stable
ORDER BY. Display filters, charts and table sorting do not affect the check.
It compares results, without authenticating the sender or pinning runtime
versions. Capped results, nested values, unsafe numbers and records over
8 MiB cannot be compared. Cast complex values to text or narrow the query.

Choose **Analyze & export** to work with a filtered selection in the browser.
**Use this page** reuses the loaded rows. **Load all matches** starts at the
first result, keeping search, filters, sort order and projected columns.
Hidden columns are included. If the selection exceeds 1,000 rows, 10 page
requests or 8 MiB of JSON Lines, narrow the filters. A failed scan offers
no partial download.

**Analyze in SQL** opens the selected rows as `data` in a local DuckDB
workbench with inferred types. Run a query to chart or download its result.
Download the original selection as JSONL for exact integers and nested
values. CSV supports up to 256 fields and prefixes formula-like text with
an apostrophe. These local downloads create no export job.

For larger selections, administrators can open **Analyze & export →
Background export · All matches**. Choose JSONL, CSV or Parquet, then
**Queue all matches**. The job starts at the beginning of the pinned view
and follows the same filters or search, sort order and projected fields.
It exports viewer rows, not SQL results. Reopen export history to download.

Jobs stop without publishing partial data above 100,000 matches, 256 pages,
64 MiB of JSON Lines or 64 MiB of output. CSV and Parquet require columns
and at most 8 million cells. CSV protects spreadsheet-sensitive text with
an apostrophe. Parquet uses JSON for nested and mixed fields. Use JSONL to
preserve the distinction between absent fields and nulls.

For a larger source-ordered view, clear sorting and choose **Partition by
source row**. This divides up to 2,000,000 source rows into ranges of
50,000 rows, including rows excluded by the filter. A range exceeding
64 MiB of JSON Lines is halved and retried until it fits or the job
reaches 64 parts. Up to three workers
can claim independent ranges. Each part has its own byte, cell, page and
time budgets. No files appear until every part completes.

**Download manifest** saves the pinned source, filters, projection and
nonempty parts with zero-based offsets, source counts and digests.
Treat it as sensitive if you filtered on private values.
For JSONL, choose **Save one JSONL file** in browsers with a file save
picker. Keep the panel open. The browser streams nonempty parts in order
and checks byte and row counts before closing the file. Canceling or losing
access discards the write. A newly created empty file may remain.
For individual downloads, save nonempty parts in numerical order.
Each has its own row count,
BLAKE3 and authorization check. CSV headers and Parquet types are fixed
when you queue the job. Absent values become empty CSV cells or Parquet nulls.
Sharded Parquet exports use the declared types. Mixed or nested fields and
numbers with ambiguous types use JSON logical values. For older or incomplete
profiles without an export schema, prepare a new split or use JSONL.
Choose JSONL if the selection and schema exceed
the 4 KiB job plan limit. Revoke the job to stop
access to all its parts.

Administrators can queue **Export source rows** for a contiguous range of
up to 10,000 rows and 16 MiB of JSON Lines. This uses original row order
and all fields regardless of projection, filtering or sort.

The repository keeps up to four active or retained exports. Its history
holds up to 12 entries, evicting removed jobs first.

The requesting admin can download, inspect download authorization counts and revoke the
export. Access ends after 24 hours. Revocation cannot recall downloaded copies.
The export controls apply only to these background operations. They do not
restrict Git clones, direct downloads, SQL or the regular read APIs.

Switch from **Table** to **Charts** to choose a histogram, line chart, scatter
plot, category count, or missing-values chart. Charts use the current page of
rows, including any active search or filter. **Chart data** shows the plotted
values in a table. Use SQL to aggregate across the entire split.

Open **Profile** to inspect summaries across the entire split. Browse the
observed column types, see which values are null or absent, and inspect
numeric distributions and top values. **Filter rows** opens the row filter
with the selected column and an observed type filled in.

In **Browser SQL**, query `data` to read the whole split. DuckDB reads native
Parquet shards by column name and fills missing columns with NULL. For CSV,
TSV, JSON, JSON Lines, text and Arrow IPC, wait for preparation. Check the
row and file counts above the editor or select **Download Parquet** to save
the same conversion that SQL reads. SQLite opens its existing tables and views.

For a single unindexed file supported by the browser, **Source file only**
opens the raw file without applying card settings. For a mixed or unsupported
split, expand **Source files** to check its paths. Select **Browse files**
to inspect individual files.

Use the schema browser, query editor, column profiles, or result charts to
explore the split. Workbench search and sorting apply to loaded results. Use a
SQL `WHERE`, `ORDER BY`, or aggregation to operate on the source. Each SQL run
returns up to 1,000 rows, which can be exported locally as CSV or JSON.

Parquet uses HTTP byte ranges and can prune columns and row groups. SQLite and Arrow
load into browser memory and have a 50 MiB interactive preview limit. See
[repository preview APIs](repository-apis.md#render-repository-content-safely) for the underlying
delivery and workload limits.

### Analyze a split in the browser

Open **Python workbench** for an indexed split to work with up to 100 rows
from the selected commit. The workbench loads the sample through the current
browser session and makes it available as a list of dictionaries named
**rows**. Choose a sample analysis from **Examples** to open it in its own file.

**Documents** walks through output APIs, packages, project layout, Git commits,
shortcuts, and full-split loading. Selected guides can open their companion
example directly. Select **Run Python**, **Ctrl+Enter**, or **Command+Enter** to
run the active file. To try a reusable project, select **Run a multi-file
report** in **Examples**. Crab opens the entry file and adds its helper modules
under `src/`.

The workbench fills the space below the Data Studio controls on most screens.
Select **Full screen** to use the full viewport while you work. Press **Escape**
or select **Exit full screen** to return to the page.
Drag a pane divider or focus it and use the arrow keys to resize.

On wide screens, dock **Output** below or to the right of the editor. Minimize
**Output** to make room for editing and select **Show output** to see the
latest results. The project sidebar spans the workbench on wide screens and
can be resized or hidden from the toolbar.

The Python view shows the active configuration and split above the editor.
Open **Dataset controls** to change the selection or Git revision. Select
**Rows** to return to the split and reach other Data Studio views.

On a narrow screen, the workbench starts with the editor and **Run Python**.
Open **Workbench tools** for files, output, examples, documentation, and full
screen.

Crab runs the code in a browser worker using a pinned Pyodide runtime. Crab
serves the runtime with the application on named hosts and `127.0.0.1`. On
other literal IP hosts, the browser loads the same version from Pyodide’s CDN
because browser content security policies cannot scope those hosts by path.

Use **Files** to browse the project tree and see which files were added or
changed in your draft. Filter by name, then press **Enter** to open a single
match. Collapse folders from the Explorer toolbar or use **File actions** to
reveal the active file, copy its repository path, rename it, or delete it.

Selecting a file opens it in an editor tab. Use the arrow
keys to switch between focused tabs and **Delete** to close the selected tab.
Closing a tab keeps the project file. **Run Python** runs the active `.py` file.

Crab opens Python files and the root `pyproject.toml` under `workbench/python/`
at the selected revision. For example, create `src/metrics/__init__.py` and
`src/metrics/summary.py`, then use `from metrics.summary import total` in
`analysis.py`. Both the project root and `src/` are importable. The browser
supports up to 1,000 project entries and 16 MiB of source.

Select **Commit project…** on a writable branch to review added, changed, and
deleted files. Crab saves them in one Git commit. To propose the project on a
protected branch, commit to a new branch and continue to the pull request form.
The saved project is shared across dataset splits at that revision.

Drafts and open tabs are scoped to the account, repository, commit, configuration, and
split in the current browser tab.
If the current revision needs a split index, you can edit the project, install
packages, and commit while it is being prepared. Open **Prepare the dataset
sample to run Python** to start preparation or check its status.

The workbench loads bundled Pyodide packages such as pandas, NumPy, and
Matplotlib when the active file imports them. In **Dependencies**, use
**Browse Pyodide packages** or search by package or import name. Choose a
suggestion or enter a requirement directly.

Type `pandas==` to complete the
bundled version, then select **Install package** to save the requirement.
For an exact name outside the catalog, **Check on PyPI** shows its latest
release and whether it has a pure Python wheel. Type `==` after the name
to complete that version.

Installing, editing, or removing a requirement
updates `[project].dependencies` in `pyproject.toml`. The **Project packages**
list shows saved requirements and resolved versions. Use **Edit pyproject.toml**
to open the manifest beside the dependency list. You can edit that file
directly and run a Python file to resolve its requirements.

The Dependencies panel rewrites the TOML when requirements change, so use the editor to preserve
the file's comments and formatting. The workbench takes
package names, extras, version constraints, and environment markers from this
array.
Micropip checks the package and its dependencies at install time.

A native extension needs a build for Pyodide. See the
[Pyodide package catalog](https://pyodide.org/en/stable/usage/packages-in-pyodide.html).
To use Hugging Face Datasets, install `datasets` in **Dependencies** and run
**Create a Hugging Face dataset** from **Examples**. The browser resolves a version
compatible with its bundled PyArrow and creates a dataset from `rows`.

Use **Update packages** to resolve your saved requirements again, or edit a
requirement to change a pinned version. Crab keeps the current session and its
output while it installs updates. A failed or canceled update keeps that
session available.

A changed environment starts a fresh session.
Crab saves resolved versions for the next
run after **Reset session** or a reload. **Stop** and **Reset session** clear
Python variables and keep the project.

The **Python code actions** menu includes find and replace, line navigation,
comments, indentation, and folding. The browser language server adds
completion, definitions, references, renaming, signature help, and diagnostics.
Hover over symbols for types and documentation, or over underlined code for
diagnostics. The language server reads sources and type stubs from packages
loaded in Pyodide, within the browser's analysis limits.

Use `print()` for console output and `display()` for results. The workbench can
show several outputs from one run, including data frames, JSON, images,
Matplotlib figures, Markdown with Mermaid diagrams, and inline Vega charts.
For explicit rich output, pass a MIME bundle such as
`display({"text/markdown": "## Results"}, raw=True)`.

### Browse a pinned Lance table

Choose a [native Lance split](repository-apis.md#native-lance-splits) in
Data Studio. The LanceDB panel shows the table directory and exact version.
Choose **Connect in Python** for a
[read-only catalog example](repository-apis.md#read-only-lance-rest-catalog)
bound to this commit, configuration and split.

1. Open a row and select **Find similar**, or select a vector preview in the
   table. The bars show signed components scaled within that row. Longer
   vectors show the strongest component per group.
2. Select **Find nearest rows**. Writers can first prepare an
   [exact search index](repository-apis.md#exact-vector-search) from existing
   embeddings. Results show the distance measure and rank. Lower distances
   rank first.
3. Open a match and copy its row link to share that exact snapshot.

Use **Server SQL** for bounded queries or **Profile** for a full summary
of a small split. Parquet download and Python import actions require a
Parquet source or a prepared conversion.

### Compare retrieval before merging

1. Open **Dataset changes** on a same-repository pull request. Choose a
   Lance split present on both sides and expand **Compare retrieval**.
   In Data Studio, open **Lineage, quality and releases** and choose a
   comparison revision. Without a comparison, use **Search native vector index**.
2. Enter the indexed vector column, a record key and the number of results.
   Enter a one-based row number or choose **Paste a vector**. Row mode
   reads the base row once and uses that vector on both commits. The query
   row may itself be a match.
3. Optionally enter a key in **Required result**. Select **Compare rankings**.
   Inspect the index coverage and records entering or leaving the top results.
   Select a rank to open that record at its exact Git revision.

Use an [eligible IVF_FLAT index](repository-apis.md#native-indexed-vector-retrieval)
on each side and embeddings from the same model. A record can leave the
results without being deleted. A missing required result is a review warning.
Each side shows its adaptive probe count and indexed fragment coverage.
For a merge requirement, configure a [version-controlled evaluation
suite](checks.md#evaluate-a-version-controlled-native-suite). Inspect
**Checks → Retrieval release** for the proposed source, tree, suite
digest and per-query results before a promotion or rollback.

### Review a LanceDB update

Open a writable branch and select an [eligible Lance split](repository-apis.md#publish-one-lancedb-transaction).
The native editor needs no Python, checkout or Git token.

1. Choose **Edit rows**. Use **Append row** for a new record or enter a
   one-based row number and choose **Update row** or **Delete row**.
   You can also start from **Edit row** or **Delete row** in the row inspector.
2. Enter plain text, numbers, booleans or JSON arrays for list and vector
   columns. Select **NULL** for a missing value in a nullable field.
   Queue up to 100 changes. Each existing row can appear once. Use **Remove**
   to undo a queued change. Closing the dialog retains queued changes while
   you stay on this snapshot. Leaving or reloading can discard them.
3. Choose **Preview changes**. Check the branch, Git parent, Lance version
   and before/after values. Expand a vector to inspect every component.
   Updates show changed fields only. Appends and deletions show entire rows.
   The branch has not moved. **Back to draft** lets you revise the batch.
4. For recovery across reloads, choose **Save private recovery file** before
   publishing. Keep the file outside Git. Choose **Publish one commit**.
   Data Studio stages data fragments over 900 KiB in Git LFS. If staging
   fails, retry the same update. The branch stays unchanged until Crab
   publishes the file pointers, table files and split version together.
   Existing indexes remain in place. Updated rows move to the end alongside
   appended rows.
5. Check the receipt and use **View parent** or **Open published rows** to
   inspect the exact commits. If the response is lost, choose **Retry same
   update**. After a conflict, check the original outcome before replanning.

**Review update** also accepts a saved recovery file or a proposal from the
[Python writer](repository-apis.md#publish-one-lancedb-transaction). Open
the original branch snapshot, select the JSON file and verify the target
and file sizes. File import shows a file summary. Row-level review is
available when preparing changes in the native editor.

### Use a dataset in Python

Select a configuration and split in Data Studio. Open **Use with…**, choose
Hugging Face Datasets, pandas, Polars, PyArrow, LanceDB, NumPy, PyTorch,
TensorFlow, JAX, or Spark, then select **Copy Python**.
For a README configuration on a server with a configured Hub URL, the Hugging
Face example uses the repository ID, configuration, split and full commit hash.

For a version-1 split on a server with a Hub URL, choose **Dataset Viewer API**
to preview the selected commit with the Python standard library. The example
prints the resolved commit before the rows. Large previews may be truncated.

For Hugging Face Datasets, install `datasets` first and run in
a fresh Python process. Supply a Crab personal access token through `HF_TOKEN`
for private data. The other examples install dependencies and load Parquet
from the pinned source API.

Hugging Face Datasets, pandas, Polars, PyArrow, and NumPy also offer
**Open in Python workbench**. This opens an example that uses the current
browser sample. Install `datasets` in **Dependencies** before running the
Hugging Face example.

For LanceDB, run the copied block in a fresh external Python 3.10+ environment.
Allow disk space for the full split. The example reads the pinned inventory,
streams Arrow batches in file order and creates a local `data` table in
`crab-lancedb/`. All shards must share one Arrow schema. The example refuses
an existing directory. Choose a new destination for a retry or another split.

Check the printed row count and `source.json` for the repository, commit,
configuration and split. If the table has fixed-size float32 vectors, call
`similar(column, query)` with a listed column and a vector from the same model.
This scans the local table. The copy remains on disk after access is revoked.

For the other Parquet examples, Data Studio includes the ordered, commit-pinned
URLs for small file lists. When the inventory spans multiple pages or its URLs
are long, the same block discovers the files as it runs. Both use Hugging Face's
`datasets.load_dataset`. For a private dataset, create a read token under
**Git access** and enter it when prompted.

If you already have the Parquet URLs for a public split, pass them directly as
`urls`:

```python
from datasets import load_dataset

data = load_dataset("parquet", data_files=urls, split="train")
frame = data.with_format("polars")[:1000]
```

The loader returns a Hugging Face `Dataset`. Pass `streaming=True` to get an
`IterableDataset` and iterate over rows or batches. For example,
`data.with_format("pandas").iter(batch_size=1000)` yields DataFrames. The Spark
example moves a small Arrow sample to Spark. For distributed reads of large
committed Parquet files, use [Crab's S3 listener](s3.md#serve-s3-to-accounts)
with Spark's Parquet reader.

Committed Parquet can be read as soon as the commit is visible. For CSV, TSV,
JSON or JSON Lines, prepare the split in Data Studio and wait for its Parquet
conversion to be ready. External readers see the physical Parquet schema.
Data Studio's version-2 schema can give those columns different display names.

### Migrate a Hugging Face dataset

From the Crab source checkout, use the snapshot importer to download a Hub
Parquet export and its dataset card. The importer resolves the export ref to
a Git commit before listing or downloading files, writes the Crab manifest,
and records the export and card commits in `huggingface-source.json`.

```bash
uv run crab/scripts/import_hf_dataset.py \
  cornell-movie-review-data/rotten_tomatoes ./rotten-tomatoes --dry-run

uv run crab/scripts/import_hf_dataset.py \
  cornell-movie-review-data/rotten_tomatoes ./rotten-tomatoes
```

Use `--config` and `--split` to choose a subset, `--revision` to replay a
specific export commit, and `--card-revision` to select a historical card. For
gated or private data, authenticate with the Hugging Face CLI using an account
that has access.

Partial exports require `--allow-partial` and retain the
`partial-` split name. If the Hub has no export, download an exact source
snapshot with `hf download --repo-type dataset --revision <commit>`, then add
its existing queryable files to the manifest.

Create a repository through Crab Server. With an operator-provided storage
URL and direct write access, configure the prepared directory, track the
Parquet files, and publish the revision. For example, with an S3-backed
repository:

```bash
cd rotten-tomatoes
crab configure s3://my-bucket/rotten-tomatoes --no-auto-track
crab track '*.parquet'
crab ship . -m "Import pinned Hugging Face dataset snapshot"
```

When using the HTTP remote from the repository's **Code** menu, publish with
[Git and Git LFS](git.md) using a repository-scoped write token.

Open **Datasets** and select a split. For a published dataset release, tag
the commit and use [Crab release manifests](../../../crab/docs/guides/release-manifests.md)
to record the revision and verify Crab-managed file bytes. Downstream readers
can use standard DuckDB or Python datasets readers against the same Parquet
files in a hydrated checkout. For example:

```python
from datasets import load_dataset

dataset = load_dataset("parquet", data_files={"train": "default/train/*.parquet"})
```

### Relationship to Hugging Face Dataset Viewer

Hugging Face Dataset Viewer uses background conversion jobs and cached APIs for
rows, full-text search, filter expressions, and statistics. Crab Data Studio
offers indexed row browsing and a SQL workbench for a pinned Git snapshot.
Dataset organization stays reviewable in Git.

The importer consumes conversion output published by Hugging Face. Crab's
background worker also converts committed CSV, TSV, JSON, and JSON Lines to
Parquet and indexes each prepared commit and split. Use the
[dataset viewer API](repository-apis.md#discover-and-query-datasets) to check
readiness, download a conversion, and run indexed row, search, and filter
requests. The browser workbench continues to support SQL over repository files.

See [Hugging Face Dataset Viewer](https://huggingface.co/docs/dataset-viewer/index),
[Parquet exports](https://huggingface.co/docs/dataset-viewer/parquet), and
[DuckDB HTTP range reads](https://duckdb.org/docs/lts/core_extensions/httpfs/https).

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
