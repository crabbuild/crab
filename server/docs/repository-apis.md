# Repository browser and application APIs

The browser and JavaScript Object Notation (JSON) API share the same
authorization, snapshot, publication, and storage contracts. Browser links keep
a selected branch for navigation and pin historical pages to a full commit OID.

The blame view links commit OIDs and subjects to immutable commit details. Its
attribution and source panes are separated by a pointer- and keyboard-resizable
handle; arrow keys resize incrementally, Home and End select the supported
bounds, and double-click restores the default.

| If you need to | Read |
| --- | --- |
| Open a tree or find code | [Repository data](#browse-repository-data) and [code search](#search-repository-code) |
| Bring in a repository | [Git imports](#git-imports) or [forks](#public-and-private-forks) |
| Inspect large files | [Dataset queries](#discover-and-query-datasets), [previews](#asset-previews) and [downloads](#file-downloads) |
| Edit files and retry safely | [Repository identity](architecture.md#bind-browser-mutations-to-repository-identity) and [command recovery](#browser-file-command-recovery) |
| Control publication | [Rulesets](#manage-branch-and-tag-rulesets) and [releases](#create-and-manage-releases) |

## Scan the browser feature map

| View | Capabilities |
| --- | --- |
| Repository root | Selected commit, file table, repository details, rendered README, request timing, and Code menu |
| Branch and tag picker | Search, keyboard navigation, default-branch state, and writer-only creation from the viewed commit |
| Branches and tags | Natural sorting, protected/default labels, copied names, immutable tips, default comparison, and guarded deletion |
| Tree and file workspace | Resizable lazy folder-first tree, preserved expansion, breadcrumbs, source, current-file code symbols, format-aware preview, blame, raw bytes, copy, download, edit, and delete |
| History and comparison | Signed pagination, first-parent path history, a persistent change tree with independently scrolling jump-linked diffs, split/unified layouts, and exact revision links |
| Go to file | Bounded full-tree fuzzy search without blob reads; `T` opens and focuses search |
| Search code | Literal UTF-8 text search on a selected branch, tag, or commit, with directory and case filters, snippets, and commit-pinned line links |
| Releases | Releases/Tags navigation, search, drafts, publication, edits, deletion, source ZIPs, and binary assets |
| Pull requests | Conversation, Commits, Checks, Files changed, reviews, shared Markdown formatting, approval state, and merge controls |
| Review requests | Versioned requests for people and teams, inbox delivery, cancellation, submitted-review fulfillment, and reviewer sidebar |
| Pull readiness | `PUT /api/repos/{owner}/{name}/pulls/{number}/readiness`; list/detail responses include `draft` |
| Issues and metadata | Searchable issues, comments, labels, assignees, Markdown formatting and preview, and conflict recovery |
| Settings | Default branch, exact protection rules, and archive state with stale-version checks |
| Appearance | System, light, and dark themes persisted across desktop and narrow layouts |

## Browse repository data

`GET /api/repos` returns the repositories visible to the current principal. Repository reads use `GET /api/repos/{owner}/{name}/{action}`.

| Action | Result |
| --- | --- |
| `refs` | Symbolic HEAD, unborn HEAD, branches, tags, peeled targets, and protection state |
| `commit` | One commit, or the latest first-parent commit that changed a path |
| `commits` | Paginated first-parent history, or the all-parent `rev - base` set |
| `tree` | Paginated raw-byte directory entries |
| `tree-attribution` | Last-change commit summaries for one exact tree page |
| `search` | Bounded fuzzy file-path search without blob-body reads |
| `code-search` | Bounded content search of a verified commit with an exclusive continuation |
| `file` | Highlightable file metadata and content |
| `blob` | Exact Git blob bytes as an attachment |
| `asset` | Signature-checked PNG, JPEG, GIF, or WebP bytes served inline |
| `changes` | Changed paths and object metadata for a comparison |
| `diff` | Split or unified file diff input |
| `blame` | First-parent blame ranges, backed by the generation-bound commit graph |

Common query parameters follow these contracts:

| Parameter | Contract |
| --- | --- |
| `rev` | Ref or full commit OID. Defaults to symbolic HEAD |
| `path` | Optional UTF-8 Git path |
| `path_hex` | Optional hexadecimal raw Git path. Use exactly one of `path` or `path_hex` |
| `q` | Required search query from 1 to 128 characters |
| `limit` | Page or search limit from 1 to 200 |
| `cursor` | Repository-bound signed cursor for directory or history pagination |
| `base` | Optional comparison base. Changes and diffs default to the first parent |

Git paths are byte strings, not filesystem paths. The server does not normalize them. Hex encoding preserves names that are not valid UTF-8.

The repository table first requests `tree` and renders that response without
waiting for history. It then requests `tree-attribution` with the same revision,
path, cursor and limit. Both successful responses include `generation`, `commit`
and `directory_oid`; the browser also compares every entry path and object ID
before adding `last_commit`. A moving branch or navigation race therefore cannot
attach metadata from a different snapshot.

`tree-attribution` reads the exact requested paths from the path-state index in
object storage. It cuts a commit title after 8 KiB. While the index is not yet
published, the endpoint returns HTTP 202 with `state: "indexing"`,
`retry_after_ms`, and `Retry-After`; the browser keeps the rendered tree and
retries.

One page is answered earlier: a maintenance pass
that builds path state from scratch also attributes the default branch's root
page of 100 entries with one bounded first-parent walk, running beside path
state so complete readiness does not wait for it.

The pass stores the proven
page as an immutable object named by that capture's browse-index record, so
every replica serves it: the producing server at once, others after their
2-second record probe. Until complete path state replaces the record, the page
is served with `state: "ready"` only when the reader's own listing has the page's
commit and exact rows.

Other paths, cursors, limits, revisions and later captures
keep the 202 contract, as does an unreadable page. A request for that page that
finds this server's pass running waits up to 10 seconds, holding no read
admission, and reads again once the pass publishes or ends.

The browser's first
request after an import therefore usually returns the page instead of a 202.
Corrupt published metadata returns HTTP 503 and
starts a CAS-fenced rebuild. No case falls back to an interactive history scan.

Initial builds checkpoint the first 32 verified commits, then checkpoint batches
of up to 1,024 commits subject to the buffered input threshold. An interrupted
pass leaves a 202 indexing state and resumes the exact Git generation from its
durable checkpoint.

Browse-reader and background source caches share a two-second change probe of
the capsule root, a stable visible-ref capture and the bounded browse-index
record. Ref CAS can change without changing the root ETag, and graph/path
publication can change without moving a ref; both are checked.

The projection sweep reuses a verified snapshot for as long as a repository has been idle,
from 5 up to 60 seconds. Code-search and dataset followers act only when that
snapshot names a source they have not finished. Pushes and maintenance on a
node invalidate its snapshot at once, and browse reads refresh it.

A push through another replica reaches this node's derived indexes at the sweep's
first visit after the window: about a minute with up to 16 repositories, and
one full sweep cycle once a cycle takes longer than that.

Immutable path descriptors are verified on source changes, explicit invalidation and expiry of
the existing hourly scrub interval. Transport failures retain their source
error; missing or corrupt path metadata retains the corruption response.

One maintenance worker runs per repository. Completion is retained only when
the owned index pass verified the complete source and Cell promotion matched
it. Lease contention or a superseded pass cannot establish completion. Repair
requests and source changes reopen maintenance. A completed source is not built
again between scrubs.

The same pass copies the refs of that source into the repository Cell for pull
request filters. See [Git browse projection, format 2](browse-projection.md).
Trees, blobs and attribution never come from the Cell.

The indexes keep commits that a force push removed. Revision resolution checks
visibility before it consults them, so they never grant access to such history.

Projection reads and ingestion use the same native repository Cell as
collaboration. Cellar owns activation, retention, eviction, and shutdown.
The canonical application schema stores commit summaries and epoch membership;
it is created only during explicit repository initialization. Serving does not
run schema migrations or recreate missing application state.
The full Next.js idle/load gates still require qualification; focused projection
tests do not establish production throughput.

Root commits compare against an empty tree. Path history follows the exact first-parent path. Commit history with `base` instead returns commits reachable from `rev` but not from `base`, across every parent.

For a PR comparison, call `changes` with `base`, `rev`, and `merge_base=true`.
The response includes `base_tip` and `commit` from a single ref capture, plus
`base`, the effective Git merge base. Pin individual `diff` requests to that
effective `base` and `commit`.

Unrelated histories return 422 `no_merge_base`.
When several best ancestors exist, the read selects the lowest object ID for
stable file and review anchors. Git merge-commit generation requires a single
best ancestor and asks the author to resolve more complex histories in Git.

Per-file diffs and review anchors resolve the selected path at those commits
and read its blob-backed content. A mode change counts as a file change even
when both sides have the same blob ID. The complete change list has its own
comparison budget.

## Search repository code

**Search code** can find file contents, file paths, or symbol definitions in
one repository. Select a branch, tag, or full commit, optionally restrict the
search to an exact directory, and select **Match case** when needed. Each
excerpt links to its file and line at the commit searched.

Add qualifiers to the search text to narrow a query. For example,
`language:rust path:/src/**/*.rs symbol:parse` finds Rust definitions in
`src` and its subdirectories. Bare terms match file contents or paths by default.
**Search in** can restrict them to one field. Use `repo:owner/name` to select an exact
repository and `org:` with the organization namespace from the repository
URL or its UUID.

Use `is:fork` for forks and `is:archived` for archived
repositories. For example, `content:retry NOT (is:fork OR is:archived)`
finds code in active repositories that have no upstream. These filters use
current repository access. A query containing only filters lists matching file
paths.

`path:` matches a case-insensitive substring of the repository-relative path.
Use `*` or `?` within one path component and `**` across directories.
For a root-anchored directory glob, use a leading slash, as in `path:/src/**`.
Quotes keep wildcards literal and allow spaces, as in `path:"release notes"`.
Adjacent terms and qualifiers are joined by `AND`.

Use uppercase `AND`,
`OR`, and `NOT`. `NOT` binds first, then `AND`, then `OR`. Parentheses
group expressions. For example, `(dial OR reconnect) NOT path:tests/` matches
either term outside the tests directory. Separate terms can match different
lines in the same file. Quote a phrase to require adjacent words in order.

For mixed queries, `content:` and `symbol:` scope the term they prefix.
`language:` uses the file extension and accepts C, C++, C#, CSS, Go, HTML,
Java, JavaScript, JSON, Kotlin, Markdown, PHP, Python, Ruby, Rust, Shell,
SQL, Swift, TOML, TypeScript, XML, and YAML. Quote text such as
`"repo:owner/name"` to search for the qualifier itself.

Wrap a pattern in slashes to search with a regular expression. For example,
`content:/phase [0-9]+\nstatus OK/` matches text across lines,
`symbol:/^parse_(file|tree)$/` matches definition names, and
`path:/^src\/.*\.rs$/` matches paths. **Search in** also applies to a bare
`/pattern/`. Escape a slash inside the pattern with `\/`. Quotes make an
expression literal.

Content expressions see the full UTF-8 file, with
match fragments linked to their own lines. Larger highlights are shortened.
Match case sets the default for content and symbol terms, and an inline
flag such as `(?-i)` can override the default. The Rust regex engine limits
program size and nesting, and supports patterns without look-around or
backreferences.

`GET /api/repos/{owner}/{name}/code-search` takes `q`, optional `rev`, an
optional directory `path`, `kind=any|content|path|symbol` (default `any`),
`case_sensitive` (default `false`), `limit`
(1–40 matching files, default 20), and an opaque `cursor`. It returns
`{commit, items, scanned, skipped, next}`. Each file carries `path`,
`path_hex`, `more_lines`, and up to six excerpts with `line`, `before`,
`matched`, and `after`.

Supply the same search parameters with `next`
to continue. A cursor binds the repository UUID, commit, and search filters.
Subsequent pages use the pinned commit even if the selected branch advances.
When a query uses `is:archived`, a change to the repository's archive state
returns 409 `page_changed` on a continuation.

Submit the search again to refresh it.
A query accepts up to 512 characters, 24 terms, 12 nested operators,
and 128 characters per literal.
Every request checks current repository access before returning any matches.

A direct page scans up to 128 files in canonical path order. Repository
search can use the index for the default revision and for symbol queries
when its tree matches the selected commit. Indexed pages open up to 128
candidates.

Large blobs above 256 KiB, binary or invalid UTF-8 data, separately stored Crab or LFS
content, and files beyond the parser budget are counted as skipped for modes
that read content. Empty pages can have a continuation. The browser retains
earlier results when a continuation needs to be retried.

**Symbols** matches literal text within definition names captured by the
Tree-sitter grammars for C, C++, Go, Java, JavaScript, Python, Rust, and
TypeScript, including TSX. Pick a result to open the definition at the pinned
line. Definitions follow the grammar's tag queries and exclude references
and plain text mentions. Unsupported file extensions are outside this mode's
scope. [GitHub symbol search](https://docs.github.com/en/search-github/github-code-search/understanding-github-code-search-syntax#symbol-qualifier)

## Preview Crab Agent sources

This opt-in Ask preview exercises private session admission and source tools.
It cannot generate an answer, contact a provider, start a sandbox or write Git
objects. The operator selects a repository UUID and its current catalog
ownership epoch. Transfers require fresh approval. Only signed-in writers on
private repositories that are not forks can use it.

### Operator configuration

Leave `agent_profiles` absent to disable admission. After
[preparing the Agent queue](../CELLAR.md#preparation), install the same
profile on each peer and restart them together. Replace the sample UUID,
epoch, absolute secret file path, retention statement and limits with the
approved deployment values. Never put the key in TOML.

```toml
[[agent_profiles]]
id = "team"
repository = "00000000-0000-4000-8000-000000000001"
owner_epoch = 1
provider = "deepseek-flash"
credential_file = "/run/secrets/deepseek"
retention = "Replace with the approved provider data retention policy"
max_input_tokens = 16000
max_output_tokens = 2048
max_spend_microusd = 1000
max_tool_calls = 16
```

The provider selects a fixed model and HTTPS endpoint. The preview checks
that the credential reference names a nonempty regular file up to 4096 bytes. It
does not read or authenticate its contents. Without an execution table this profile stays in source preview mode.
Tool charges are enforced immediately and shared across all tabs.

### Choose models for a repository

| `provider` and model | Destination | Qualification |
| --- | --- | --- |
| `deepseek-flash` | `https://api.deepseek.com/chat/completions` | Prior live synthetic Ask and Develop |
| `gpt-5.3-codex` | `https://api.openai.com/v1/responses` | Local protocol fixture only |
| `claude-sonnet-4-6` | `https://api.anthropic.com/v1/messages` | Local protocol fixture only |

These are API models running through Pi. Each requires its own approved
provider API credential. A desktop subscription or CLI login cannot authorize
the server. Qualify each integration with synthetic data before allowing
repository content. Review retention, provider terms and peak rates first.

1. Repeat `[[agent_profiles]]` and its [execution table](#run-a-private-ask-conversation)
   for each model with a unique profile ID, a separate credential file per
   endpoint, provider-specific rates and a retention statement. Use the same
   repository, ownership epoch, actor and repository spending limits, organization
   budget and `review_context` across those profiles. Session caps, edit permissions
   and tool limits can differ. Switching models never resets shared spend.
2. Drain existing sessions before deploying a new gateway or worker. After
   restart, [review the repository selection](#restrict-agent-profiles).
   Reapprove changed profiles. Check the returned capabilities on every peer.
3. In **Agents**, choose an approved model and **Ask** or **Develop**.
   A read-only profile cannot edit. Switch back to Ask to see read-only
   choices. Check the destination, source and budget. Prompt starters only
   populate a local draft. Sending starts a private conversation pinned to
   that profile. To switch providers, start a new conversation.

Model changes never cause automatic retries or fallback. Unsupported response
shapes, missing usage or an interrupted paid call can leave a reservation
unconfirmed. Check the session and billing records before starting another.

### Restrict Agent profiles

The operator approves profiles for a repository and ownership epoch.
Until an administrator saves a selection, all matching profiles are
eligible. Readiness, budgets and operator drain still apply.

**Removing a profile revokes its sessions.** Authors lose access to
those conversations. Restoring the profile cannot reopen them, refund
usage or recall data already sent. Existing branches and PRs remain.

1. As a repository admin, open **Agents** and select **Agent profiles**.
   Check each model, destination, retention statement, limit and tool list.
2. Keep the profiles writers may use. Clear all to disable Agent.
   Choose **Save profiles** and confirm any removal.
3. Reopen the settings to verify the saved selection. If the response
   was lost, choose **Check saved profiles**. This only reads the policy.

Use the [repository mutation headers](architecture.md#bind-browser-mutations-to-repository-identity)
with the `/api/repos/{owner}/{name}/agents` prefix. Both endpoints
require a signed-in administrator. Neither returns session identities.

| Endpoint | Contract |
| --- | --- |
| `GET /admin/profiles` | Operator options, selected IDs, opaque `catalog` and current `revision`. The first revision is null. |
| `POST /admin/profiles` | Send a fresh UUID `request_id`, the observed `catalog` and `revision`, and `selected` with up to 64 distinct IDs. A 204 sets the revision to the request ID. |

An identical retry succeeds while that revision is current. A stale
selection, changed catalog or pending publication on a removed profile
returns 409. Check the latest selection and reconcile outstanding
[publication receipts](#review-private-text-changes) before trying again.
New and changed profiles require fresh selection after the first save.
When no ready profile is selected, `GET /capabilities` can return
`repository_policy`. A saved selection cannot enable a missing worker.

### Browser request sequence

Use `/api/repos/{owner}/{name}/agents` as the prefix. Use the
[repository mutation headers](architecture.md#bind-browser-mutations-to-repository-identity)
and the signed-in browser session for POST requests. All reads are private
to the submitting account.

1. Read `GET /capabilities`. Verify `source_preview`, the approved profile,
   destination, retention and limits. The response sets `model_execution`
   to false.
2. For an issue, read `GET /issues/{number}?version={issue_version}` using
   the version shown on the issue page. Check the returned number, version,
   title, body and `truncated` flag. Crab screens the full title and body
   before returning up to 100 body lines or 4096 UTF-8 bytes. A JSON `null`
   means the disclosure check withheld the issue. A 409 means the version
   changed. Reopen the issue to select the updated text. This preview
   consumes no session, tool slot or model request.
3. Send `POST /sessions` with a fresh request UUID, `mode` set to `ask`,
   `profile` set to the selected ID, `expected_model` copied from the profile's
   `model`, `branch` set to a full branch ref,
   `expected_head` set to its exact 40-digit commit and a nonblank `prompt`
   up to 16 KiB of UTF-8 text. The JSON string, including quotes and escapes,
   must also fit in 30 KiB so the prompt can replay in one event. To attach
   an issue, include both `issue` and the displayed `issue_version`. An edit
   before admission returns 409. A model mismatch also returns 409 before
   disclosure. Omitting `expected_model` permits only `deepseek-flash`.
   A 202 response returns `session_id`.
4. Recover a lost response with `GET /submissions/{request_id}`. Reusing
   an ID with changed input returns 409. Check `GET /sessions/{id}` for
   the transition from `starting` to `queued`.
5. Send one of the following bodies to `POST /sessions/{id}/context`.
   Verify the returned commit, source links and omissions. Stop early with
   `POST /sessions/{id}/cancel`.

| Tool request | Read boundary |
| --- | --- |
| `{"tool":"search_code","query":"publish","directory":"src"}` | Case-insensitive literal. Optional directory. Scans up to 32 files, returns up to eight matching files with up to six excerpts each. |
| `{"tool":"read_file","path":"src/main.rs","start":1,"end":40}` | One-based inclusive range of up to 100 lines from an ordinary UTF-8 Git blob up to 256 KiB. |
| `{"tool":"read_issue","number":42}` | Only the issue selected at creation. Returns 409 after an edit. No comments or attachments. |

Treat excerpts as untrusted data. File and issue excerpts use at most
4096 bytes each. A complete 4096-byte excerpt has `truncated: false`.
The issue preview distinguishes the full body from an excerpt. Comments
and attachments stay excluded in either case.
Pages are capped at 32 KiB. Check `omitted`, `skipped`
and `truncated` before interpreting a result. A missing reachable commit
returns `source_unavailable`. Each attempt consumes a slot before reading,
including a failed read. Once queued, `GET /sessions/{id}` returns the
number of attempts charged in `tool_calls`. Exceeding the tool limit
returns 429 without increasing the count. The preview expires after ten
minutes.

Cancel removes the Repository permission and any pending start. A delivered
session erases its prompt on the original expiry alarm. Losing the original
login, Write grant or current profile prevents tool release, including for
reads already in progress. A new browser login cannot renew the original
delegation. The [HTTP tests](../src/api/agents/tests.rs) cover these paths.

A repository administrator can use **Stop a session by ID** on the Agents
page or send `POST /admin/sessions/{id}/cancel` under the same API prefix.
Use the UUID from the end of the author's session URL. This revokes access
to that conversation. The response is an empty 202 even when the ID is
absent. Administrators gain no access to another author's list, prompts,
tool results or deletion route. An in-progress publication can return 409.
Recover it with the original approval before retrying cancellation.

## Run a private Ask conversation

**This sends prompts and selected repository content to the chosen provider and can incur
charges.** Only enable it on a trusted host with an approved retention policy
and rate schedule. Use [approved profiles](#choose-models-for-a-repository)
on a private, non-fork repository.
Organization repositories require an additional shared budget.

Configure the same `auth.state_key_file` on all peers before enabling
execution. Crab derives the private history key from this secret. Protect
the Cellar database and backups with encryption at rest. Preserve the key
until [drain and cleanup](../CELLAR.md#drain-the-agent-pilot) finish.

1. On Linux ARM64, [install and check the signed worker](../CELLAR.md#install-the-agent-worker-offline).
   For a local development fixture, install Node 24 and run
   `npm ci --prefix packages/agent-worker --ignore-scripts` from the repository
   root. Use the same read-only installation on each server.
   Keep credentials outside the worker directory. The server embeds the script,
   checks the package lock and starts Node with an empty environment and read
   permission for dependencies. Linux needs `/usr/bin/bwrap` with namespace
   creation enabled. The local macOS trial needs `/usr/bin/sandbox-exec`.
   Both launchers deny direct networking. Install trusted dependencies and
   enforce per-process resource limits on the host. These launchers only run
   Pi. They provide no authority to run user commands. A failed
   [worker startup check](../CELLAR.md#agent-worker-startup-check)
   disables execution on that installation until a successful restart.
2. Add the following table directly below the approved profile. Supply absolute
   paths and **replace all example accounting values**. These are fixture rates,
   not provider pricing. Set upper bounds covering all billable input and output.
   Use a distinct profile ID when switching from source preview to paid execution.

   ```toml
   [agent_profiles.execution]
   node = "/opt/crab/agent-worker/RELEASE/node"
   worker_directory = "/opt/crab/agent-worker/RELEASE"
   review_edits = false
   review_context = false
   rate_version = "fixture-only"
   input_microusd_per_million = 10000
   output_microusd_per_million = 20000
   actor_spend_microusd = 10000
   repository_spend_microusd = 50000
   ```

   A longer conversation retains private history, any Develop source pin
   and one of four repository slots until deletion or expiry. To allow
   more time for review, set `session_minutes = 90` in the execution table.
   The default is 10 minutes. Accepted values are whole minutes from 10
   through 10,080 (seven days). This applies to both Ask and Develop.
   Source preview alone always expires after ten minutes.
   [Drain active sessions](../CELLAR.md#drain-the-agent-pilot) before
   changing this setting. It changes the approved profile digest.

   For organization repositories only, add the following table after
   `[agent_profiles.execution]`. Replace the example UUID with the catalog
   organization ID. Choose cumulative limits in microdollars. Repeat the
   identical table on every approved repository and peer for this organization.

   ```toml
   [agent_profiles.execution.organization_budget]
   id = "01941d40-a8b2-74ee-b639-8d0671d97033"
   version = 1
   spend_microusd = 25000000
   actor_spend_microusd = 5000000
   ```

3. Check `model_execution` on the selected profile before submitting the
   same Ask request described above. A 202 records acceptance. Execution
   continues after a disconnect. The manual context endpoint is disabled
   for these sessions.
4. Read session detail for the revision, source, status and recorded usage.
   Once delivery leaves `starting`, read `GET /sessions/{id}/events?after=0`.
   JSON returns `events`, `next` and `last_seq`. Request `Accept: text/event-stream`
   for committed events with sequence IDs. Confirm a sequence only after the
   blank line terminating its frame. Resume from the last confirmed ID
   using `after` or `Last-Event-ID`. Streams close when a turn finishes,
   pauses for input or reaches 60 seconds. A future cursor returns 409.
   Disable proxy buffering for this route. An open stream uses a bulk
   read slot. If capacity is exhausted, honor `Retry-After` on HTTP 429.

   To see provisional answer text, add `&preview=true` to the SSE request.
   After a saved `reserved` event at sequence 2, a frame can look like this

   ```text
   data: {"type":"preview","after":2,"text":"The parser reads"}

   ```

   A preview has no `id` or `seq`. Replace the previous preview with the
   full prefix only while `after` matches the latest reservation. Keep the
   saved cursor unchanged. Discard the preview on the next committed event,
   disconnect, expiry or loss of access. Never use it to resume, bill, copy
   an answer into Develop or authorize a tool. Only the worker's process
   can provide previews. JSON history and default SSE carry saved events only.

5. If the last event is `waiting`, show its `question` and `choices` as
   plain text. Wait for the author to choose. Send `POST /sessions/{id}/resume`
   with a fresh `request_id`, the event's `seq` as `revision`, and the
   zero-based `choice` index. For example, to select the second option at
   revision 4, send the following body with a new UUID.

   ```json
   {"request_id":"01941d40-a8b2-74ee-b639-8d0671d97033","revision":4,"choice":1}
   ```

   Reconnect after that revision. The `answered` event contains the request
   ID and selected text. If the response was lost, check for that event or
   retry the identical body. A stale revision, conflicting answer, missing
   choice or index outside the list returns 409. Reload before choosing again.
6. After `completed`, send `POST /sessions/{id}/turns` with a new
   `request_id`, the observed integer `revision` and a nonblank `prompt`.
   The same prompt limits apply as for a new session. A 413 with
   `x-crab-write-outcome: rejected` lets you edit and send with a new ID.
   Retry the exact same body after a lost reply. Verify the next assistant
   event and the cumulative usage. Stale turns and conflicting retries return 409.

The server fixes `expires_ms` at admission. It includes time spent waiting
for clarification, testing and reviewing changes. Check **Limits** for
the session lifetime before sending and the exact local expiry afterward.
The profile returns `limits.session_minutes` and `limits.queued_seconds`.
The latter stays at 600 even when the session lasts longer. A start without
a timely delivery acknowledgement expires after ten minutes. A delivered
turn that outwaits the worker queue can stop earlier than the session.

Each conversation accepts up to 20 turns. After a completed turn or while waiting for your answer, the UI shows
the unused turn, input, output, tool and spend allowances for this conversation.
A shared budget may still prevent a new request.

The session list and detail return `remaining_turns`. The opening prompt and
each accepted follow-up use one turn. Clarifications, resumes and retries of
the same submission use none. At zero, finish the current turn and review
or publish its changes as usual. A fresh follow-up returns 409. The UI
shows **Turn limit reached** when the last turn completes.

Token, tool and spend ceilings apply cumulatively across turns.
Each turn allows 32 decisions.
A decision can request one tool or return text. Crab reserves remaining input
capacity and up to 2048 output tokens, rounding each charge up to a microdollar.
The Repository serializes actor and repository spend for the ownership epoch.
For an organization, the Organization Cell additionally reserves the same
maximum against the organization and the actor across all its repositories.
The browser shows these two shared ceilings before submission. A refusal
releases the unused repository hold and ends the turn before dispatch.

Shared spend counters have no automatic reset. Drain old sessions and increase
`version` when changing a shared ceiling. The first new reservation attempt
installs the higher version even if the new limit refuses it. Older versions
and conflicting limits at the same version then fail closed. Settling an
older decision uses its original reservation and preserves the new policy.

The session's `usage` sums saved decisions. Check the interruption reason
before interpreting a `reserved` event. Its `maximum.microusd` is an
upper bound. A budget refusal can follow it without any model request.

| Interruption | What Crab knows | Recovery |
| --- | --- | --- |
| `queue_timeout` | The worker queue deadline elapsed. This wait consumed an attempt without a new model call. | Choose **Resume from checkpoint** if available. Expiry stays fixed. |
| `reservation_unconfirmed` | The budget hold could not be confirmed before dispatch. This step sent no model request. | No resume. Check the [debit](../CELLAR.md#drain-the-agent-pilot) and any shared hold. |
| `unconfirmed_charge` | The provider may have processed the request. Crab has no saved decision. | No resume. Keep the maximum separate from recorded usage. Check provider records before starting another session. |
| `settlement_unconfirmed` | The decision and its usage are saved. One or both budget updates could lack confirmation. | When `resumable` is true, resume to settle that decision again using its original identity. The provider does not receive the same request twice. |

The UI reads **Tool attempts** from `tool_calls` in the session list and
detail responses. The Repository charges each admitted attempt before the
tool runs. A selected attachment uses one slot. Retrying a read after a
lost result can use another. Replaying a saved result or answering a
clarification uses none. The agent can still respond with text when no
tool attempts remain.

In Ask and Develop, `ask_user` consumes one tool call. It permits a question
of up to 512 UTF-8 bytes and two to five distinct options of up to 160 bytes
each. Waiting releases the worker and keeps the original expiry. The answer
goes to the model and grants no permissions. Publication still requires
separate review.

If an interrupted session reports `resumable`, send `POST /sessions/{id}/resume`
with a fresh `request_id` and the observed `revision`. Omit `choice`. A resume
retains the existing tool receipts and spending limits. Three failed attempts
exhaust the turn. Waiting for clarification does not count as a failure.
An unconfirmed charge cannot resume.

Crab seals committed history in encrypted repository objects at decision
boundaries once the inline records reach 12 KiB. Each session can store
64 pages. The active journal, including its index and the next record,
must fit in 63 KiB. A single large observation can still exhaust this limit.
Each JSON response can contain events from one sealed page. After
the final sealed page it also includes newer inline events that fit
the 32 KiB response limit. Always use the returned `next` cursor until
it reaches `last_seq`, even after a short page.

After a stream break, read the session again. For the same authorized
session, resume with `after` equal to the last consecutive sequence you
received. Discard the transcript on access loss or expiry. If the new
revision is behind your cursor, reload the history before taking action.
The [browser recovery guide](../../../packages/ui/docs/recovery.md#crab-agent-conversations)
describes the separate steps for an unconfirmed write.

If a page is unavailable or fails verification, the events request can
return 503 and the worker can interrupt with `payload_unavailable`. Restore
the original object and key before reconnecting and resuming. A retry
cannot reconstruct missing content from the branch.

During an [operator drain](../CELLAR.md#drain-the-agent-pilot), capabilities
include `disabled_reason` set to `draining` alongside existing profiles.
New submissions return 503 with `X-Crab-Write-Outcome: rejected`.
Existing submission IDs, authorized follow-ups, reviews, cancellation and
deletion remain available. A cancelled or expired session with archived
history occupies a slot until its private objects are confirmed gone.

Use `GET /sessions` to list the current author's conversations. Sessions
that expire while Crab reads their private history drop out of the list.
A successful
`POST /sessions/{id}/cancel` returns 202 once revocation is accepted. An
in-flight child can still be draining. `DELETE /sessions/{id}` revokes the
permit, removes access to the history and schedules deletion of private
objects. Neither operation refunds
uncertain model charges. Reloading with a different login cannot extend
the original delegation.

Keep secrets out of prompts and approved repositories. The disclosure
filter skips credential paths and files containing recognizable credentials
before extracting lines. It cannot identify every possible secret.

### Develop from an Ask answer

Use **Develop from this answer** to start a separate private task. The
repository must allow [reviewed edits](#review-private-text-changes).
The original Ask stays read-only. The new conversation has its own limits
and expiry. Both count against the same shared budgets.

1. Open a completed Ask and choose the action under one answer. Review the
   exact text, provider, spending limit and commit. If the branch moved,
   start a new conversation at the current tip.
2. Confirm the copy and enter the change you want. Only this answer is
   copied. It can contain source excerpts. Deleting the original Ask later
   does not erase the copy.
3. Choose **Send request**. Verify a new session URL and open **Answer
   copied from Ask** to check the text. Review any proposed changes before
   publishing.

For the API, submit a new `POST /sessions` in `develop` mode with a fresh
request ID, the original profile, branch and commit, and no issue. Set
`selection` to the Ask session ID and the sequence of an `assistant` event.

```json
{"kind":"answer","session":"01941d40-a8b2-74ee-b639-8d0671d97033","seq":3}
```

Crab checks the original author's access before admission and again before
copying the answer. The copy consumes one tool call and appears as an
`answer_context` event. It goes to the model as untrusted context. A deleted
or revoked source cannot supply a new copy. After a lost admission reply,
check the original request ID even if the Ask has expired.

### Attach a source

To include repository guidance when starting Ask or Develop, choose
**Attach file** beside the branch in **Agents**. This also works from an
issue. Enter a repository-relative path such as `AGENTS.md` or
`crates/crab-server/AGENTS.md` and choose **Preview file**. Crab reads the
first 100 lines or fewer at the displayed commit. Adjust the range and
review the preview before sending. **Remove attachment** unlocks the
branch and keeps the draft prompt. Other entry points with a selection
already use the single attachment slot.

Use an ordinary UTF-8 file up to 256 KiB. To start from the code viewer
instead, open the file on a branch.

1. In **Code**, click a line number. Shift-click a second number to extend
   the range. A permalink such as `#L7-L9` also selects those lines.
2. Choose **Ask about lines 7–9** for that selection. With no selection,
   **Ask about file** starts with the first 100 lines or fewer.
3. Review or edit **From line** and **Through line**. Select 1–100 lines.
4. Read **Attachment the model can read** and check the commit and provider.
   Expand **Exact attachment data** to inspect the full page, including
   metadata. Reopen the source if the branch moved.

The browser sends the path, range and revision without copying the source
text into the request. Crab attaches up to 4 KiB and reports truncation.
Crab supplies guidance as untrusted data. It cannot change tool permissions.
The agent can still request other authorized reads at the same commit.

In JSON and live events, `file_context` contains the saved `text`,
`truncated` flag and a `source` citation with `label` and `url`.
It uses the original event sequence. The excerpt reflects the line
endings and byte limit of the model input. Replaying it reads the private
journal even if the branch moves. A later `read_file` uses `tool_result`
and shows only the citation. Both require current access to the session.

**Additional disclosure.** Set `review_context = true` only for a disposable
repository approved for sharing PR comparisons, reviews and job logs.
The default is false. Paths, comments and output can contain sensitive data.

| Entry point | Required source |
| --- | --- |
| **Ask about changes** | Files changed tab on an open same-repository PR. Both branch tips must match. The comparison includes up to 64 paths and change types since the merge base. |
| **Ask about review** | Published, unresolved, visible comment on an open same-repository PR. Both branch tips and the comment version must match. Excludes suggestions, replies and pending reviews. |
| **Investigate failure** | One completed nonzero-exit log page from a failed branch or PR attempt. Only rendered lines and up to four matching annotations. The log must outlive the entire agent session. |

To share just the error, click its line number in Actions before choosing
**Investigate failure**. You can also check **Share selected log lines only**
in the composer. Adjust **From line** and **Through line** and check the
preview. Numbering starts at 1 on each page and includes redacted lines.
Crab checks the entire rendered page for sensitive content before sharing
the selected output. Ranges exclude page annotations.

For the API, supply both inclusive endpoints in `range`. Crab rejects a
null, incomplete or out-of-page range and selections over 100 lines or
4 KiB. Omit `range` for the page excerpt, which puts stderr first and
can truncate output at either limit. Preview and initial attachment each
read at most one stored log chunk (32 KiB), independent of job length.

To preview any of these four sources, send `POST /selection` with
`profile`, `branch`, `expected_head` and `selection`. Use the same writer
session, CSRF token and repository ID as for `POST /sessions`. Preview
reads the source without starting a session, spending a tool call or
contacting the provider. The composer waits for edits to settle, refreshes
on return to the tab and blocks sending if Crab withholds the source or
cannot verify it. It does no background polling for the attachment.

Check the returned `commit`, `truncated` and `omitted` fields. The excerpt
is in `item.text`, `changes`, `body` or `lines` with `annotations`. A 409
requires a fresh selection. Submit the same selection coordinates with
`POST /sessions`. Crab checks access and reads the source again when the
agent needs it. Preview grants no continuing access.

Supply one optional `selection` in the execution request. Replace IDs and
versions in these examples with the values from the source.

```json
[
  {"kind":"file","path":"src/main.rs","start":1,"end":20},
  {"kind":"comparison","pull":3,"base":"1111111111111111111111111111111111111111"},
  {"kind":"review","pull":3,"thread":2,"version":1,"base":"1111111111111111111111111111111111111111"},
  {"kind":"failure","run":"00000000-0000-4000-8000-000000000002","attempt":1,"job":"test","cursor":0},
  {"kind":"failure","run":"00000000-0000-4000-8000-000000000003","attempt":1,"job":"verify","cursor":1,
   "range":{"start":7,"end":9},
   "comparison":{"pull":3,"base":"1111111111111111111111111111111111111111","tested":"2222222222222222222222222222222222222222"}}
]
```

For a comparison or comment, use the PR head ref as `branch`, its commit
as `expected_head` and the base branch tip as `base`. Crab computes the
merge base. For **Ask about changes**, Crab checks both tips before and
after reading the comparison. The encoded `changes` array fits in 8 KiB,
including brackets, commas and escaped filenames. Entries contain only a
path and change type. Crab marks the list truncated when it omits paths
and stops if no eligible paths remain. The agent can request files at the
head under the regular read policy.

For a branch failure, select the exact branch and commit of the run and
omit `comparison`. For a PR failure, select the PR head as above. Set
`comparison.tested` to the private merge commit tested by Actions.
Crab matches the attempt, PR number, base, head and tested commit. The
PR must still be open in the same repository. Both tips must still match
before inference and approval. Fork and merge queue runs are excluded.
Develop proposes a separate draft against the head branch. The failed
attempt keeps its result.

The initial attachment consumes one tool call. Crab saves the excerpt
before inference. A changed review or unavailable source interrupts the
turn. The model has no tool for requesting other threads or log pages.

## Review private text changes

**Experimental.** Keep `review_edits` off outside disposable qualification
repositories. For optional offline commands see [the isolated trial](#run-an-offline-command).
Do not interpret model text as a test result. Ordinary publication can notify users and
trigger workflows.

1. Set `review_edits = true` on the execution profile before creating a new
   session. Check for `edit_files` in capabilities. Select **Develop** in
   **Agents** or send `mode` set to `develop`. Crab captures the exact
   selected commit. Only the session can use that hidden root. From an
   issue, choose **Implement with Agent** to pin the issue version and
   include its reference in the draft text before approval.
2. Review `GET /sessions/{id}/changes?revision=R` after completion. Set `R`
   to the `revision` from `GET /sessions/{id}`. The response includes
   the workspace revision, original and replacement contents, target branch,
   commit message and PR text. `current_head` and `branch_exists` report
   the base tip and whether the destination exists in the same Git view.
   Load [every page](#load-the-complete-review) before approval. A follow-up
   invalidates the previous proposal.
3. Confirm the reviewed digest with `POST /sessions/{id}/publish`. Supply
   only `request_id`, `revision` and `digest`. A successful response contains
   `commit` and `pull`. The branch name is `agents/<session-uuid>`. Before
   saving a new approval, Crab returns 409 if the base moved or disappeared
   or the destination already exists. Start a new session for a fresh diff.
4. After a lost reply, choose **Check publication**. For API clients, send
   the original approval body to `POST /sessions/{id}/publish/check`.
   This can record a confirmed result in private history. It cannot approve
   a proposal, publish a branch or create a PR. Reload changes for the
   saved state. Check again if the original request could still be running.

| Check result | Next action |
| --- | --- |
| Both fields null | No confirmed Git receipt yet. Only retry after review if the base is current and the destination is free. |
| Commit, null pull | Open the published commit. If the comparison is current, choose **Retry draft PR** after review. |
| Commit and pull number | Open the PR. The original submission is still recoverable after branch movement. |
| `comparison_changed` | The PR owner rejected this comparison. Keep the published branch. Choose **Review current branch comparison** to inspect both tips before creating a PR manually. |
| `open_pull_exists` | Inspect the existing pull request for these branches. |

A branch name alone never proves publication. Even when the destination
exists, use the original approval to check for a receipt. A check before
approval returns two null fields even if the base moved.

A null field means the effect is unconfirmed. Retry with the **same**
approval body at `POST /sessions/{id}/publish` and a current login.
Crab keeps the original file-command and draft submission IDs. A confirmed
draft rejection releases the publication hold so the author can delete the
conversation. Neither deletion nor recovery rewrites the published branch.

### Inspect workspace paths

In Develop, Pi can call `list_files` with a repository-relative directory
or `""` for the root. Each call counts as one tool attempt. Crab seeks
through up to 64 Git blobs plus one lookahead without reading file bodies,
then merges private additions and deletions in path order. Each `files`
array contains at most 64 paths and fits in 8 KiB encoded.

When a result has `next`, Pi can pass that number as `cursor` for the same
directory and workspace revision. A page can be empty and still have
more entries. The private receipt holds the raw seek path, including when
the last entry was filtered. A boundary over 4 KiB stops the listing with
`listing_limit`. An unknown cursor, another directory or a changed workspace
returns `stale_listing`. Restart by omitting the cursor.

The author's `file_list` event shows the directory, workspace revision,
returned paths and `truncated` flag. Expanding it in **Tool activity**
reads the saved page without another request. A path listing cannot verify
content or provide an edit version. Pi must use `read_workspace` for that.

### Check what Pi read

In **Tool activity**, expand the path and revision under **Reading workspace
file**. A successful `read_workspace` result includes `workspace_path`.
The author's `workspace_read` event contains that `path`, the workspace
`revision`, the full-file `version` and the exact `text` returned to Pi.
An empty string is an empty file. A missing file has null text and version
`absent`. Refusals remain `tool_result` events with an omission reason.

An excerpt has a zero-based byte `offset` and a nullable `next` offset.
Full reads have neither offset set. The browser shows inclusive byte
positions starting at one. **Show escaped text** reveals line endings.
Reopening a saved excerpt reads no Git data and never retrieves the
private full-file snapshot.

After an accepted batch, the `workspace` event names the distinct paths
in `edited` or `imported`. Its `file_count` counts all paths still different
from the pinned commit. A restored path appears in the batch even when
that count falls to zero.

### Load the complete review

Each response includes `file_count` for the entire review and a sorted
`files` array of complete before/after pairs. If the first page returns
one of three files, request `GET /sessions/{id}/changes?revision=R&offset=1`.
Keep the same revision and set `offset` to the number of files already
received. Stop at `file_count`. An empty workspace returns zero files.

When a pair exceeds the page budget, `files` is empty and `partial_file`
contains the original in `before`. Fetch the same revision and offset
with `&after=true` for the replacement in `partial_file.after`. Both
responses must name the same path, expected blob and mode. The other
side is null in each response. **Neither response represents a deletion
or addition.** Count one file only after receiving both sides.

A non-null side is a UTF-8 string or an object with `bytes` and `zlib`.
For the latter, decode standard base64 and inflate a single zlib stream
within the declared byte count (maximum 64 KiB). Require an exact length,
a valid checksum, no trailing input and valid UTF-8. Preserve any byte
order mark and line endings. Discard the review on a decoding error.

All pages share one approval digest. Discard the partial review if a path
repeats or if the digest, current head, `branch_exists`, publication
receipts or file count change. Start again from the session detail.
A stale revision, an invalid
page boundary, `after=true` on an ordinary page or an unversioned request
for a multi-page diff returns 409.
The UI waits for the complete set before showing previews or approval.
Publication rechecks every original against the pinned tree.

### Edit a passage

To change part of a file, ask Develop to replace a unique passage. After
`read_workspace`, Pi can use `edit_files` with the same path, revision and
file version. It sets `find` to the exact passage, `text` to its replacement
and `delete` to false. An empty replacement removes only the passage.
Omit `find` for creation or to replace or delete a file read in full.

Larger or heavily escaped files return `truncated: true` with a full-file
version and an excerpt of up to 4096 bytes. The response gives the zero-based
byte `offset` and, when more remains, `next`. Pass `next` as `offset` to
continue or set `start` to a one-based line number. Use only one selector.
Crab saves the original privately. Pi receives only the requested excerpts.
Each `find` must fit inside a single excerpt read at this revision and
match exactly once in the entire file. Otherwise Crab refuses the batch.
Whole-file replacements, imports and deletions cannot overwrite a file
read in excerpts.

Pi can change several passages in one file with a single read. Each
operation uses the same file version. Crab finds all passages in the
original text, so a replacement cannot create a match for another edit.
Passages can touch but cannot overlap. A whole-file operation must be the
only operation on that path.

Crab refuses the entire batch if a passage is empty, unchanged, missing
or matches more than once, including overlapping matches. Conflicting
edits, stale versions and passage edits that leave a file unchanged also
stop the batch. **Tool activity** shows the reason. A successful batch
advances the workspace by one revision. Pi must read that revision before
another partial replacement. Expand **Exact contents** to verify line
endings and surrounding text before approval.

Repeated reads of a path at the same revision give Pi one stable edit
reference. If an edit or import fails a version check, Pi can correct the
batch using references from its current reads. A stale revision requires
fresh reads. The third refused batch in a turn stops inference with
`budget`. The tool, token and spending limits can stop it earlier.

Each accepted edit or import reports `file_count`, the number of paths
that still differ from the pinned commit. Restoring the exact original
bytes or deleting a newly added file removes that path from the diff
and frees its review space. A batch that leaves the workspace unchanged
returns `unchanged_files` without advancing the revision. As with other
refusals, the tool attempt still counts. A zero-file workspace cannot
be proposed or published.

The pilot limits ordinary UTF-8 files to 64 KiB each, eight operations per
edit and 24 changed files. Files over 20 KiB or over 23 KiB as JSON strings
must fit in 23 KiB of base64 after zlib compression. Poorly compressible
files can reach this limit sooner. The encoded workspace manifest has a 24 KiB
limit. Original and replacement text, paths and file metadata have a
separate 48 KiB review budget. Each side must fit within 24 KiB after
JSON encoding with the file metadata. Command captures still share 8 KiB.
Each response reserves 8 KiB of its 32 KiB for the proposal and other
metadata. At most four pages are needed. The 4 KiB model
argument limit applies to the request. File and review limits apply to
the complete result. Shared history limits can bind first. Secret paths,
workflow and policy files, pointers, symlinks and submodules are excluded.
Each acknowledged edit records the manifest digest against immutable
decisions and private tool results. Review reads
the retained tree again and checks original blob IDs and modes. Expiry
retires the hidden root independently of the published branch.

## Run an offline command

**Qualification only.** Use synthetic repositories. A command can read
the entire captured checkout, including files omitted by the excerpt tools.
Up to 4 KiB of combined stdout and stderr can go to the model. Recognizable
credentials and terminal controls cause withholding of the output. This
screen cannot detect arbitrary encodings or fragments. Keep real secrets,
private datasets and unrelated code out of the trial repository.

1. Prepare the [dedicated execution host](../CELLAR.md#agent-command-qualification).
   Set `review_edits = true` and `sandbox_catalog` to the lowercase SHA-256
   of the exact signed JSON bytes on the same `[agent_profiles.execution]`
   table. Omitting the pin disables commands. For longer builds, set
   `command_seconds = 90` on that table, for example. Only pinned profiles
   accept this option. Choose an integer from 1 to 480. The default is 30.
   Reapprove changed profiles and start a new conversation.
2. Check that the profile advertises `run_command` and `import_files`. Choose
   **Develop** and expand **Limits** to confirm the per-command budget.
   Ask the agent to reproduce a failing test, fix the file with `edit_files`
   and repeat the test. Ask mode never exposes the command tool.
3. In **Review changes**, expand **Offline commands** to compare each
   command with its exit, timeout, output and omissions for this workspace
   revision. The review counts outdated results separately. Choose **View
   last outdated result** to focus the latest one in the conversation.
   **Skipped** means validation or checkout refused the command. If Pi
   requested the wrong revision, the refusal appears on the revision
   that was current when Crab rejected it.
   **Unavailable** indicates a capacity limit. A profile without command
   support shows a separate notice.
4. If Crab reports `command_unknown`, inspect the saved command before
   choosing **Resume from checkpoint**. The command may have run. Crab pauses the session
   and records the missing outcome. Resuming lets Pi make another decision,
   which could include requesting another command.
5. After publication, choose **View pull request checks**. A guest exit
   is advisory and does not satisfy branch checks.

API clients can compare `command_call` and `command_result` by workspace
revision. A null exit means no confirmed exit. A validation refusal before
dispatch appears as a `tool_result` with an omission reason.

With `checkout_space`, the guest skipped the command because the pack
or expanded checkout exceeded its disk budget. Retrying the same tree on
the same runner will not free space. Ask the operator to check the
[runner overlay and expansion limit](../CELLAR.md#agent-command-qualification).

Commands accept one shell line of up to 2,048 bytes. A fresh offline
guest receives the pinned commit and acknowledged edits for each command.
The model cannot change the timeout. Allocation and observation have
60 seconds of additional time, giving the default command a 90-second
window. The session deadline can shorten both. Crab discards the guest
after every command. Stop or delete the session to revoke access and
request cleanup.

### Import generated text

1. Ask the agent to name up to eight distinct repository paths in
   `run_command.outputs`. After a successful exit Crab saves all requested
   files together or refuses the entire capture. The timeline lists captured
   paths. The workspace and its revision stay unchanged.
2. The agent can call `read_workspace` for each destination, then
   `import_files` with the current `revision`, the returned `capture` digest
   and a `files` array of `path` and `expected` version pairs. Use `absent`
   for a new file. The next command or accepted edit invalidates the capture.
3. Check the imported paths in the timeline and review the actual contents
   before publishing. Run tests again at the new revision. Only imported
   files persist in the workspace.

The capture limit is 8 KiB of UTF-8 text in total and 12 KiB encoded.
The ordinary edit rules apply. Existing modes must match and new files
must be non-executable. A missing, linked, unsafe or oversized file gives
`capture_refused`. Insufficient journal space gives `capture_limit`.
The private journal holds the captured bytes until cleanup, including
unselected files. The capture receipt sends paths and a digest to Pi.
Command output and subsequent reads can still disclose content to the model.

### Inspect a running HTML change

Use the [signed browser image](../CELLAR.md#offline-agent-browser-trial)
and set `browser_preview = true` under `[agent_profiles.execution]`. Both
the catalog and the pinned profile must opt in. A new conversation is
required. For the session author, `GET /changes` reports `browser_preview`
on a completed, unapproved Develop session. The [review pane](../../../packages/ui/docs/previews.md#preview-agent-changes)
offers this action for a nonempty set of changes. Scripts run inside the guest.

Choose a changed HTML file or an existing page such as `public/index.html`
for a script or stylesheet change. On open, a saved edit takes precedence.
A deletion blocks the page. An unchanged page must pass the same bounded
text and disclosure checks as `read_workspace` at the retained commit.
Use an ordinary UTF-8 `.html` or `.htm` file within the
[workspace limits](#edit-a-passage), with no hidden
path components. The check neither sends the page to Pi nor adds a tool
call. A rejected path does not spend a view. The UI keeps the path in
memory so the author can correct it.

Use a fresh UUID for `{view}` under
`/api/repos/{owner}/{name}/agents/sessions/{id}/previews/{view}`.
Send the repository UUID and CSRF token as for publication. Each POST
uses the unchanged conversation revision and an action object, for example

```json
{"revision":18,"action":{"type":"open","path":"index.html","workspace_revision":1}}
```

| Action | Required fields | Behavior |
| --- | --- | --- |
| `open` | `path`, `workspace_revision` | Start one offline guest for the selected HTML page at the reviewed revision. At most three views per conversation. |
| `click` | `step`, `x`, `y` | Use the next step from 1 to 12 and zero-based coordinates in the 768 × 480 image. Repeat only the same coordinates for a retry. |
| `close` | None | Disable this view and schedule retirement of its allocation. |

A 202 accepts a control. Poll GET on the same path until `jpeg` holds a
base64 JPEG for the requested `step` (initially zero). With `?after=N`
the server omits unchanged pixels. A null image can also mean pending.
Discard the image on a failed read or at `expires_ms`, whichever comes
first. Reads require the original delegation and current author access.
The URL alone grants no access. A closed view returns 404. Pixels and
clicks stay outside model history, Git and the proposal digest.

## Search across repositories

Open **Search code** from the global header, or **Search organization code**
from an organization's repository list. Search file contents, paths, or definitions on
default branches. Use the same qualifiers, exact directory, and **Match case**
controls as repository search. A continuation binds the full query and the
current readable repository scope selected by its qualifiers.

Results name the repository and link to the exact Git commit, file, and matching line.
The workspace search URL preserves the query and filters across reloads and
can be shared. The recipient searches with their own repository access.

`GET /api/code-search` takes `q`, optional `organization` UUID and
`directory`, `kind=any|content|path|symbol` (default `any`), `case_sensitive`,
and `cursor`. It returns `groups`, `scanned` paths, `skipped` files,
`verified` content candidates checked against Git, and `next`. Groups carry
`id`, `owner`, `name`, `commit`, and matching `files`. Path matches use
the Git tree and have no excerpts.

Each page examines up to four repositories
and returns up to 20 matching files. A Git scan considers up to 32 paths per
repository. An indexed content or symbol search can consider all indexed paths
and checks up to 32 candidates per repository. Follow `next` with the same
parameters, including after an empty page.

A repository in progress keeps
the same commit until its scan finishes.
When a query uses `is:archived`, each page checks current archive settings for
the repositories it visits. A change to those settings while the page runs,
or to the settings of a repository whose scan is being resumed, returns 409
`page_changed`. Start over to refresh the results.

An indexed Boolean or regex query examines at most 4,096 path rows per
repository per page. Follow the continuation even after a page with no
matches.
For literals and regular expressions, Crab checks trigrams required by every
possible match.

It derives the required byte runs from the parsed expression,
including alternation, repetition, inline flags, and Unicode case folding.
Expressions without required trigrams stay eligible for exact Git verification.
An unreadable file has unknown content, so a negated content term cannot treat
it as an absence.

The server builds a default-branch index in the background and keeps one
current published artifact per repository in object storage. It contains paths
and separate trigram filters for file text and supported definition names.
Index construction follows the verified tree and checks each blob's size
before reconstructing its contents. Eligible objects reuse the packed bytes
from the size check.

Search uses the same bounded read to verify candidates.
The indexer parses each page in parallel under the shared Git CPU limit
and assembles the filters in Git path order.
Larger files get larger text filters to reduce false positives. An
index answers only for its exact Git tree.

Crab verifies returned paths, text,
and definition locations against Git. During a cold build it makes filters
once per Git blob and parsing language, even when the file appears at several
paths. It also reuses filters from the previous tree for incremental builds.
Short literals and other terms that the
filter cannot rule out remain candidates.

The page reports `indexed_repositories`,
`scanning_repositories`, and `limited_repositories`. Crab scans Git while a
matching index is unavailable or exceeds the artifact or memory limit.
The server rebuilds the new index format in its own storage slot, so replicas
running the earlier format can continue using their existing derived index.

Search considers current readable repositories and checks them again before
returning excerpts or a cursor. A continuation binds the account, filters,
and readable repository set. A grant or address change in that scope returns
HTTP 409, and **Start over** opens a new search.

The opt-in search corpus test uses pinned snapshots of Next.js, Neovim,
ripgrep, TanStack Query, and Zod. It publishes their trees with stock Git,
checks search before and during index builds, and runs four concurrent
path, literal, regex, and Boolean content-and-symbol searches after the indexes
are ready.

It exhausts result pages, opens a commit-pinned result in Chromium,
and checks continuation invalidation after grant removal. With
`agent-browser` and the built UI available, set
`CRAB_SEARCH_CORPUS_DIR` to the directory containing the source repositories
and `CARGO_TARGET_DIR` to the per-checkout build directory. Provide
`CRAB_HTTP_CELL_TEST_BUCKET`, `CRAB_HTTP_CELL_TEST_ENDPOINT`,
`CRAB_HTTP_CELL_TEST_PREFIX`, and fixture-only AWS credentials for an isolated
RustFS bucket on loopback.

Run the test with
`cargo test -p crab-server --lib --locked workspace_search_indexes_and_checks_a_real_repository_corpus -- --ignored --nocapture`.
The test reports index build time, p50 and p95 page latency, observed backend
read operations, and Git content verifications. The fixture pauses unrelated
browse indexing while it measures search.

An earlier local RustFS run examined
38,135 path rows across three repositories. A selective literal went from
1,235 content verifications over 38 pages to 110 over four pages.
Its regex equivalent verified 110 files,
the Boolean content-and-symbol query verified five, and the path-only query
read zero file bodies.

The five-repository run covered 42,479 paths. The first scoped search while
the index was absent took 78 and 405 ms across two pages. The largest index
built in 152 seconds after publication. Search and construction together
accounted for 57,511 observed backend reads during the build phase.

Once the indexes were ready, four concurrent query streams completed 81 pages without
an HTTP error and used 1,325 observed backend reads. Per-mode p95 page
latency was 87 ms for path, 168 ms for literal, 101 ms for regex, and 116 ms
for Boolean content and symbols. These are measurements from one unoptimized
server on arm64 macOS with loopback RustFS.

Repeating the same workload with the bounded blob read reduced observed
backend reads during search and index construction from 57,511 to 51,489.
The largest build took 153 seconds. Warm search used 1,259 backend reads
across 81 successful pages. Per-mode p95 page latency was 75 ms for path,
110 ms for literal, 60 ms for regex, and 88 ms for Boolean content and symbols.

Sampling the largest build showed time in tree-sitter and trigram generation
on a single parser worker. Using four partitions under the shared CPU budget
reduced the Next.js index build from 154 to 127 seconds and the Neovim
build from 12.8 to 8.3 seconds on the same local corpus. The concurrent
searches during construction completed eight pages at 56 ms p95.

## Create a repository in the browser

Choose **New repository** to open the `/-/repositories/new` page (also available
at `/-/new`), or **Import from Git** to open the standalone
`/-/repositories/import` page (also available at `/-/import`). Pick the owner,
either your personal account or an organization that allows you to create
repositories. The page provisions an empty Git repository with `main` as its
default branch.

Your profile username names your personal namespace, so a
repository is addressed as `username/repository`. Without a username, Crab uses
the `user-<id>` namespace derived from your verified issuer and subject; set a
username in **Settings → Profile** to use it for new repositories. Personal
forks and transfers to your account use the same namespace.

The catalog binds
each personal repository to the verified account, not to the username. A
repository keeps its address when you rename your username. The former
username stays reserved for your account while it still holds your
repositories, and one owner address never mixes repositories of different
accounts.

Usernames cannot match a server route such as `api` or `git`, an
organization or account-derived namespace, or `local`. The local operator uses
the `local` namespace. User sessions can import into their own personal
namespace.

`GET /api/repos/creation` returns `{owner, default_branch}`.
`POST /api/repos/creation` accepts `{request_id, name, description}` and
returns the cataloged `{id, owner, name}`. It requires a browser session and
CSRF protection. The creator receives repository Admin access. Conflicting
names are checked case-insensitively.

The catalog reserves the name before Git
and Cell initialization and exposes it after Cell readiness. Retry an
interrupted request with its original UUID and fields to reuse the reservation
and repository UUID. The form retains those fields and the UUID in session
storage until the request is confirmed.

Organization owners and members allowed by repository policy can choose
**Repositories → New repository** on the organization page or select the
organization in the home catalog's owner picker. The organization owns the
new private repository, and its
URL uses `org-<organization UUID without hyphens>` as the stable namespace.
Renaming the organization leaves repository URLs and IDs stable.

Current organization owners inherit repository Admin access. This grant is
resolved from the current organization role for browser and Git requests,
including requests made with an existing Git token. Git tokens retain their
original repository and read/write limits.

Ordinary organization members can
receive baseline access from organization policy. Outside collaborators
require repository-specific grants. Removing an owner
removes their inherited access. Separately assigned repository grants follow
their own lifecycle.

`GET /api/organizations/{organization}/repositories/creation` returns the
destination when current policy allows creation. `POST` accepts the same body
as personal creation. The Organization Cell checks the current role and policy
before recording or replaying the submission. A member who creates a repository
receives its direct Admin grant.

Current organization owners inherit Admin.
A retry uses the same account, submission ID, and fields. Organization imports
require a current owner.
`GET /api/repos?organization={organization}` lists only repositories the
caller can access. Managed namespaces accept new repositories through the
organization creation path.

Organization owners can read and update `/api/organizations/{id}/repository-policy`
and configure it in **Settings → Member privileges**. Updates carry the saved
`version`, `member_creation`, `member_transfer`, `member_deletion`, `private_forks`,
`external_forks`, `baseline`
(`null`, `read`, `write`, or `admin`), `default_branch` (a short Git branch name),
and `s3_access` ([S3 access](s3.md#turn-s3-access-off) to the organization's
repositories, on by default).

By default only owners can create, transfer, or delete repositories, and
members have no base access. Owners review changes to base repository permissions
before saving them in the browser. Current organization members receive those
permissions in existing and new repositories.

Attached private forks and forks
detached within the same organization retain the base permission captured when
they were published. Outside collaborators keep their repository grants. The
highest applicable organization, repository, and group role applies subject to
credential limits. The People repository
access inspector shows the baseline separately.

New organization repositories start with the branch name configured in Member
privileges, initially `main`. Once repository creation is authorized, retries
use the branch name captured for that request. Git imports use the source
repository's default branch.

Upgrade serving replicas together before starting organization-owned
creation. Existing catalog entries keep their previous ownership and grants.

## Repository visibility

The **New repository** dialog shows the visibility choices for its selected
owner. Organization owners can create public or private repositories. When
members can create repositories, **Settings → Member privileges** limits
their choices to private only, public only, or both. **Import from Git** also
offers private or public for organization and managed personal destinations.

The creation options endpoint returns `visibilities`. Send `visibility` in
the creation request. Omitting it selects private, subject to current policy.
`member_creation_visibility` in the organization policy accepts `private`,
`public`, or `any`. Organization creation checks policy under the same
lease used for policy changes and binds the choice to the exact reservation.

The catalog makes a new public repository visible when its Git and Cell setup
are ready. A creation retry retains the original visibility choice and never
overwrites a subsequent visibility change.

In **Settings → General → Danger Zone**, an organization owner can make an
existing repository public or private. Organization owners can let repository
admins change visibility in **Member privileges**. Administrators can change
visibility in a managed personal repository.

Public repositories appear in **Public repositories** at `/-/public` and
support signed-out code browsing, source archives, and HTTP Git clone and
fetch. Visitors can also browse published issues, pull requests,
conversations, attachments, and
available same-repository pull request comparisons.

Repository access is still
required for writes, draft reviews, settings, checks, and Git LFS transport.
Large files linked from published code can be downloaded through the browser.
Changing back to private removes public access on subsequent requests. Copies
already downloaded remain available to their recipients.

Publishing a repository detaches its existing private forks in the same
catalog update. A fork in the same organization keeps its repository grants
and captured base permission. A fork in another organization keeps its
destination owner and loses inherited upstream grants.

A detached personal
fork belongs to its individual owner. All detached forks stay private.
Pending fork jobs must settle before the repository can become public.
Making a public upstream private separates its existing public forks.

The oldest ready fork becomes the upstream of their public network. The same
promotion happens when an organization deletes the public upstream. The
surviving repositories keep their UUIDs, addresses, and access.
Unpublished public fork reservations are released when the upstream leaves
the public network.

`GET /api/repositories/{id}/visibility` returns the current setting and
eligibility. Send `version`, `value` (`public` or `private`), and the exact
`owner/name` as `confirmation` to `PUT` on the same route. Update
`member_visibility` in the organization repository policy to delegate the
change to repository admins. Upgrade serving replicas together before using
visibility changes.

## Find a repository

The home page's **All accessible** view searches every repository you can read.
Choose **Personal** to search your own namespace, or open an organization's
**Repositories** tab to search that organization's repositories.

Search treats words case-insensitively and matches the name,
qualified owner/name, or description. Exact names and name prefixes appear
before description matches. The organization tab keeps the search scoped to
that organization. Search terms and the current page are in the URL.

`GET /api/repos?limit=32` returns `{repositories, next}`. Each result has
`id`, `owner`, `name`, `description`, and `archived`. A result includes
`can_admin: true` when the caller has current repository Admin access. Provide
optional `q` (up to 200 characters) and `organization` (UUID).

Pages accept a
`limit` from 1 to 50 and return `next: null` on the last page. Send the
returned continuation as `after` with the same search and organization.
Crab binds it to the signed-in account and rechecks current repository
access. If a continuation has gone stale, start from the first page.

Exact `owner` plus `name` lookups return the repository detail needed by
repository pages and settings. Search and exact lookup options are mutually
exclusive.

`GET /api/repos/personal` searches the current account's personal
repositories. `GET /api/actors/{actor}/repositories` searches a public
profile's personal repositories. The viewer needs read access to each returned
repository in either view. Both views follow the catalog's account binding, so
repositories under a former username are still included.

`GET /api/organizations/{id}/teams/{team}/repositories` requires visibility
of the team and returns readable repositories with a grant for that team. The
response includes `team_access` per row, including source grants inherited by
forks. `can_manage_team_access` appears on directly managed rows for current
organization owners.

Use the existing repository Team access settings to edit
grants. The scoped endpoints share `q`, `after`, and `limit` and bind their
continuations to the viewer, search, and repository scope.

## Rename a repository

Repository administrators can change the name in **Settings → General**.
Crab keeps the repository UUID, storage placement, Git refs, collaboration
records, and access grants. Existing links and smart HTTP Git remotes
continue to resolve to the current name while their old address is available.

Crab checks current access before redirecting. Claiming a former name for a
different repository replaces its redirect. Git tokens retain their original
repository UUID and permission ceiling after a rename.

`GET /api/repositories/{repository}/name` returns the canonical `id`, `owner`,
`name`, and version to a repository administrator. To rename it, send `name`,
the captured `version`, and a UUID `request_id` with `PUT` on the same path.
Use the same input and request ID to recover a lost response. The current
name version prevents a stale submission from overwriting a newer rename.

Archived repositories must be unarchived before renaming.
If an active organization name rule protects the current name, renaming
returns HTTP 403 with `repository_name_protected` unless the administrator
has an Always bypass for every matching protection. A lost successful response
can still be recovered if the new name becomes protected.

Upgrade serving replicas together before the first rename or transfer. The
shared catalog stores the revision and former owner/name pairs.
Clients that use an old remote can update it with `git remote set-url origin`
and the current URL.

## Edit a repository description

Open **Settings → General → Edit description** with Maintain or Admin access.
The description is one line of up to 350 characters and can be cleared. The
repository page and catalog use the published description.

`GET /api/repositories/{repository}/description` returns `{description,version}`.
Send a new description with that version to `PUT` on the same route. An
outdated version returns HTTP 409 when the submitted text differs from the
current description. Retry the same text to recover a lost response while it
is still current.

An archived repository requires unarchiving before editing.
If another change advances the catalog during a description, topics, or
attributes edit, Crab makes a bounded retry with fresh grants and archive
state. The submitted field version still determines whether the edit conflicts.

## Classify a repository with topics

Open **Settings → General → Edit topics** with Maintain or Admin access.
Add up to 20 topics of 1–50 ASCII letters, digits, or hyphens each. Crab saves
lowercase names in alphabetical order and removes duplicates. Topic links on
repository pages and catalog results open a filtered repository list. Topics
are visible to people who can read the repository.

`GET /api/repositories/{repository}/topics` returns `{names,version}`.
`PUT` takes the complete topic list with its captured version. An outdated
version returns HTTP 409 for a different list. Retry the same list to recover
a lost response while it is still current. Archived repositories must be
unarchived for edits. Upgrade serving peers together before editing topics.

The home and organization catalogs accept `topic:release-engineering`,
`-topic:legacy`, and topic counts such as `topics:0`, `topics:>2`, or
`topics:1..3`. Combine them with text and other repository filters.
Continuations bind the query and the matching readable catalog scope.

## Transfer repository ownership

In **Settings → General**, a repository administrator can create an offer for a
personal account by profile handle. For an organization, choose an eligible one
by name or enter its link or ID. The requester must have creation permission
in the destination. A transfer that changes the repository name requires an
owner of the destination organization to make the request.

Confirm the current
repository name before creating the offer. Share the private offer link with
the recipient. The named account or a current owner
of the destination organization sees eligible offers in **Notifications →
Repository transfers** and must sign in and accept within 24 hours. The bell
also signals a pending offer.

A current source administrator can cancel a
pending offer. The recipient can
also decline it. Organization owners can allow current members with direct,
team, or group Admin access to transfer organization repositories. Crab checks
source and destination permissions when the offer is created and again at
acceptance.

Tightening either policy blocks outstanding offers from members
who lose permission. Archived repositories and repositories in a private fork
network are ineligible for transfer.
If the offer changes a protected repository name, acceptance also checks
the source requester's current ruleset bypass grants.

Acceptance retains the repository UUID, storage placement, Git history,
collaboration records, and direct collaborators. Former organization team and
SSO group grants are removed. The destination organization uses its current
access policies, or the destination personal account gains administrator
access. A personal destination is the recipient's username named in the offer.

If the recipient changes that username first, acceptance fails and the
requester creates a new offer. Existing URLs redirect after checking current
access until the former address is reclaimed. Issue a fresh Git token for the destination owner after
acceptance. That token can follow the authorized redirect from the old remote.

`GET /api/repositories/{repository}/transfer` returns the current name version,
`can_transfer`, and offer to a repository administrator. Organization offers
show the confirmed destination's name.
A `POST` to that route submits `version`,
`request_id`, destination `name`, and `recipient` (`{kind:"account",handle}` or
`{kind:"organization",id}`). `GET /api/repository-transfers/{id}` reads the
private offer. `PUT` on that path takes `decision` (`accept`, `decline`, or
`cancel`).

`GET /api/repository-transfers/incoming` returns up to 20
recipient-authorized pending offers and a `next` cursor to pass as `before`.
Resolved, expired, and superseded offers leave the incoming list. The bell
reports `pending_transfers: true` when there is a pending offer and no unread
discussion notification is taking priority.

The browser endpoints use the session and the usual CSRF protection.
Retry a lost response with the same request ID or decision. A changed source
address, a competing catalog update, or a claimed destination blocks acceptance.

## Delete and restore an organization repository

In **Settings → General → Danger Zone**, type the full repository name to
confirm deletion. Organization policy controls whether members with
repository Admin access can delete a repository. Deleting a repository also
removes its private forks from the active catalog. Deleting a fork leaves the
upstream repository available.

Organization owners can restore an eligible repository and its private forks
for 90 days under **Settings → Deleted repositories**. Restoration keeps the
repository UUID, refs, and collaboration history. Team grants need to be
assigned again. Deletion also [stops Actions work](checks.md#runs-of-a-deleted-repository),
and Actions needs a new executor approval after a restore.

The original repository and fork names must be available.
An individually deleted fork cannot be restored on its own. The catalog
retains a storage reservation after expiry. This workflow does not purge data
from the configured object store.

`GET /api/repositories/{repository}/deletion` returns eligibility, the name
version, the catalog revision and counts of private and public forks. A
browser sends `request_id`, `version` and `confirmation` to `DELETE` on the
same path. The [CLI deletion operation](github-api.md#repository-administration)
also requires a matching `catalog_version` and explicit consent to remove
private forks. Public forks become independent repositories.

Organization owners can list
recent deletions at `GET /api/organizations/{organization}/deleted-repositories`
and restore at `PUT /api/organizations/{organization}/deleted-repositories/{repository}`
with `deletion_id`. Pass the returned `next` as `before` to page through
recent deletions. Reuse the same request ID after a lost deletion response.

## Git imports

The catalog page exposes **Import from Git** for an authenticated browser
session. The workflow accepts a public or private repository from an
allowlisted Git host and creates a new Crab repository with the source's
branches (`refs/heads/*`), tags (`refs/tags/*`), and default branch. Other
namespaces, such as provider pull-request refs (`refs/pull/*`) and notes, are
not imported, and history reachable only from them is never fetched.

Git LFS payloads named by imported pointer files are copied from the source's LFS batch
API and verified by SHA-256 and size before any ref becomes visible.
Crab checks up to 16 distinct LFS object IDs concurrently for existing payloads
and downloads up to four missing payloads at a time.

External imports inspect committed Git filter intent across the complete imported
history. Ordinary pointer-shaped reports retain their exact Git bytes and an
authenticated literal-object catalog entry. A real managed Crab pointer still
requires verified backing content; an external Git host cannot supply that
closure. Native forks copy and verify the captured Crab dependencies instead.

An import never clones to local disk. Crab fetches one pack over Git protocol v2
smart HTTP and streams it into a staging object under
`.crab/http-server/v1/git-imports/staging/` while it verifies every pack frame.
A pack smaller than the 16 MiB multipart part size is staged in one write.

For packs up to 256 MiB, the worker reuses the upload buffers for verification
and publication. It can verify these bytes while acquiring publication leases.
Larger packs stream from staging. Both paths apply the same object rules as a
push and publish the pack with its deltas intact.

A resumed new-format job
verifies its saved snapshot once before contacting the source and reuses a
complete staged pack without rediscovering refs. The same 256 MiB limit applies
when retaining bytes from the recovery scan. A published import deletes the
staging pack.

The immutable snapshot contains the
complete selected branch/tag map, default branch and peeled tag targets; its
hash/length descriptor is pinned by the leased job CAS before destination
reservation or staging. It is limited to 100,000 refs and 32 MiB encoded bytes;
heartbeats and status retain the existing 144 KiB job-document bound and never
load the full map.

If cached bytes are missing, a retry requests the exact saved
OIDs under current source authority. Provider refusal, revoked access, unreachable
old tips or missing Git/LFS/native backing objects retain the original intent
and fail visibly. A saved snapshot does not grant historical source access.
Stock-Git forks rebuild only these saved refs and HEAD in their isolated bare
mirror.

Initial pull mirrors use the same recovery contract; later syncs continue
following the upstream's new refs. An import accepts packs up to
64 GiB with at most 10 million objects of up to 256 MiB each, and holds at most
about 1 GiB of cached delta bases and pack bytes while it reconstructs objects.

### Start an import

Send the browser session CSRF token with `POST /api/imports/git`.
The job runs asynchronously.

```text
Required    source, owner, name
Optional    request_id, description, visibility, token, mirror, include_issues_and_pulls
```

- `visibility` defaults to `private`. Set it to `public` for a public repository.
- `source` accepts an HTTPS clone URL, GitHub `owner/repository` shorthand
  or a GitHub SSH URL fetched over HTTPS. The host must appear in
  `import.allowed_hosts`. Only loopback permits plain HTTP.
- Crab sends the token as a bearer header over HTTPS or to a loopback host.
  A one-time import keeps the token in memory.
- `mirror: true` creates a read-only pull mirror. If you supply a token,
  the server seals it for future syncs. Configure `auth.state_key_file` first.

| Endpoint | Contract |
| --- | --- |
| `POST /api/imports/git` | Start an import. Replaying the exact request UUID returns the existing job. |
| `GET /api/imports/git/{id}` | Reads the caller's job from object storage on any serving replica. States are `queued`, `running`, `succeeded`, `failed`, `interrupted`, and terminal `abandoned`. A typed `recovery` reason can be `legacy_snapshot_unavailable` or `unpublished_proof_unsupported`; it never authorizes replacing the original request. The response includes the saved `visibility`, `mirror` when set, `resumable`, and the destination link after success. |
| `POST /api/imports/git/{id}/resume` | Resumes a failed or interrupted job as the original account. Send the session CSRF token and a JSON body of `{}` or `{"token":"…"}` for a private HTTPS source. An active or fully completed job returns its existing status. If only GitHub history needs recovery, resume continues that phase alone. |
| `GET /api/repositories/{repository}/mirror` | Reads a pull mirror's upstream `source`, whether it holds a sealed token (`authenticated`), and its last sync `status`: `checked_at_ms`, `synced_at_ms`, `updated_refs`, and `error`. Requires read access. |
| `POST /api/repositories/{repository}/mirror/sync` | Syncs the mirror now and returns the same shape. Requires write access. A failed sync returns `502` with code `mirror_sync_failed` and its reason, and leaves every ref unchanged. |
| `PUT /api/repositories/{repository}/mirror/credential` | Replaces the mirror's upstream token with `{"token":"…"}`. Requires admin access and `auth.state_key_file`, and returns `204`. |
| `DELETE /api/repositories/{repository}/mirror/credential` | Deletes the sealed token; later syncs read the upstream anonymously. Requires admin access and returns `204`. |
| `DELETE /api/repositories/{repository}/mirror` | Stops mirroring and deletes the mirror's token; the repository accepts pushes again. Requires admin access and returns `204`. |

People with repository creation permission use **Import from Git** in the
organization's **Repositories** tab or from the repository owner picker.
Import visibility follows the organization's repository creation policy. The scoped endpoint
`/api/organizations/{organization}/repositories/imports/git` takes the same
fields except `owner`, which is derived from the organization UUID.

Its `/{id}` and `/{id}/resume` endpoints are available to the current member who
started the job and the current organization owners. An owner can resume the
same job even after the member's creation permission ends. A member who
creates a repository by importing receives Admin access to it, like other
repository creators. Organization owners administer it through membership.

Public imports require a managed personal namespace or an organization
destination. An import request ID fixes visibility alongside the source and
destination. Resuming preserves that choice and accepts a replacement source
token. Public visibility takes effect in the catalog when the verified Git
snapshot and Repository Cell are ready.

Organization imports also accept `properties` keyed by property definition
UUID. Every authorized job viewer can see the saved property values.
Resuming reuses the saved values. Crab applies them before receiving Git refs
so property-targeted rulesets see the destination's values throughout import.

Crab checks organization authority at reservation, during native Git
publication, and at the decision to expose the repository. The final decision
is recorded in the organization Cell for the exact prepared repository and
snapshot, after repository Cell preparation. When authority ends before that
decision, the destination remains private until a current owner resumes it.

A new import pins the complete namespace selected by its source owner. External
native import discovery selects branches and tags; a full Crab fork preserves all
canonical `refs/` names accepted by Git receive, including notes. A default-branch-only
fork selects one branch. Recovery preserves that exact selection without widening
current source access or substituting today's refs.

### GitHub issues and pull requests

For a GitHub.com source, select **Import GitHub issues and pull requests**
or send `include_issues_and_pulls: true` when starting a personal or
organization import. The default is Git only. This choice is bound to the
request ID. Check the destination visibility before copying private history.
The server needs outbound HTTPS to `api.github.com` in addition to the
allowlisted GitHub clone host. A fine-grained token needs read access to
[Issues](https://docs.github.com/en/rest/issues/issues#list-repository-issues)
and [Pull requests](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests)
in addition to Git access.

Crab publishes Git first and releases the Git transfer slot. Open the
repository as soon as the job returns `state: "succeeded"` and `repository`.
The optional `github` object reports a separate `state`, current `stage`, a
failure `message` and counts for `issues`, `pulls`, `labels`, `assignments`,
`comments`, `reviews`, `reviewed_pulls` and `skipped`. Keep the status link to check
progress later. If the worker stops or GitHub refuses a request, Git stays
available. When `resumable` is true, choose **Resume GitHub history** or
use the same resume endpoint with a fresh token if needed. Crab checkpoints
each page and skips saved records on replay, preserving subsequent local edits.
Each batch requires current destination admin access. Making a private
destination public pauses further writes until it is private again.

This is a one-time copy, including for mirrors. Crab imports titles, bodies,
original timestamps, GitHub author names, open and closed states, draft and
merged status, and branch and commit identifiers. It keeps source numbers
when available and advances past numbers already allocated in Crab.
Crab never fetches extra Git refs for this step. A GitHub merge has no local
merge receipt. Fork-only and deleted branches can lack a comparison or merge
action. Historical activity sends no notifications or webhooks.

- Crab imports the repository label catalog and links labels to issues and
  pulls. It reuses active labels with the same case-insensitive name, keeping
  local colors and descriptions. Assignments use a stable GitHub user ID and
  a display name snapshot. Matching logins never grant access or claim a Crab account.
- [Conversation comments](https://docs.github.com/en/rest/issues/comments#list-issue-comments-for-a-repository)
  appear under their original issue or pull request, even if Crab allocated
  it a different number. [Inline comments](https://docs.github.com/en/rest/pulls/comments#list-review-comments-in-a-repository)
  appear as PR comments with the file and available line number. They do not
  create live threads, suggestions or merge blockers.
- [Submitted reviews](https://docs.github.com/en/rest/pulls/reviews#list-reviews-for-a-pull-request)
  retain the author, submission time, commit and decision. These records do
  not authorize or block merges, or fulfill review requests. Dismissed reviews
  appear as commented reviews marked dismissed. Pending drafts, milestones
  and binary attachments stay on GitHub.
- The skipped count includes unsupported labels, labels over the repository
  limit of 500, missing or excess label links (20 per item), excess assignments
  (10 per item), contributions without an imported parent and contributions
  that exceed Crab's 64 KiB limit. Skipped records are not retried on replay.

The worker reads up to 100 rows or 32 MiB per GitHub request. It lists labels,
issues (including pull stubs), pulls, conversation comments and inline comments
across the repository. Reviews run last and require at least one GET per pull.
An exact multiple of 100 rows takes an extra GET for the empty final page.
With fewer than 100 labels, fewer than 100 comments of each kind and fewer
than 100 reviews per pull, 80 issues plus 20 pulls take 26 GETs. Under the same
assumptions, 8,000 issues plus 2,000 pulls take 2,125 GETs. Use a token for
large imports and resume after the GitHub rate limit resets if needed.

Each batch of up to eight records uses one bounded job GET, current access
checks and one Repository Cell command. Crab reads up to 50 imported pull
numbers per Cell query. It saves progress per list page, per full review page,
every 25 completed pulls and on failure or completion. A worker heartbeat
costs one job PUT every 15 seconds. Status polling uses one job GET and a
catalog read every five seconds while the import screen is open. There is no
ongoing GitHub polling after completion.

### Legacy imports and offline unpublished retirement

Older durable jobs stored only a default branch and ref digest. They cannot
reconstruct the original ref namespace from a pack or today's advertisement,
even if a guessed map has a matching digest. Such jobs do not execute Git,
re-pin a new snapshot, or reserve replacement bytes.

A matching already-ready
catalog record can reconcile its historical success read-only once the job is
terminal or its worker lease expires. Live queued/running jobs retain their
progress while the worker installs the local serving runtime; normal terminal
success follows that installation.

Committed-outcome recovery does not promise
instant serving readiness on every replica, whose catalog refresh is independent.
A pending already-committed destination is retained for separate reviewed completion;
it is never eligible for unpublished retirement.

Pending legacy status may include `legacy_publication`: `matched_snapshot`,
`different_snapshot`, or `no_visible_refs`. These observations use canonical
root, physical ref-head and activation records. Each root read retains its
existing 8 MiB bound. Physical heads and referenced activation records share a
cumulative 16 MiB body budget and at most 100,000 heads; their capture and final
root revalidation have a 10-second deadline.

They do not read checkpoint caches or immutable Git/native payloads, acquire
reader admission, or repair markers. Failed or unsupported capture never becomes
`no_visible_refs`; that observation alone also proves nothing about retirement.
A matched publication remains pending and nonresumable, and offline inspection
returns `ineligible` with `matched_publication`. Malformed, unstable or over-budget
control yields typed `ref_capture_unsupported` during offline inspection; provider
failures retain their error source.

With **all serving, direct, coordinated and older writers stopped**, the
server binary delivered in the candidate image exposes:

```sh
crab-server --config server.toml repository inspect-import-recovery \
  --input-file inspect.json
crab-server --config server.toml repository abandon-unpublished-import \
  --input-file abandon.json
```

The configured storage root is the only provider selection. Inputs are bounded
at 16 KiB and reject unknown fields; they contain no source tokens, backup URL,
ref map or submitted human identity. Inspection input is:

```json
{"target":{"job":{"scope":{"kind":"account","digest":"ACCOUNT_JOB_SCOPE_DIGEST"},"id":"ORIGINAL_JOB_UUID"},"repository":"ORIGINAL_REPOSITORY_UUID","owner":"OWNER","name":"NAME"}}
```

The account digest is the original durable job's scope, derived from its qualified
issuer/subject by the jobs owner. Organization jobs use
`{"kind":"organization","id":"ORGANIZATION_UUID"}`. Select the original
job and catalog UUID from retained storage evidence; a handle is not identity.

Inspection returns `eligible` with observations, `ineligible` with positive
publication/ownership evidence, or `unsupported` when proof is missing or
ambiguous. It performs zero writes, lease acquisition, clock probes, upgrade,
initialization or receipt repair. Observations are not a mutation capability.

Execution input has the same `target`, a fresh nonnil `request_id`, exact
`confirmation: "OWNER/NAME"`, and the inspection's values copied into
`expected_catalog_version`, `expected_job_blake3`, `expected_root_digest`,
`expected_inventory_blake3`, and `expected_writer_epoch`. Execution repeats
inspection, obtains the existing exclusive repository admission, validates its
backend lifetime before and after pure inspection, and compares the complete
writer history and unchanged non-coordination inventory.

Released read-lock ledgers may coexist with an absent GC domain; only the actual owned zero-writer
initialization can transition that absence. Existing incarnations/history must
match. Temporary coordination writes are permitted; retirement's sole product
authority is one catalog CAS, reconciled by exact operation/input after a lost
reply. SIGINT/SIGTERM requests cancellation and drains owned cleanup.

Eligibility requires the exact unmodified pristine origin, matching job/scope/
UUID/prefix/HEAD, no active import, and two bounded complete inventories with
stable provider identities. It rejects any ref head across every epoch,
transaction/marker, checkpoint/history/catalog/plan, unknown control, unreleased
coordination or unsupported ancestry.

Missing roots, LFS receipts, and an unborn
format upgrade with only a predecessor digest are unsupported. An empty current
ref map or expired heartbeat alone proves nothing. Do not upgrade a legacy
pending root before this inspection; this slice accepts no backup manifest as
an absence oracle.

A successful retirement removes only the pending catalog reservation and stores
its original record plus typed `offline_operator` event in `retired_imports`.
Its UUID and physical prefix remain permanently reserved and non-restorable.
Original job bytes, staging, root/ref epoch and payloads remain unchanged.

Tombstones count toward the catalog's 10,000-record/8 MiB bound and have no
automatic expiry or cleanup. Status/replay/resume/claim consult the catalog
terminal authority even if the retained job still says failed/running. Delayed
compliant publishers recheck after writer admission; this is an offline
procedure, not online cancellation or support for mixed old executables.

The browser retains the original nonsecret intent for export and links to its
status through reload/access loss. Only an authoritative `abandoned` outcome
permits an explicit reviewed fresh import.

The fresh submission uses a distinct
request UUID, repository UUID and physical prefix, even when the same owner/name
is chosen. Source credentials must be re-entered. No timeout, denial or missing
status automatically changes the original request identity.

### Read-only pull mirrors

An import with `mirror: true` keeps following its upstream. Every 15 minutes,
and on request, a sync lists the upstream's branches and tags, fetches only the
objects the mirror lacks, and moves each changed ref to the upstream's value.

New refs are created, rewritten refs are replaced, and refs deleted upstream
are deleted. The default branch follows the upstream `HEAD`. Like the initial
import, a sync uses no local disk. It stages the incremental pack in object
storage and parses each object once as the pack is reread.

It then validates
those objects with the same graph, policy, and exact visibility rules as a
push, against the mirror's visible history, and publishes them in one capsule
after copying new Git LFS payloads. Syncs do not send push webhooks, record
push attribution, or close issues that upstream commit messages name.
Organization rulesets inherited by the repository still apply.

Nothing else moves a mirror's refs. Git pushes are refused before any upload,
and browser branch, file, merge, and default-branch changes return `403`. One
lease per mirror serializes its syncs across replicas, with token changes, and
with **stop mirroring**. Each sync rechecks `import.allowed_hosts`, so removing
a host stops its mirrors.

A private upstream's token is sealed with XChaCha20-Poly1305 under a key
derived from `auth.state_key_file`. The seal is bound to the mirror's repository
UUID and source URL, so it cannot be replayed for another mirror or host. Only
the sealed form is stored, in
`.crab/http-server/v1/git-mirrors/{repository}/credential.json`, next to the
sync status in `status.json`.

Every serving replica needs the same key file.
After the key changes, syncs report that the stored token cannot be read until
an administrator sets it again. Upgrade every serving replica before creating
the first mirror: earlier builds cannot read a catalog that records one.

Status records live under `.crab/http-server/v1/git-imports/` within the configured
root. A worker updates the record every 15 seconds. After 60 seconds without
an update, an unfinished job reports `interrupted`. The browser stores only
the last job UUID for that account in the current tab and resumes status polling
after a reload.

Choose **Resume import** to continue with the same destination
and job ID. If Git publication already committed, Crab can finish without
contacting the source. Otherwise, it lists the source again and requires the
same default branch and ref tips if the original attempt already pinned them.

Supply a fresh source token if the fetch needs one. Jobs from before resumable
import support remain readable and have `resumable: false`. Upgrade serving
replicas together before starting new imports.

Configure additional Git hosts explicitly:

```toml
[import]
allowed_hosts = ["github.com", "gitlab.com", "git.example.internal"]
```

Hosts are exact, lower-case matches. The server fetches HTTPS clone URLs;
GitHub SSH URLs and shorthand map to their HTTPS form, and plain HTTP, with or
without a token, is accepted only for loopback hosts.

SSH URLs for other hosts, file paths,
`git://`, embedded credentials, query strings, and fragments are rejected.
Git fetches do not follow redirects; LFS downloads follow at most five HTTPS
redirects. Keep outbound network policy enabled as a second boundary for
private deployments.

On success, the importing identity is the new repository's administrator for
account-scoped imports in an authenticated deployment. A local-trust deployment
uses the local operator. Crab pins the default branch and ref tips, reserves a
destination, and checks organization rules before publishing every ref in one
capsule.

While the destination is hidden, an empty repository can install
multiple refs and their peeled targets in one conditional root write under
the pinned default branch lease. A conservative 64 KiB ref-map budget bounds
later root reads. Single refs, larger maps, and resumed jobs use
individual ref leases.

The catalog exposes the repository after it
verifies all refs and finishes Cell initialization. Git browse indexes and
attribution are then rebuilt in the background. Each server allows four
concurrent imports. A stalled source fails after two minutes without data. A
job that reserved a name retains that reservation for future resumes. Imports
from external hosts use no local disk.

Forks of Crab repositories still copy
through the runtime image's `git`: they reserve up to 8 GiB from the Cell
local-disk budget while cloning, shrink the reservation to the measured mirror
plus a command margin, and have a 30-minute command deadline. The server needs
outbound access to the configured Git host or proxy.

## Public and private forks

A signed-in reader can fork a public upstream repository into their personal
account or an organization where they can create public repositories. The
destination's repository grants and organization rulesets govern the copy.
Public forks support anonymous browse and clone, and their upstream's
**Forks** page lists them to signed-out readers. A public fork writer can copy
additional branches from the public upstream.

Private forks are disabled by default. An organization owner can enable them
in **Settings → Member privileges**. When the organization allows forks, a
repository admin can disable them for an individual source in
**Settings → General → Forking**. Repositories allow forks whenever their
organization allows them, unless an admin opts out. Changing either setting
governs future forks. Existing forks retain their current access.

When both policies allow forking, a signed-in reader can choose **Fork
repository** in the source's Code view and select **Personal**. Organization
members who can create private repositories can also select an eligible
organization. Enter an
optional description and choose whether to copy only the default branch.

The browser selects **Copy only the default branch** initially. Clearing it copies
all advertised refs. A fork writer can bring in additional branches later on
the fork’s **Branches** page with **Copy from upstream**. Crab copies the
selected history through the native Git service and keeps the source repository
UUID as the fork's lineage.

Before publishing refs, Crab copies and verifies reachable Git LFS payloads. For native
Crab Xet files, it verifies the shared shard and xorb data and writes the
selected file bindings into the fork's own catalog. If content is missing or
corrupt, repair it in the source and resume the fork job.

The ready fork's
Code view links back to the source when you can read it. The repository detail
sets `fork: true` for an attached fork and includes `forked_from` only when the
viewer can read the source. You can clone the fork and push independent
changes with its own repository-scoped Git token.

### Organization-owned forks

Forks owned by the upstream organization inherit current source members, OIDC
groups, and organization team grants. Personal forks are listed under the
account's personal repositories.
They inherit source organization and group access.

The fork owner has at least
Write access while they have a qualifying fork grant. Direct grants to other
individual collaborators apply to the source repository. The upstream
organization's rulesets govern its same-organization and personal forks,
including initial Git publication.

Private forks capture the source repository's effective base
permission when the fork becomes available. The captured permission applies to
current organization members. Forks published before this field existed have
no captured base permission.

Current team and individually applicable grants
continue to be evaluated on each request. Sync, comparison, and pull request
actions that read upstream data also require current read access to the
upstream repository.

Removing a member retires their personal private forks of that organization's
repositories. An accepted **Restore previous access** invitation brings back
eligible forks under the same UUID and address when the source is still private
and in the same ownership incarnation.

**Start fresh** discards eligibility for
those archived forks. Shared organization forks stay available through current
source grants. Making an upstream repository public detaches its existing
personal forks as private repositories owned by their individual accounts.

An organization owner can enable **Allow private forks in other organizations**
in **Settings → Member privileges**. The upstream repository must also permit
private forks, and the creator needs upstream read access and permission to
create private repositories in the destination. The destination administers
the fork and applies its branch and tag rulesets.

Upstream organization owners have
Read access. Other upstream members retain their applicable team and captured
base permissions. Individual upstream grants and OIDC group grants do not
carry over, and the destination's base permission does not grant read access
to an attached fork.

A member who creates an organization fork receives Write
access while they are a destination member and can read the source. The
access inspector shows this grant when it can verify the source access from
durable repository and organization grants. Mentions, assignments, review
requests, and watch notifications use the same creator grant.

### Check creator access

Group-based creator access requires current signed evidence to show notifications in the
inbox or send email. Destination owners retain Admin
access when an individual creator loses upstream access. Publishing the
source detaches the fork as a private repository in its destination and
ends inherited upstream grants.

`POST /api/repos/{owner}/{name}/forks` accepts `{request_id, name, destination,
organization?, description?, default_branch_only?, properties?}` and requires
the source repository ID header and browser CSRF token. Set `default_branch_only`
to `true` to copy the default branch and its history. Omitting it copies all
advertised refs. A retry or resume uses the original description and branch
selection.

`destination` is `personal` or `organization` and defaults to `organization`.
With an organization destination, `organization` may specify the destination
UUID. Omitting it uses the upstream organization. When the upstream policy
allows this choice, the fork form lists organizations where you can create
private repositories.
Personal forks use the caller's `/api/imports/git/{id}` status and resume routes.

Organization forks use the destination organization import routes and require
a current destination owner or the member who started the job. Viewing or
resuming an organization fork job also requires current upstream read access.
Jobs verify the pinned refs, source
access, and policies before making the fork visible.

**View forks** on the upstream repository or a fork opens the upstream
repository's **Forks** page. It lists readable direct forks, newest first, with
search, archive filters, and sorting. `GET /api/repos/{owner}/{name}/forks`
uses repository catalog search parameters `q`, `limit`, and `after` and returns
`{repositories, next}`. The viewer needs current access to both the upstream
repository and each result. Retired forks stay out of the list.

Repository admins can update the source policy with `PUT /api/repositories/{id}/forking`
and `{version, allowed}`. The exact repository lookup returns the current
setting and the organization policy to repository admins. Deploy the updated
server on all replicas before using these policies.

On the fork's **Code** view, select a branch and choose **Sync fork**. Crab
compares it with the upstream branch of the same name. Writers can choose
**Update branch** when it can fast-forward to the previewed upstream commit.

A divergence preserves the fork's commits and can be resolved in Git. The
update uses the fork's branch protections and rulesets, and transfers the new
commits and their required LFS and Xet content.

`GET /api/repos/{owner}/{name}/fork-sync?branch=refs/heads/main` returns the
branch relationship, both commit IDs, and `upstream_repository_id` (the source
UUID). When the branch only exists upstream, it returns `fork_missing` and a
`null` fork tip. `POST` requires `{branch, fork_oid, upstream_oid,
upstream_repository_id, request_id}` for both fast-forward and copy.

### Copy a missing branch

Copying a missing branch uses `fork_oid: null`; every new intent requires its own nonnil
request UUID. Reuse the exact request ID, source and tips to recover a lost reply.
A deliberate later operation uses a fresh UUID, even with identical tips after
a reset; historical recovery never republishes into the reset branch.

The required source UUID fences the original upstream before receipt lookup or
publication. Public-network reparenting cannot redirect a retry to a new upstream
with identical tips.

Publication holds the source and destination policy owners
in stable UUID order and checks current lineage/grants inside those leases,
including when staging overlaps a visibility change. Current access is checked
before receipt recovery; a later denial does not prove an earlier request had
no effect.

The browser checkpoints the original destination/source UUIDs and exact command
in account-scoped session storage before HTTP. The header's **Saved fork
submission** panel supports manual recovery and export after reload or access
loss. Retries never rebuild the command from current tips; no automatic replay
occurs.

Storage failure blocks a new request, and failed acknowledgement cleanup
retains the original checkpoint.
Unreadable records remain exportable until deliberate exact-byte discard; that
action does not undo or disprove an earlier server-side effect.

Choose **Compare with upstream** on the fork's **Code** view to compare any
fork branch with an upstream branch. The file list and diffs show changes
from the common Git ancestor to the fork tip. Changes made only upstream
are excluded. Branch selection does not write refs or copy Git objects.

From the upstream repository, choose **New pull request** and then
**Compare across forks**. Search by owner or repository name and select a
fork you can write to. Your base branch, draft, and previous branch choice
stay in the form when switching between head repositories. The
`GET .../pulls/head-forks?q=...` endpoint serves the searchable choices.

For the comparison API, send `GET /api/repos/{owner}/{name}/changes` with
`rev=refs/heads/{fork-branch}`, `base=refs/heads/{upstream-branch}`,
`merge_base=true`, and `upstream={source-repository-uuid}`. Crab verifies
the UUID against the fork's lineage and applies the current inherited access
rules. The response identifies the ancestor as `base`, the upstream tip as
`base_tip`, and the fork tip as `commit`.

File diff requests can pin `base`
and `commit` in the fork. Both `changes` and `commits` also accept exact
commit IDs in `base` and `rev` for a repeatable comparison.

### Open a pull request upstream

Contributors can open a regular or draft pull request from the comparison
with Write access to the fork and Read access upstream. A recent push to a
personal fork offers **Compare & pull request**. Crab rechecks both grants
and the inspected tips at creation. The request stores the fork UUID, branch
name and both inspected commit IDs.

The upstream owns the conversation, reviews,
CODEOWNERS and merge requirements. Files and commits are read from the fork.
The base and head may have the same branch name. API clients post to the
upstream `pulls` route with `head_repository` set to the fork UUID, and supply
`expected.base_oid` and `expected.head_oid` from the comparison.

For Crab commit statuses and check runs on a fork-only head, use the upstream
endpoint with `?pull={number}`. Crab checks that the commit is the current
head of that pull request. The records use the upstream's check provider and
permission rules. Approved changes can use the upstream's enabled merge
methods, including merge commits, squash, rebase, and fast-forward.

Publication checks both refs under leases and copies the required Git, LFS, and native Xet
content. Squash and rebase transfer only dependencies reachable from their
result, preserving the chosen upstream commit history. Fork pull requests can
also receive [CI pipeline results](checks.md#connect-a-ci-pipeline) for their exact
head through the upstream's configured connection.

## Discover and query datasets

`GET /api/datasets?q=reviews` searches repositories the caller can currently
read by case-insensitive repository address or description. Repositories with a
valid dataset descriptor on their default branch appear in `items`. Each item
contains repository `id`, `owner`, `name`, `description`, the exact `commit`, and counts for
`configurations` and `splits`. Each item and the pinned split listing include
`tags` for supported formats, inferred modality and available README license,
language, task and size categories. Crab uses the resolved layout for
explicit manifests without fetching a separate card.

Repeat `tag` up to 16 times. Values in one group match as alternatives.
Different groups must all match. For example,
`?tag=language:fr&tag=language:en&tag=license:mit` matches MIT datasets
in either language. `facets` lists choices before tag filtering. Each
entry in `counts` uses the other groups' filters. `matches` counts all
matches checked before pagination. With `partial: true`, counts cover
only the checked segment after the cursor or exclude unavailable entries.

The dataset follower indexes metadata for each verified source in memory.
Discovery checks up to 16 cold candidates per request plus indexed entries
in sort order. Each result page holds up to 16 matches. `sort=name`
(default) orders by repository address. `sort=relevance` ranks exact name
or address matches first, followed by name prefixes, name substrings,
address substrings and description matches. `sort=updated` uses repository
metadata time, falling back to creation time, newest first. Ties use the
address. Keep the query and sort unchanged and pass `next` as `after` until it is
null, including through empty pages. `unavailable` counts candidates whose
manifests could not be checked. Refresh the page to retry them. Signed-out
requests see public datasets.

At each immutable commit, Crab first reads a root `crab-datasets.json`. Otherwise
it derives a version-1 descriptor from `README.md` front matter or conventional
split layouts. No file or commit is written. A declared mapping error stops
discovery. The `configs` list accepts `config_name`, optional `default`,
`data_dir` and `data_files`. Files can be paths, a path list for train, or
a list of `split` and `path` pairs.

A path can use repository-relative globs.
Matches are sorted within each declared pattern. Implicit discovery checks
the root, data and split directories. It recognizes train/training,
validation/valid/val/dev and test/testing/eval/evaluation. Discovery is
bounded to 32 directories, 5,000 entries, 64 configurations and 256 patterns.
Use an explicit inventory above 128 Parquet files per split.

Viewer routes share the base `/api/repos/{owner}/{name}/datasets` and require
`rev` to be a full reachable Git commit ID. Use the commit from discovery or
from a repository's revision picker. The same repository read grants apply to
every request. The endpoints use Crab's HTTP API and query parameters.

| Endpoint | Additional query parameters | Result |
| --- | --- | --- |
| `GET /splits` | None | Commit, `definition` (manifest, readme or layout), `imported` indicating a provenance file, optional card path, and splits with `config`, `split`, ordered `files`, and `viewer` indicating indexing support |
| `GET /splits` | `summary_offset` | A comparison page with `commit`, zero-based `offset` and up to 16 `summaries` in split listing order |
| `GET /index` | `config`, `split` | Index readiness, exact commit, indexed row count, `converted_parquet` and, when converted, the file size in `converted_bytes` |
| `GET /profile` | `config`, `split` | Whole-split column summaries for the exact commit |
| `GET /rows` | `config`, `split`, optional `offset` and `length` | Rows in manifest shard order |
| `GET /search` | Same as rows plus `query` and optional `column` | Indexed case-insensitive substring matches of at least three characters in indexed string values |
| `GET /filter` | Same as rows plus `column`, `op`, and `value` or `conditions`, optional `sort` and `descending` | Typed scalar comparisons. Operators are `eq`, `ne`, `lt`, `le`, `gt`, and `ge` |
| `GET /parquet` | `config`, `split` | Download the converted Parquet file, with HTTP byte ranges. Existing Parquet shards keep their repository file URLs |

Each split summary includes `config`, `split`, job `state`, `rows` and
`converted_bytes`. The last three are nullable. Comparisons read only
current repository job records. A null state leaves readiness unknown,
including for older receipts. Use `GET /index` for an individual split.
Advance by the number of summaries returned. An empty page ends the list.

Pass `conditions` as a URL-encoded JSON array of up to eight comparisons
(4,096 bytes decoded), for example
`[{"column":"id","op":"ge","value":3},{"column":"active","op":"eq","value":true}]`.
All comparisons must match. Version-2 filters apply to the indexed integer
field. For SQLite indexes, pass `sort` with a column name and optionally
`descending=true`.

Sorting works with or without predicates. Missing and
non-scalar keys come last. Source ordinals break ties. Sorted offsets count
matching rows in sort order, while `row_idx` remains the source ordinal.
For columnar or version-2 sorting use the SQL workbench.

Otherwise `offset` is a zero-based source row ordinal. Each response contains `commit`,
`config`, `split`, `rows` with `row_idx` and a JSON object in `row`, and
`next_offset`. Use `next_offset` for the next request with the same query
and commit. For SQLite indexes it points to the next matching source row if one exists.

For columnar indexes it points to the next unexamined source row. A null
continuation means the query reached the end. Pass the predicate value as JSON, for example
`value=42`, `value=true`, or `value=%22Caf%C3%A9%22`. Missing columns and type
mismatches match no rows. Null and boolean filters support equality operations.

`length` accepts 1–100 rows and defaults to 100. Viewer queries return up to
4 MiB of row data per page. Rows come from the published index. For SQLite indexes, text search
uses a trigram index and scalar predicates use an ordered index. The server
verifies and caches the immutable index locally when it is first opened.

Address nested object keys with JSON pointers, escaping `~` as `~0` and
`/` as `~1`. Literal top-level keys take precedence. The SQLite index
visits up to eight object levels and 1,024 fields per row. Nested paths
over 256 bytes are skipped. Columnar Parquet projects the containing
column and evaluates the pointer on decoded rows, including list indexes.

`/profile` reads a separate summary published with the index. Newly prepared
SQLite and columnar profiles can include `class_names`, a map from top-level
`ClassLabel` columns to names in ID order. Only dictionaries that agree
across files are shown. Each has at most 1,024 names of up to 256 bytes,
within a shared 32 KiB name budget. Use raw IDs when a mapping is absent.

Each column has observed type counts, separate counts of nulls and absent
fields, numeric minimum and maximum as exact strings, and up to ten
histogram bins. For text
and boolean columns, it also returns the ten most frequent eligible values.

Text values longer than 128 UTF-8 bytes are excluded from the category list.
Profiles cover up to 256 column names of up to 256 UTF-8 bytes and set
`truncated` if any are omitted. Counts cover every row in the split.

### Worker capacity and background exports

The optional top-level server setting `dataset_workers` sets the number of
concurrent preparation, helper, background SQL and export jobs on one
replica. The default is 2. Set 1–4 slots per compute replica. In fleet
mode only, set 0 on HTTP replicas and keep at least one worker replica
running against the same Cells and storage.

Keep dedicated compute replicas
outside public ingress. The executable still serves HTTP. Foreground
requests and repository maintenance use separate admission. Memory, CPU
and storage bandwidth remain shared. The dispatcher offers one job per
tenant at a time on each replica.

* Send `POST /datasets/exports` with `request_id` (UUID), `rev`, `config`,
  `split`, zero-based `offset` and `count` (1–10,000). The entire interval must
  fit a prepared split. The 202 response contains `id`. Retry the same
  request ID and payload on a lost response while the record exists.
* `GET /datasets/exports` returns the caller's recent jobs in `items`, with
  source, range, state, attempt count, dates in epoch milliseconds, byte
  count, BLAKE3, release authorization count and latest authorization.
* `POST /datasets/exports/{id}` downloads verified JSONL in source order.
  Each release is authorized and recorded before returning bytes. Only the
  creating administrator with current access can download or revoke it.
  Workers recheck account suspension and durable admin membership. A
  grant available only through the submitting session’s provider groups
  cannot authorize a background job.
  `DELETE /datasets/exports/{id}` blocks further authorizations immediately.
  The existing CSRF and repository ID headers apply to writes.

One active export and four retained jobs per repository bound stored data
to 64 MiB. Each job gets up to three 180-second leases and a 150-second
execution deadline per attempt. Expiry blocks downloads 24 hours after
submission, even when workers are offline.

A worker deletes the object
after revocation, expiry or failure once active leases end. Physical
deletion depends on running workers and storage availability. The Cell
retains the latest 16 records across actors, evicting removed jobs first.
This operational history counts authorizations, not completed transfers.
It provides neither immutable compliance logs nor legal holds.

The existing 15-second reconciliation loop reads one extra bounded Cell
document per idle repository check. It adds no object-store enumeration.
An export uses prepared page reads (up to 1,000 rows per page), one
conditional PUT of at most 16 MiB, one bounded GET per download and one
DELETE on cleanup.

An ambiguous PUT can add a verification GET per retry.
No artifact HEAD or LIST is needed. The history panel polls every five
seconds only while open with queued or running jobs.

#### Prepare a split

The background worker prepares eligible default-branch splits. Dataset reads
and polling leave preparation state unchanged. To prepare another reachable
commit, a caller with current Write access sends `POST /datasets/jobs` with
`operation: "prepare"`, the full `rev`, `config`, `split`, and a UUID
`request_id`.

The response is HTTP 202 with the job and a `Location` header.
Retry the same command with the same UUID to recover its job. Reusing the UUID
with different content for the same caller and repository returns HTTP 409.

Repository readers can poll `GET /datasets/jobs/{job}` for queued, running,
retrying, ready, failed, or cancelled state and the verified shard count when
available. `GET /index` and the data endpoints return HTTP 202 with
`{"state":"pending","job":...}` and `Retry-After` while work is pending.

The `job` field is null before admission. Failed and cancelled jobs are returned
in that envelope with HTTP 200 and their terminal state. HTTP 429 indicates
queue backpressure.

A repository writer can send `POST /datasets/jobs/{job}/cancel` with a new
`request_id`. The Cell retires the active lease and releases its queue slot.
Use a fresh preparation request ID to retry a failed or cancelled job at the
same commit. The retry keeps the verified checkpoints and issues a higher
attempt fence. Browser mutations use the current CSRF token and repository ID.

The Repository Cell persists preparation before the work begins. Workers use
renewable leases. An expired claim can be picked up after a restart and only
the current claim can publish. Verified Parquet, indexes and summaries stay
in repository object storage. Stop old dataset workers before upgrading. Version-1 splits whose receipts
lack file sizes or SHA-256 digests need preparation again. Budget for a
one-time reread of the sources. New receipts let the Hub list Parquet files
without fetching shard footers.

Each managed organization admits one active dataset preparation across its
repositories and server replicas. Each replica rotates its dispatch order
across organizations and personal namespaces, then through repositories within
each tenant. Discovery runs independently of execution. Queued jobs maintain
their pinned revision and progress while capacity is occupied.

A normal attempt can work for up to five minutes. At a sealed checkpoint, a worker
returns unfinished work to the queue after 1,024 new shards or four fifths
of its work window. Another replica may claim the next turn.

Only a lease
holder that advanced the durable cursor can yield without spending a retry.
Upgrade all replicas before enabling the new worker transition.
After an interrupted attempt, the
Organization Cell allows time for cleanup and returns capacity once the
Repository Cell fences the previous reservation.

The worker indexes native Parquet and converts CSV, TSV, JSON, JSON Lines,
text and Arrow IPC streams to Parquet. Use up to 128 files per version-1
split with one format and compression. For non-Parquet inputs, optional
`.gz`, `.zst` or `.bz2` compression counts against the source budget after
decompression. Delimited columns default to strings. Declared feature casts
apply before indexing and profiling. For `ClassLabel`, the worker resolves
names before numeric IDs and reserves -1 for an unknown label. Unrecognized
names and out-of-range IDs fail preparation. Without declared features,
IPC streams retain their Arrow schema and metadata. Inferred JSON uses
Parquet’s JSON logical type for nested or mixed columns.

The SQLite worker admits up to 384 MiB of source files
per split, 128 MiB of uncompressed Parquet data per row group, and a 512 MiB
index. A converted Parquet file can be up to 384 MiB. A revision publishes its
index, profile, and any conversion together after the artifacts are complete.

### Large Parquet splits

For version 1 manifests, the worker selects columnar preparation when Parquet
sources exceed 16 MiB, 100,000 rows, 1,000,000 cells, or a row group exceeds
128 MiB uncompressed. Each source must be a regular file up to 512 MiB, with
at most 4,096 row groups, 512 MiB per uncompressed group and 2 GiB total
declared uncompressed bytes.

Supported columns are signed 32/64-bit integers,
finite floats, booleans, strings, dates, timestamps and nulls. Keep field names
unique and at most 256 bytes, with at most 128 distinct fields across the split.

The worker stages one verified source at a time, including Git LFS content.
It encodes immutable Snappy Parquet blocks of up to 65,536 rows and 16 MiB
each. Each decoded batch is limited to 64 MiB. A file can have up to 4,096
derived blocks.

The server persists the file index, cumulative offsets and
profile before advancing the checkpoint. A later commit can reuse the same
source blob in this repository. A current lease holder publishes the root
only after every file is checkpointed. All replicas must understand columnar
receipts before enabling preparation. Retry a previously failed split using
**Retry preparation** after upgrading.

A ready response from `GET /index` includes `columnar: true`. The Rows panel
accepts one-based row numbers. API offsets remain zero-based. On a cold cache,
one direct seek within a block reads the split root, one file index and one
block, in addition to repository and access checks.

Filtering can skip blocks
using integer bounds, complete text or boolean dictionaries and a sparse
2,048-bit trigram filter for substring search. Each block has at most
1 KiB of dictionaries and the file has a 1 MiB hint budget.

Saturation, unsupported types or budget exhaustion disable the affected optimization.
Decoding always checks remaining candidates. The hints are in the file
index, so require no extra object lookups. Changed files rebuild their
indexes. Unchanged files reuse the verified artifacts within a repository.

A request examines at most eight file indexes and reads at most 16 blocks
or 32 MiB of compressed block data. Even an empty page can have a non-null
`next_offset`. Follow it until null. The counters
`crab_dataset_blocks_read_total` and `crab_dataset_block_bytes_total` include
cache hits. Measure physical requests separately at the storage provider.

Columnar profiles cover every row. They report type, missing and null counts
and numeric ranges. Histograms are available for integers in 0–511. Top text
and boolean values are omitted. The **Server SQL** control in Rows sends
`GET /datasets/sql` with the pinned `rev`, `config`, `split` and URL-encoded
`query`. The server supports exact summary queries such as

```sql
SELECT count(*) AS rows FROM data
SELECT count(*) AS trips FROM data WHERE payment_type >= 2
SELECT max(payment_type) AS highest FROM data WHERE payment_type <> 0
SELECT payment_type, count(*) AS trips FROM data GROUP BY payment_type ORDER BY payment_type
```

Use an unquoted column name with its original case. The server can answer
`count(*)` directly. Column aggregates (`count`, `min`, `max`, `sum`),
grouped counts and filtered counts require a complete integer histogram in
0–511. An optional `WHERE` compares that same column to one signed integer
using `=`, `!=`, `<>`, `<`, `<=`, `>` or `>=`.

Missing and null values form one
group for unfiltered grouped counts. Comparisons and column aggregates
exclude them. An empty sum, minimum or maximum returns null. Unsupported statements return HTTP 422. The browser SQL workbench
continues to query the original files. Browser Python receives a bounded
sample. The Hugging Face example streams the original split.

#### Local qualification

With the original January 2016 NYC TLC yellow taxi Parquet file available,
set `CRAB_TEST_TAXI_FILE` to its path. Run the focused qualification from
the repository root.

```sh
RUST_MIN_STACK=8388608 cargo nextest run --locked -p crab-server --lib \
  --run-ignored all -E 'test(taxi_month_roundtrips_every_block) | test(columnar_lfs_serves_boundaries)'
```

The January fixture verifies the input digest, all 10,905,067 payment codes,
the column count and nulls. The private HTTP fixture checks cross-file paging,
authorization, search, filtering and server counts with source reads blocked.
Its cold boundary request allows four derived-object reads. Subsequent
queries on those cached blocks must issue zero derived-object reads.

In a local run using the encoder on all 48 original monthly files for
2016–2019, 6,135,700,517 source bytes produced 6,620 blocks totaling
6,843,325,016 bytes. The encoder processed 432,101,963 rows. Retaining both
copies requires 12,979,025,533 bytes plus metadata.

With all distinct new
files, budget one create per block, two per source for the file index and its
reuse record, and one for the root. These figures exclude retries, Cell
operations, storage-provider overhead and network latency.

### Native Lance splits

A version 3 manifest may mix inline files, sharded Parquet declarations and
pinned Lance directories. Commit the manifest and complete table tree together.
For example, this split opens the first mainline version even when later
manifests are present.

```json
{
  "version": 3,
  "configurations": [{
    "name": "default",
    "splits": [{
      "name": "train",
      "format": "lance",
      "path": "survey.lance",
      "table_version": "1"
    }]
  }]
}
```

The path is repository relative. Supply a positive canonical decimal version
string, at most 9223372036854775807. External bases, blobs, branches and
unsupported reader flags fail closed. The reader supports self-contained
tables with deletion files and backfilled columns. The server accepts ordinary
Git files up to 1 MiB each and verified LFS or Crab pointers.

Build the separate decoder from the repository root. Install the resulting
`crab-lance-reader` beside the server binary. Development tests use the
decoder's debug build. macOS uses sandbox-exec. Linux requires seccomp
with thread synchronization. The server image includes the decoder.
The worker initializes Lance in private scratch, applies its resource
limits and verifies file and network denial before reading table bytes.

```sh
cargo build --locked --manifest-path server/lance-reader/Cargo.toml
```

The image probe runs the installed decoder as the deployment user. It
requires a successful Lance session, the Linux seccomp checks and a
matching protocol handshake. From the repository root set `IMAGE` to
the candidate image and test it under its deployment restrictions.

```sh
docker run --rm -i --entrypoint /bin/sh "$IMAGE" -s < scripts/e2e/check_lance_image.sh
```

For a native installation with both binaries in `/usr/local/bin`, run
`sh scripts/e2e/check_lance_image.sh` as the service user.

Expect both binary digests, a nonzero UID and `crab-lance/1`. Keep
isolation enabled if the probe fails. Deploy the server and reader
together. macOS permits directory creation and removal only within
the worker's private scratch. The worker sets a zero file size limit.
Run the [private qualification
suite](../../docs/architecture/crab-datasets-lance.md#qualification-commands)
for actual reads.

At most four workers run at once, three per owner. Queue admission waits
up to two seconds. A worker exchange has a 20-second deadline and a
15-second CPU limit. Look for `dataset_lance_queue` and
`dataset_lance_worker` in `Server-Timing`. Capacity responses identify
the exhausted stage in `crab-dataset-busy`.

1. Choose the pinned split in Data Studio or call `GET /index` with
   `rev`, `config` and `split`. A successful response reports `state=ready`,
   `lance`, live `rows` and one-based column IDs. No preparation job runs.
2. Request `GET /rows` with `columns=1,3&offset=2&length=25`. Row indices
   count live rows starting at zero. A copied row link uses one-based numbering.
   Filter and text-search pages can be empty before the end. Follow
   `next_offset` until null.
3. Select **Profile** for a complete bounded scan or **Server SQL** for a
   read-only query over `data`. Check the live count with
   `SELECT count(*) AS rows FROM data`. Native splits have no converted
   Parquet download, browser SQL or automatic Python import.

A request allows 64 fields, 1,000 fragments, 128 reader messages, 4 MiB per
range, 16 MiB of input and 8 MiB of Arrow IPC. Profiles admit 16,384 live rows.
Budget failures never return a partial profile.

### Exact vector search

Writers can prepare an index from the row inspector under **Find similar**.
Supply a fixed-size float32 vector field, dimension, metric, model identity
and revision. Capture up to eight scalar columns for results and filtering.
The server uses existing embeddings. It never calls a model provider.

The equivalent `POST /jobs` body uses the same mutation headers and retry
identity as ordinary preparation. Replace the example commit, request UUID
and model information with the source's values.

```json
{
  "operation": "prepare_search",
  "request_id": "01956e1a-1b2c-7123-9123-0123456789ab",
  "rev": "0123456789abcdef0123456789abcdef01234567",
  "config": "default",
  "split": "train",
  "search": {
    "field": "vector", "dimension": 768, "metric": "cosine",
    "model": "survey", "revision": "r1", "columns": ["id", "label"]
  }
}
```

1. Poll `GET /jobs/{id}` until ready. Cancelling or failing a different
   specification leaves the last successful binding available.
2. Read `GET /search-index` with the pinned selectors. A null result means
   no published index. The returned `spec` identifies the exact build.
3. Send `POST /retrieve` with the same selectors, `spec`, `k` from 1 to 100
   and `query` set to `{"row_idx": 17}`. This excludes the selected row.
   Alternatively pass `vector`, `model` and `revision` together inside
   `query`. Optional `conditions` use the filter predicate shape and apply
   before ranking. Optional `columns` select stored result fields.
4. Follow a returned `row_idx` at that exact commit. Lower distances sort first
   with source order breaking ties. Metrics are squared Euclidean distance
   (`l2`), cosine distance (`cosine`) and negative inner product (`dot`).
   A stale binding returns 409. Model, dimension or query mismatches return 400.

For [paired retrieval checks](checks.md#compare-pinned-retrieval-results),
`POST /retrieve` also accepts a repository Git read token with HTTP Basic
authentication. Supply the exact commit and prepared specification.
Browser sessions still require the usual mutation headers. The read token
cannot start a preparation job.

Set `"unique_key": "id"` to require a projected column with one distinct,
non-null signed 64-bit integer or nonempty string per row. Use one key
type throughout the split. Validation covers all prepared partitions before
filters and ranking. A successful response includes `unique_key` with
`column`, the repository UUID in `repository` and the validated split's
full row count in `rows`. Invalid keys
return 400. Omit the option for ordinary search. Decode integer keys
losslessly and use them to match documents
across commits. Row positions may change.

For the isolated attachment and append preview, see
[managed Lance snapshots](managed-lance.md). Managed requests use a
browser session and separate grants.

Prepare one native Lance table, inline Parquet files or a compatible
physical conversion. Version 2 sharded schemas declare only scalars.
A native scan resolves deletions before slicing. Each segment holds at most
16,384 rows and 8 MiB packed. The native window is the smaller of that row
limit and 4 MiB divided by (4 × dimension + 64). Native builds admit up to
16,384 windows and 16,777,216 total rows. Inline manifests admit up to 128 Parquet files,
each fitting one segment.
Dimension, metadata, total ordinal and input limits can lower these bounds.
Exact vector search requires at most 16 MiB packed and a flat directory.
Change the model or revision to target a new build.

### Indexed retrieval

A digest-verified root up to 4 MiB binds the spec, live offsets and coarse
representatives. Small routing pages can be inline for up to four sources.
Larger builds store pages separately. Each new segment writes a packed file
and a reuse record, plus a routing page for paged builds. One root completes
the job. Identical sources in the same scope can reuse their pages after
reordering. Reuse requires matching source bytes, settings and scan windows.

Send `nprobes` from 1 to 16 on `POST /retrieve`. The response reports
`mode` as `ivf_flat`, total `indexed_rows`, `lists_read` and scored
`candidates`. For 1–15 probes, budget one cold root GET, at most one
page GET per chosen source and at most one range GET per probed list.
A row seed may need an extra page and list. A small probe budget can miss
hits even with filters. Omit the count or use 16 for exact search.
Unfiltered exact search shares a whole-object GET across lists in each
source. Key validation requires exact search.

Above 1,024 windows or 128,000 window × dimension entries, the builder
checkpoints groups of up to 32 consecutive windows. A version 2 directory
routes by group, then window, then posting. It accepts vector queries with
1–15 probes only. Exact scans, row seeds and text retrieval require a flat
directory. Each level can miss neighbors, so measure recall on held-out
queries before approving a probe count. A 10M-row, 768-dimensional table
uses 7,480 windows and 234 group pages. A cold four-probe query needs at
most 1 root GET, 4 group GETs, 4 window GETs and 4 posting range GETs.
Group and window metadata each have a 16 MiB read budget per query.
Encoded posting bytes and projected JSON also have separate 16 MiB limits.
The coordinator fetches up to three postings concurrently.

The coordinator verifies payloads and applies predicates before top-k.
Multi-list requests can send vector batches to private fleet workers via
mutual TLS. At most four requests run concurrently. The wave has a two-second
deadline. Missing or incomplete scores are computed locally once. The
coordinator resolves ties by original split position. A RAM miss can use
verified disk ranges on the staging volume. Place staging on NVMe to use
local flash. Disk entries are scoped by repository, epoch and placement.
The cache retains up to 32 MiB per tenant, 128 MiB and 1,024 entries per node.
It is disposable. No idle refreshes or background storage reads are required.

### Text and hybrid retrieval

Prepare the text field and filter columns in `search.columns`. For BM25 use
a text query in place of a vector on the same request, for example

```json
{"column":"label","query":"blue shell"}
```

For hybrid search keep the explicit model-bound vector in `query` and put
the text object in top-level `text`. Optionally add `"reranker":"phrase-v1"`
inside the text object. It stably prioritizes case-insensitive literal
substrings within the first 100 candidates. Other revisions fail validation.
Text profiles do not accept release pins, uniqueness checks or probe limits.

- Terms are lowercased alphanumeric runs, 1–16 distinct terms in 512 bytes.
  BM25 uses corpus-wide frequencies with k1 of 1.2 and b of 0.75. Hybrid
  combines filtered vector and BM25 ranks using reciprocal rank fusion
  with constant 60. A lower `distance` is a better pre-rerank score.
- Each selected list reads at most one range per distinct requested bitmap
  column and present term bucket. The budget is 256 such ranges and 16 MiB
  per request. Route pages and selected vector payloads each have a separate
  16 MiB budget. Pure text skips vector payloads for nonmatching lists.
  Text and hybrid inspect the complete routing directory. Hybrid requires
  exact vector coverage. Missing text indexes require a new build.

### Native indexed vector retrieval

Use `POST /datasets/lance/nearest` under the repository API with a browser
session, CSRF token and repository UUID, or Basic authentication with a
repository Git read token. The request body is limited to
128 KiB. Replace the example IDs with full Git commit IDs in this repository.
Omit `base` for a single ranked lookup.

```json
{
  "target": {
    "rev": "1234567890abcdef1234567890abcdef12345678",
    "config": "default", "split": "train"
  },
  "base": "abcdef0123456789abcdef0123456789abcdef01",
  "field": "vector", "key": "id", "vector": [0.25, 1.0], "k": 10
}
```

The [handler](../src/api/datasets/lance/nearest.rs) resolves each snapshot
independently. The [worker](../lance-reader/src/nearest.rs) searches one
existing local IVF_FLAT segment on a fixed-size float32 vector column.
Use 1–4,096 finite components, 1–100 results and a string or integer key.
Use distinct top-level column names without dots, backticks or leading
underscores. Unsupported indexes fail without preparing a new one.

The response identifies the repository UUID, config and split. It includes
`head` and a nullable `base`. Each includes `commit`, live `rows`,
`table_version` and a `ranking` with the Lance metric, key type, covered
and total fragment counts, and ordered `hits`. A hit contains a string
`key` (including exact decimal integers), `distance` and nullable `row_idx`.
Treat distances as Lance values for the returned metric. The ranking includes
`probes` and total `partitions`. The worker selects up to 32 partitions by
estimated payload and requested k. It stops early across a large L2 centroid
gap, applies deletions and searches uncovered fragments. The 16 MiB and
128-message budgets still apply to each side.
Full fragment coverage still yields approximate results.

Comparison scans the live key column in order at both revisions. Each side
must have at most 16,384 rows, matching key types and metrics, and unique
non-null keys. Keys must be nonempty, at most 512 bytes and free of control
characters. Only comparison supplies zero-based live row indices. Single
lookups skip the full key scan and make no uniqueness guarantee.
Native request limits apply per side within one 25-second deadline. A
failure returns no partial comparison. The caller must ensure the same
embedding model and record identity convention across versions.

### Read-only Lance REST catalog

Use the [Lance REST catalog](https://lance.org/format/catalog/rest/) client
from `pylance==11.0.0` and `lance-namespace==0.8.6`. The service root is
`/api/repos/{owner}/{name}/datasets/lance/{repository_uuid}/{commit}`.
Set the namespace client's `header.Authorization` to the same Basic
authorization value used for the private dataset source API. Direct storage
access through the catalog additionally needs account S3 credentials and the
Crab S3 endpoint. Remote queries only need a repository read token.

| Operation under the service root | Support |
| --- | --- |
| `GET /v1/namespace/$/list` | Configurations containing eligible Lance splits |
| `GET /v1/namespace/{config}/table/list` | Split names, paged with `limit` and `page_token` |
| `POST /v1/table/{config}${split}/describe` | Commit-pinned S3 location and catalog-managed version resolution |
| `POST /v1/table/{config}${split}/version/list` | The single declared version |
| `POST /v1/table/{config}${split}/version/describe` | Exact declared version only |
| `POST /v1/table/{config}${split}/query` | Pinned single-vector retrieval as an Arrow IPC file |
| Namespace mutations and other direct data APIs | Unsupported |

Use the dollar delimiter and ASCII letters, digits, dots, hyphens and
underscores in exposed names and path components. The client must honor
managed versioning. Directly opening the S3 location can select a different
manifest. The [private catalog test](../../scripts/e2e/qualify_lance_catalog.py)
exercises both implicit and explicit lookup with the standard client.

For remote queries, set `header.x-crab-search-spec` to the prepared job ID.
Use `QueryTableRequest.from_dict` with `id`, `k` and `vector.single_vector`.
Optional fields include `columns.column_names`, `version`, `vector_column`,
`distance_type`, `offset`, `nprobes` and `bypass_vector_index`. The offset
skips ranked hits before taking k at the same pin. The filter subset
accepts one space-separated scalar comparison such as `id >= 2`. Decode
the reply using `pyarrow.ipc.open_file`. The [private release fixture](../../scripts/e2e/qualify_lance_releases.py)
shows the client and server requests.

### Protected Lance releases

Use `/api/repos/{owner}/{name}/datasets/lance/releases`. GET accepts a
repository read token and returns the active release or null. POST needs
a current repository administrator with browser session, CSRF and repository
identity headers. The first generation is zero before any release exists.

| POST field | Value |
| --- | --- |
| `request_id` | Fresh UUID for the change. Reuse only for an identical retry. |
| `expected_generation` | Generation from GET, or zero for the initial promotion |
| `action` for promotion | `kind` set to `promote` with `commit`, `config`, `split`, `spec` and `run`, the successful retrieval dispatch UUID |
| `action` for staging | `kind` set to `stage`, `tables` with 1–8 sets of promotion fields excluding `kind`, and `basis_points` from 1 to 10,000 |
| `action` for advancement | `kind` set to `advance` with increasing `basis_points`, observed `recall_at_10_bps` and `p99_ms` |
| `action` for rollback | `kind` set to `rollback` with `release`, the UUID of a retained activation |

The repository Cell atomically records history and advances one pointer per
repository scope. Every later promotion must compare to the current commit
and specification on the same split. Only a confirmed, current, successful
PR run with pinned retrieval evidence qualifies. Both prepared indexes
must exist in this scope and contain the reported hit positions.
Rollback rechecks the saved approval and both roots and advances the
generation without rebuilding. Pinned reads repeat those checks before
search and before delivery. A revoked approval blocks serving while the
administrative pointer remains available for repair.
Retain the release ID from each response. Check GET for current state after
a retry. A replay returns its original receipt even after later changes.

For a full bundle, stage at 10,000 basis points. A partial rollout requires
the same set of table names as the stable bundle. The server assigns each
identity to a stable cohort for this rollout. Use GET under the serving
identity to resolve `manifest` and `additional` together. Each transition
has a fresh release UUID. A pin from a different generation fails.

Report measured quality and latency in an administrator advance request.
Recall below 9,500 basis points or p99 above 100 ms automatically restores
the previously approved bundle. The server trusts these operator measurements.
It does not collect them automatically. A rollback targets a saved full bundle.
Open the dataset retrieval panel and select **Check repository release**
for generation, cohort, actor pseudonym, last decision and activation time.
Rollback time measures elapsed time since the preceding activation.

Drain in-flight preparations and upgrade owners and serving replicas together.
The internal activation command carries verified roots, and the Cell read IDs
for managed history and unsettled requests have changed. Stored release records
keep their format. Older servers cannot open grouped directories.

Before publishing, the owner verifies the proposed roots against shared
storage, bypassing local caches. For flat indexes it checks every routing
page and, up to 32 segments and 16 MiB total, every packed file. Grouped
indexes check the root and every group page. Verification caps external
first-level metadata at 128 MiB per member. Large indexes authenticate
deeper pages and payloads as selected. A missing posting can therefore fail
a cold query after activation. The Cell rechecks the generation, approval
and root identities together. Failed preflight leaves the pointer untouched.
Replaying a successful request ID can return the original receipt.

#### Query the active release on a replica

Send a repository read token to `POST /api/repos/{owner}/{name}/datasets/lance/releases/query`.
Browser requests use the usual session, CSRF and repository headers.
For the example index, send this body.

```json
{
  "query": {"vector": [11, 1], "model": "survey", "revision": "r1"},
  "k": 1,
  "columns": ["id"]
}
```

The server chooses the reader's rollout cohort. Omit both `config` and
`split` for the primary member or supply both for one approved bundle member.
Use the approved model, revision, dimension, `k` and `nprobes`. An exact
policy accepts omission or 16. Filters and row seeds are ineligible.
The body limit is 128 KiB. The response includes `repository`, `release`,
`generation`, `commit`, `config`, `split`, `spec`, `search`, `mode`, ranked
`rows` and `peer_lists` (lists scored successfully by remote workers).
Set `expected_release` to the returned UUID for a sequence of reads.
Fleet responses identify the serving process through `crab-dataset-replica`,
a repository-scoped digest that changes when the node generation changes.

Each replica consults the Repository Cell, coordinates ranking from immutable
artifacts and checks access, placement and activation again before returning
the buffered result. The last successful check determines which generation
a read observes. A response already in transit may arrive after a change.
Rollback assigns a new UUID even when the bytes match a prior activation.

| Result | Client action |
| --- | --- |
| 400 for a mismatched model, revision or dimension | Use the approved embedding and query again. |
| 409 for an absent, superseded or ineligible activation | Fetch current state. Refresh the pins and check the query shape. Check the approval if the conflict persists. |
| Storage, worker or authority failure | Retry after recovery. A cached release cannot authorize a read. |

There is no replica polling or readiness quorum. Each verified member adds
one root GET plus one GET per external first-level page, and one GET per
packed file for small flat indexes. The example grouped build above needs
235 GETs before retries for activation. A two-member release pays for both
members. Promotion also pins Git manifests. Warm artifact hits require no
storage reads for those files. `crab-dataset-storage` reports dataset GETs,
HEADs, ranges and bytes, excluding Cell traffic and other repository operations.

#### Check a deployment after promotion or rollback

Save the approved POST response as `receipt.json`. For a staged rollout,
use the release GET response for the same reader identity and confirm its
selected cohort and generation against the approved change. Set `CRAB_READ_TOKEN` to a
read token for the canary repository. Supply trusted direct origins for each
replica, with TLS certificates valid for those names. A shared load balancer
cannot demonstrate that every replica answered. Use a known vector and the
ordered projected rows for this release in `canary.json`.

```json
{
  "query": {"query": {"vector": [11, 1], "model": "survey", "revision": "r1"}, "k": 1, "columns": ["id"]},
  "expected_rows": [{"id": 11}]
}
```

Run from the repository root with Python and `requests`. Replace the
repository name and origins with your own.

```sh
python scripts/e2e/verify_lance_replicas.py team/private receipt.json canary.json \
  https://replica-a.example.org https://replica-b.example.org https://replica-c.example.org
```

1. Before admitting traffic, add `--prewarm` to the command. It pins the
   approved UUID first, checks the unpinned result and requires zero dataset
   reads on replay. Repeat per bundle member and representative vector.
   This warms the selected working set only. Eviction is possible.
2. For a multi-list canary on a non-billing Fleet, add `--min-peer-lists 2`
   to require remote scoring of at least two lists. For the 10M gate,
   supply the approved `nprobes` and add `--min-indexed-rows 10000000`.
   The reported index size must match the approved member's row count.
   Record each origin's storage reads, peer counts and elapsed time.
   The probe rejects repeated or changing replica IDs. Confirm distinct
   host identities through deployment inventory and per-host logs.
   Different URLs alone cannot prove host isolation.
3. On an approved canary deployment with spare capacity, identify the
   repository owner. Use the deployment's drain procedure to hand it off
   (management mTLS POST `/internal/cells/v1/scale-down`, HTTP 202).
   This removes the node from service. Immediately run the command against
   at least two survivors with `--recover-seconds 60 --prewarm`. Confirm
   ownership moved in the Fleet logs. Record elapsed time from the handoff
   separately. The probe clock starts when the command runs.
4. Bring the drained replica back, warm it, then roll back through the normal
   protected release API. Repeat against every origin using the new receipt
   and restored expected rows. Save JSON output for each pass.

Each pass checks identity, ordered rows, cache policy and rejection of the
previous UUID when present. During recovery only connection errors, timeouts
and HTTP 502–504 are retried. A conflicting pin or mismatched response stops
qualification. Keep a failing listener out of rotation and investigate before
advancing. The probe sends no writes and never follows redirects.

#### Use a pinned Git client

For a consistent read, use the returned commit and specification and set
`header.x-crab-release` on QueryTable or `release` on `POST /retrieve`.
If a concurrent change returns 409, reread the manifest and retry with
all pins together. A release identifies the model by declared name and
revision. It does not distribute model weights, change Git branch heads
or replace repository read permissions.

To open the example split above, use a repository read token and a separate
[read-only S3 key](s3.md#create-an-s3-access-key). Set `catalog_url` to
the trusted HTTPS server origin plus the service root with the full Git
commit. Set `s3_endpoint` to the account listener's HTTPS URL.

```python
from base64 import b64encode
from getpass import getpass
import lance
import lance_namespace

authorization = b64encode(("crab:" + getpass("Git token: ")).encode()).decode()
catalog = lance_namespace.connect("rest", {
    "uri": catalog_url, "header.Authorization": "Basic " + authorization,
})
dataset = lance.dataset(
    namespace_client=catalog,
    table_id=["default", "train"],
    storage_options={
        "aws_endpoint": s3_endpoint,
        "aws_region": "us-east-1",
        "aws_virtual_hosted_style_request": "false",
        "aws_access_key_id": getpass("S3 key ID: "),
        "aws_secret_access_key": getpass("S3 secret: "),
    },
)
print(dataset.version, dataset.count_rows())
```

For the example declaration, the printed version must be 1 even if a
newer manifest is present. Compare the row count with Data Studio.

### Publish one LanceDB transaction

Start with a viewer-enabled Lance split in a version 3 declaration. The server needs the matching isolated Lance reader.
[Data Studio](browser.md#review-a-lancedb-update) supports a mixed draft
directly on a writable branch.

Existing local scalar and vector indexes can stay in place. The validator
checks the index metadata against the pinned parent and the replayed
transaction. Existing indexed fragments retain their files. Deleted rows
are masked and new or updated rows are in new fragments. Standard Lance
queries can scan uncovered rows. Index-only queries can omit those rows.
Do not submit index files, remote index bases or legacy segments without
explicit fragment coverage.

#### Preview rows from a browser session

Send `POST /datasets/lance/preview` under the repository API with the
session CSRF token and `X-Crab-Repository-Id`. Use the full parent Git
commit and a full branch ref. This endpoint requires write access.
The request body allows 1–100 changes and at most 4 MiB.

```json
{
  "branch": "refs/heads/survey",
  "parent": {
    "rev": "1234567890abcdef1234567890abcdef12345678",
    "config": "default",
    "split": "train"
  },
  "table_version": "4",
  "changes": [
    { "op": "update", "row_idx": 0, "values": "{\"id\":9007199254740993}" },
    { "op": "delete", "row_idx": 1 },
    { "op": "append", "values": "{\"id\":12}" }
  ]
}
```

`row_idx` counts live rows from zero at the parent, before any changes.
Target each existing row at most once. `values` is a JSON object encoded
as a string so that browsers can preserve large integer tokens. An update
merges fields into the original row. Missing nullable fields on append
become null. Use UTF-8 strings, booleans, signed or unsigned integers,
float32, float64 and lists of supported values. Fixed-size lists must
match their declared lengths. Invalid types, unknown fields and updates
that leave the stored row unchanged fail preview.

The private response contains an ordered `diff` and a `proposal`. Each
diff entry includes the original `row_idx` and `before` for existing
rows, and `after` for written rows. Both images are JSON strings.
Preview builds one Lance version in isolation and leaves Git unchanged.
Data Studio stages large fragments as described below and POSTs the
proposal to `/datasets/lance/commit`. Preserve the same file contents,
target and UUID on every retry. Preview does not reserve
a branch or waive publication checks.

#### Stage an update in Python

The optional [Python coordinator](../../scripts/lance_commit.py)
requires Git, LanceDB 0.38.0, requests, a repository Git **write** token
and a table in regular Git blobs or Git LFS. Fetch its branch into a trusted
local checkout. The helper reads the exact commit, ignores working-tree
changes and verifies the size and SHA-256 of each downloaded LFS object.

Run Python with `scripts` on `PYTHONPATH`. Substitute the API address,
checkout, existing branch, fetched commit and a private recovery path outside
the checkout. This example assumes an integer `id` column.

```python
from getpass import getpass
from pathlib import Path
import subprocess
from lance_commit import stage, publish

api = "https://crab.example/api/repos/team/private"
checkout = Path("private")
branch = "survey"
parent = subprocess.check_output(
    ["git", "-C", checkout, "rev-parse", "origin/" + branch], text=True
).strip()
token = getpass("Repository Git write token: ")
request = Path.home() / "survey-append.json"
stage(api, token, branch, parent, "default", "train",
      lambda table: table.add([{"id": 4}]), request, checkout=checkout)
print(publish(api, token, request))
```

Fetch the branch again. Verify that the printed commit has exactly the
expected parent and that Data Studio shows the new rows at that commit.
Replace the callback with one `table.update` or `table.delete` for other
edits. Use a new recovery path and the refreshed parent for each operation.

**Recovery files contain private table data.** The helper creates the file
exclusively with mode 0600 before POST. Keep it until the outcome is known,
then remove it. For a lost response or uncertain publication, call
`publish(api, token, request)` again with the same file and account.
Do not rerun the edit or change the UUID. Reconciliation needs access to
the original parent. On a confirmed head conflict, fetch and replan.

#### Shared publication contract

| Operation under the repository API | Contract |
| --- | --- |
| `GET /datasets/lance/commit?rev=<full-sha>&config=default&split=train` | Returns `scope` with repository UUID, ownership epoch and placement generation, plus `table` with path and version |
| `POST /datasets/lance/commit` | Send `scope`, `request_id` UUID, `branch` as a full heads ref, `parent` with the three GET parameters, parent `table_version` as a decimal string and `files` mapping table-relative paths to base64 bytes or staged references |
| `201` | Receipt includes `request_id`, `repository_id`, `branch` and `commit`. A verified replay returns the original commit |
| Conflict or rejection | A moved branch, changed scope, conflicting UUID, protected branch or invalid delta cannot publish a replacement |

Submit exactly the new immutable files, including the transaction and
successor manifest. The server updates the declaration. Native reader
budgets apply throughout.

| Limit | Budget |
| --- | --- |
| Submitted files | 2–64 per commit, 6 MiB of JSON |
| Inline bytes | 900 KiB per file, 4 MiB decoded including the declaration |
| Staged data fragments | 1 GiB total per commit, subject to repository upload limits |
| Native preview | Up to 4 MiB of generated files before staging |
| Python helper | Up to 1 GiB of materialized parent files |

Only `data/*.lance` may use a staged reference. Data Studio uploads each
fragment over 900 KiB to `PUT /uploads/lfs?sha256=<digest>&size=<bytes>`
on the same repository with the session CSRF token and repository ID.
Replace the base64 value with `{"sha256":"<64 lowercase hex digits>","size":1234}`.
The Python helper uses the repository Git LFS endpoint. The validator
requires a verified upload and reads bounded ranges from it. Publication
adds the pointer, Git attributes, transaction, manifest and declaration in
one commit. An interrupted upload may leave unreferenced LFS bytes.
Creating tables, building indexes, changing schemas and staging through
account S3 are outside this protocol.

### Load a split with an external client

`GET /datasets/source` accepts `split`, an optional `config` (the first
configuration by default), and an optional `rev` (symbolic HEAD by default).
The first request accepts a ref or a full commit ID.

The response contains
the resolved `commit`, an ordered page of `files`, and a nullable `next`
position. When `next` is present, send its `page` and `offset` with the same
selection and the resolved commit as `rev`.

Append each file entry to the repository's `/datasets/content/` URL. These
commit-pinned URLs support GET, HEAD, and single ranges for Git, Git LFS,
Crab-managed, and converted Parquet. Loading a split awaiting conversion
returns HTTP 409 with `dataset_parquet_pending`.

Use a repository-scoped Git
read token with HTTP Basic authentication for private files and manifests. Data
Studio's Python examples collect these URLs and pass them to Hugging Face's
`datasets.load_dataset`.

### Browse sharded Parquet

A version-2 `crab-datasets.json` declares an ordered inventory and a schema at
the same commit. Each split has `name`, `format: "parquet"`, `schema`, and
`inventory`. The schema and inventory paths select ordinary Git JSON files.
The inventory document has `version: 1` and `pages`, an ordered list of
repository-relative JSON paths.

Each page has `version: 1` and `shards`, an
ordered list of objects with `path` and optional `partition` values keyed by
field ID. The viewer supports up to 16,384 shards. Store large source shards
as native Crab files or Git LFS objects.

Ordinary Git Parquet shards can be
up to 1 MiB. The version-1 limits of 128 files and 512 MiB per columnar
source do not apply to version-2 inventories. Each inventory page holds up to
1,024 paths.

Keep each JSON document under 1 MiB, the total path bytes under
16 MiB and each Parquet footer within 4 MiB. Shards can have up to 4,096
row groups of at most 16,777,216 rows and 512 MiB uncompressed each.

A single column chunk or the columns selected from one group may occupy
at most 128 MiB uncompressed. Select fewer fields for wide groups. The
reader skips to the requested offset within the selected group, then
decodes Arrow batches of up to 8,192 rows, or 32 when reading strings.

Commit these four JSON files alongside the referenced Parquet files. To
prepare only metadata, omit `equality` and `profile` from the schema.

`crab-datasets.json`

```json
{"version":2,"configurations":[{"name":"default","splits":[
  {"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}
]}]}
```

`schema.json`

```json
{"version":1,"equality":1,"fields":[
  {"id":1,"name":"payment_type","source":["payment_type"],"type":"int64","nullable":true}
]}
```

`inventory.json`

```json
{"version":1,"pages":["page-000.json"]}
```

`page-000.json`

```json
{"version":1,"shards":[{"path":"data/part-000.parquet"},{"path":"data/part-001.parquet"}]}
```

The schema has `version: 1` and `fields`. A field has a unique positive `id`,
logical `name`, `type`, `nullable`, and `source`, a one-component array naming
its physical Parquet column. Types are `int64`, `utf8`, `boolean`, and
`float64`. A nullable field absent from a shard is omitted from its row JSON.

An explicit null is returned as JSON null. Signed 32-bit and 64-bit
Parquet integers can use matching logical types or legacy `INT_32` and
`INT_64` converted types. `int64` values are decimal strings,
including integers outside JavaScript's exact numeric range. Set the schema's
optional `equality` to the ID of an `int64` field to enable integer comparison
filters.

The worker verifies row-group bounds for that field by reading its
values. The reader skips pages, shards and row groups outside these bounds.
Partition hints are checked against the schema during preparation. Only
bounds verified from values can exclude rows, so a bad partition hint or
inaccurate min/max in a producer footer cannot silently drop matches.

Sharded splits set `sharded: true` on `/splits` and return declared `columns`
and `equality_field` from the ready `/index` response. `/rows` and `/filter`
accept `columns`, a comma-separated sequence of field IDs. `/filter` accepts
`op` values `eq`, `ne`, `lt`, `le`, `gt` or `ge`, an indexed field's
logical name as `column` and a JSON scalar as `value`.

Signed integers can also use decimal strings. Use `conditions` to combine predicates with
AND. Set `"profile":[2,3]` in the schema to select up to three distinct
additional field IDs for statistics and filtering. Check `columns[].indexed`
for eligibility. Preparation reads those columns at each row group in the
same pass as the equality field.

Shards with impossible integer ranges,
null counts or complete categorical dictionaries are skipped. SQL planning
still uses the designated equality field.
Pass `next_cursor` as `cursor` with the same
revision, projection, and predicate. The token expires after 15 minutes.
Use `offset` for a direct seek. Send only one of `offset` and `cursor`.

#### Check Git LFS storage

Git LFS shards require a canonical storage target and a strong object version
or ETag. Preparation verifies the committed pointer, then reads the header
and footer using a matching SHA-256 receipt. If the receipt is absent, the
worker can hash the source once to establish one. A page never initiates that
full read.

A missing proof or changed object fails a cold read. Reverify the
original LFS object before retrying. Ranges must match the proven version,
size and requested length. The replica cache shares a 32 MiB budget across
derived metadata, columnar blocks and verified LFS ranges. A replica reserves
space for a pending read before starting it.

Concurrent readers of the same
cached artifact or exact LFS byte range share its verified result within one
repository, ownership epoch and storage placement. A failed or cancelled
fetch lets another waiter retry. Each request still checks access, including
on a cache hit. Only the request performing the fetch reports the storage
calls for that fetch.

Native sharded browsing reads projected Parquet column ranges through verified
chunk reads. Each page uses one pinned Git snapshot and checks current grants
before returning rows. A page that reads native payloads shares one retained
catalog and transfer admission across its shards and ranges.

Each replica caches up to eight retained catalogs for up to ten seconds from capture.
Reuse requires the same repository, ownership epoch, storage placement and
origin-revalidated catalog state. Expiry retires the claim after its active
reads drain. Each page keeps its own transfer admission, pinned pointer
binding, cancellation, and access checks.

A preparation attempt can retain
one catalog for its pinned snapshot for up to ten seconds from capture.
Each shard releases its transfer permit when its reads drain. Preparation
uses a separate catalog cache, and verified range caching stays scoped to
pages.

Dataset pages can take up to eight of the twelve bulk read slots.
Native projections use eight deployment
slots independent of Git and ordinary file transfers. Each replica can use
fewer projection slots based on its memory limit and CPU capacity.

After a projection drains, its replica can hand its local permit and
acknowledged deployment lease to one successor at a time. An idle lease stays
reusable for at most 150 ms, and eligibility ends two seconds after acquisition.
The local permit becomes free when the release attempt finishes.

Shutdown starts idle releases immediately. Each successor uses its own cancellation and authorization.
Concurrent pages can wait briefly for capacity before receiving HTTP 429.
The `Server-Timing` response header reports page admission (`dataset_queue`),
revision resolution (`dataset_snapshot`), and page production (`dataset_query`)
in milliseconds.

#### Interpret query timings

Query timings include grant checks, index reads, projection
admission, retained catalog setup, pointer binding, range delivery, decoding,
and Git operation cleanup. A stage that did not run reports zero. The header
excludes transmission of the response body. Concurrent
snapshot opens can share an origin probe that started after they began waiting.

Preparation verifies up to two distinct shards concurrently per server.
One coordinator owns the repository lease and, for managed repositories,
the organization ticket. It seals pages of up to 32 verified shards in
inventory order. Retries resume from those pages. Only the coordinator
can publish the root after every shard has a checkpoint.

On Fleet, a page reuse miss with at least eight pending distinct inputs can
split the inputs into three batches. The coordinator keeps the first
batch and offers the remaining two through the Repository Cell.

Together the offers contain at most 21 paths and 32 KiB of encoded names. The
existing 15-second dispatcher checks for work, so a short job may finish
locally. The coordinator withdraws unclaimed work when its batch finishes.

Each helper takes a local dataset compute permit and can claim only one slot
for the current attempt and page before opening the exact Git commit. Its 20-second deadline
includes claim latency and must fit inside the coordinator lease. No new
organization ticket is issued. A stale completion cannot advance a page.

The helper returns ordered content digests and sizes. The coordinator
verifies each artifact against its own schema, Git object ID and size.
A failed or expired assignment is completed locally using any immutable
records the helper already wrote. A page reuse hit skips delegation.

An accepted assignment adds up to one derived GET per delegated shard
for coordinator verification, plus the helper's Git metadata reads.
At 2,048 unique shards and 64 full pages this adds at most 1,344 derived
GETs on a cold build, excluding retries.

There are no extra idle polls.
An unclaimed offer costs two Cell updates. A successful helper adds
claim and finish commands and the coordinator reads the result with
backoff. Deploy the same server version on all replicas before indexing.

Each multi-shard page has a reuse record keyed by the ordered paths,
Git blob IDs, logical sizes, schema and starting row. The worker checks
the content digest, input commitment, paths and contiguous row offsets
before reusing a page. Changed pages can still reuse individual shards.
Changing a row count also changes subsequent page starting offsets.

#### Bound interactive reads

An interactive page can examine up to 16 groups and 32 MiB of source ranges.
A signed continuation resumes at the first unexamined group when that
budget interrupts a scan. Follow the cursor even after an empty page.
A group that cannot fit on a fresh page returns HTTP 422 with
`dataset_query_budget_exceeded`. Select fewer columns or use smaller groups.

The profile reports the whole split row count. The verification pass
collects ranges, nulls, absent values and bounded integer histograms for
indexed fields. Up to ten categories are shown for boolean and text
columns with at most 16 distinct values of up to 64 encoded bytes each.

The server answers
`SELECT count(*) FROM data` directly. The summary queries above require
a complete histogram for the indexed field in 0–511 when they reference
a column. Row filters accept the full signed 64-bit range.

#### Interactive and full SQL over a version-2 split

Build and deploy only `crab-server`. The same executable runs each isolated
DataFusion child with cleared environment and a private pipe. Replace all
replicas together. Drain existing queries and index preparation before
switching versions.

A new installation can bootstrap directly. No worker
service or build feature is required. The Iceberg catalog endpoint
retains its own authorization rules. The dataset endpoint requires the
current repository read grant, even on cached results.

```sh
cargo build --locked -p crab-server --bin crab-server
RUST_MIN_STACK=8388608 cargo test --locked -p crab-server --lib sql_projects_and_prunes_distributed_lfs_shards -- --ignored --nocapture
RUST_MIN_STACK=8388608 cargo test --locked -p crab-server --lib three_replicas_prepare_and_scan_an_entire_split -- --ignored --nocapture
```

Use the same Server SQL field or `GET /datasets/sql` route. The table
`data` is the selected split at the pinned commit.

The isolated DataFusion
worker accepts read-only projections, arithmetic, CASE, comparisons,
BETWEEN, IN, null tests, grouping, COUNT, MIN, MAX, SUM of a column,
AVG, ordering, LIMIT and an inner self-join. For example, with an
indexed integer field named `key` and a string field named `label`,

```sql
SELECT label, AVG(key) AS mean_key, COUNT(*) AS n
FROM data
WHERE key BETWEEN 10 AND 20 AND label <> 'unknown'
GROUP BY label ORDER BY mean_key DESC LIMIT 10
```

The server reads only the needed columns. It prunes pages, shards and
row groups using verified bounds on the indexed integer field and
necessary comparisons from the optimized plan. Uncertain predicates
remain for DataFusion to evaluate.

The worker rechecks the original
expression. It cannot select a storage path. Integer and decimal results
from the worker use decimal strings to preserve precision. Existing
summary responses keep their numeric representation.

The default interactive request allows 25 seconds, 16 groups, 96 projected
ranges, 32 MiB of compressed source data and 48 metadata objects totaling
at most 24 MiB. Both self-join cursors share those budgets. A single scan
can examine up to 16,777,216 physical rows.

Select **Scan entire split** in Server SQL or append `&scan=full` to
the SQL request to scan beyond those cumulative limits. For example,

```sh
curl -G "$REPO_API/datasets/sql" --data-urlencode "rev=$COMMIT" \
  -d config=default -d split=train -d scan=full \
  --data-urlencode 'query=SELECT label, SUM(key) AS total FROM data GROUP BY label ORDER BY total DESC LIMIT 10'
```

One worker pulls the projected groups at the pinned revision in order.
Grouping, ordering and LIMIT apply across the split. The indexed row
count bounds the scan. Each projected group is limited to 128 MiB of
compressed input and 128 MiB of decoded column data. The wall deadline
is 300 seconds and the Unix worker CPU limit is 240 seconds.

The server reserves 512 MiB of local staging per full scan for DataFusion
spill files. The operator pool remains 128 MiB. Operators that cannot spill
can still exhaust memory. A large synchronous scan can time out. Clients and proxies must
allow enough time for the response. The server rechecks repository
membership during long scans and before releasing the result.

Both modes limit SQL to 2,048 bytes, each self-join input to 100,000
physical rows and output to 10,000 rows and 4 MiB. Server capacity limits concurrent SQL workers to one through four per node.

A LIMIT can end a scan early. A sort or
aggregate may need every candidate group. Exceeding the interactive
read budget returns HTTP 422. Failed requests never return partial
results. Arbitrary functions, mutations, external tables and multiple
statements are unsupported.

A cold single-column full scan of 2,048 LFS files with two groups each
budgets 2,048 source HEADs, 2,048 receipt GETs, 4,096 range GETs and
4,161 derived GETs (root, 64 pages, indexes and footers). Add one range
per additional present projected column per group.

Bytes depend on
compressed column sizes. Pruning and cache hits can reduce those reads.
The scan adds no source writes, LIST, DELETE or persistent result storage.
These estimates exclude Git, Cell, authorization and retries.

The local HTTP fixture runs two server instances in one process with
separate caches, a shared Repository Cell and 12 distinct Git LFS files
of two row groups each. The test drives the second dispatcher while the
first is active.

The helper took four files and the coordinator finished
the unclaimed batch. Index preparation issued 12
source HEADs, 48 range GETs and zero full source GETs. The resulting
page crossed the coordinator/helper boundary in the original order.

| Cold SQL request on the fixture | Source HEAD | Source range GET |
| --- | ---: | ---: |
| Grouped average with `key < 16` | 8 | 16 |
| Grouped average and sum with `key IN (2, 21)` | 2 | 2 |
| `BETWEEN 21 AND 22` with a residual string predicate | 2 | 2 |
| Filter outside the indexed range | 0 | 0 |
| Project one string with `LIMIT 1` | 1 | 1 |
| Summary count | 0 | 0 |
| Full scan, order by key descending with LIMIT 2 | 12 | 24 |

The table counts original file requests only. Verification receipts,
derived metadata, Git and Cell operations are separate.

The three-replica test starts three local Fleet nodes in one process with
independent Cell data directories, dispatchers, caches and loopback mTLS.
It pauses the first source read until both helpers have claimed work.
Each replica prepares four distinct Git LFS files (four HEADs and 88
range GETs). The HTTP query on replica three scans 240 groups with
4,800,000 consecutive IDs.

The expected count, maximum and sum are
4,800,000, 4,799,999 and 11,519,997,600,000. The same query without
`scan=full` returns HTTP 422. The test also reads across both batch
boundaries. Three background lanes each exceed the 64-group checkpoint
limit, delivering the same answer in six checkpoints and 240 source ranges.
These local tests do not measure live fleet latency or cost.

#### Resumable background SQL

Repository administrators can select **Run in background** on a prepared
version-2 split. Submit a `COUNT` or integer-column `SUM`,
`MIN` or `MAX` with optional filters. Multiple reductions and aliases are
supported. For up to 100,000 groups, project a single
text or integer group key, as in `SELECT label, COUNT(*) AS n FROM data GROUP BY label`.
Null keys form one group. Above 256 rows or 64 KiB, workers spill sorted
checkpoints to encrypted objects and merge them in reserved local scratch.
Each attempt accepts up to 100,000 partial rows and 4 MiB from the worker.
A job can spill 96 runs or 256 MiB, whichever comes first. The final file
fits 16 MiB including authentication, with at most 64 KiB per row.
Exceeding a budget fails the job without publishing partial results.
Status fetches a preview of at most 256 rows or 64 KiB. Use Saved downloads
for the full result when the preview has fewer rows than `result_rows`.
For ordered rows, project only text and integer columns, include every
ORDER BY key and optionally set LIMIT from 1 to 100,000. Multiple keys and explicit null
placement are supported. Include a unique final key for repeatable ties.
Ordered queries use the same spill and output budgets as grouped queries.
Without LIMIT, exceeding 100,000 rows fails the job. With LIMIT, the merge
stops after the requested rows, preserving duplicates.
Joins, DISTINCT, AVG, OFFSET and sorting grouped results require the
synchronous endpoint. The planner rejects expressions that cannot be
merged exactly before a job is queued.

Send **POST** `/api/repos/{owner}/{name}/datasets/queries` with the usual
repository UUID and mutation headers. Use a fresh request UUID and a
full Git commit. For example,

```json
{"request_id":"018f2233-4567-7000-8000-000000000001","rev":"0123456789abcdef0123456789abcdef01234567","config":"default","split":"train","query":"SELECT count(*) AS n, sum(id) AS total FROM data WHERE id >= 100"}
```

HTTP 202 returns the ID. **GET** `datasets/queries/{id}` returns state,
checkpoint count, commit and source row count. Only `complete` returns
rows. **DELETE** on the same URL cancels the job and fences late results.
One job can run per repository.

The Cell retains that job and the last eight replaced jobs, including
SQL, actor and pinned root. Scalar counts and empty results remain inline.
After all lanes finish, a leased worker publishes nonempty grouped and
ordered results to private encrypted storage. These results expire after
24 hours or earlier on history eviction. The status response includes
`result_rows` and `expires` (Unix milliseconds). A missing or damaged object
fails the read. Publication reserves space against the repository's shared
1 GiB SQL budget before upload. A failed deletion remains charged until
cleanup confirms removal. Repeating a retained request ID with the same input is idempotent.
The submitting administrator needs current access to read a result.
Data Studio remembers the job ID for the split in tab session storage.
Open **Recent results** to recover retained results for that exact split
from another tab. **GET** `datasets/queries?rev=…&config=…&split=…` lists
the caller's completed jobs newest first. **GET**
`datasets/queries/{id}/export?format=jsonl` downloads the stored rows
without rerunning SQL. CSV and Parquet use `format=csv` and `format=parquet`
for nonempty results. Integers stay decimal strings, CSV protects formula-like
text and column names sort alphabetically. Save a copy before the ninth
subsequent query replaces the result.

The existing dataset dispatcher checks for work on its regular pass.
Up to three replicas process separate shard positions within each page.
The starting lane rotates by page. In inventories with at most two pages,
workers divide row groups on pages with one or two shards. This can open
each footer on three workers. Status includes `completed_lanes` and
`total_lanes` to track partition completion independently of checkpoints.
One replica can drain all three lanes. Each worker rechecks account access,
opens the pinned commit and validates the merge plan. It checkpoints after
64 projected groups or 60 seconds at a group boundary.

Each attempt has
150 seconds and a 180-second lease. Three unsuccessful attempts at the
same position fail the job. A new worker resumes at the last committed
group boundary after a crash. Checkpoints atomically update the integer
aggregates and cursor. Cancellation may leave an in-flight slice reading
until it stops. The five-minute synchronous deadline does not apply to
the whole job.

The three lanes read disjoint source groups. Each can load the root and
each candidate page once per cold pass. Compared with a single scan of
64 pages, allow up to 130 extra cold metadata GETs before checkpoint
reopens, cache eviction and retries.

Resuming mid-file may reopen the
index, footer and LFS receipt and repeat a HEAD. Checkpoints and status
use the Repository Cell. An object-backed result adds one create-only PUT
and one GET per read, plus cleanup through the existing SQL alarm.

#### Request budgets and local verification

For one distinct LFS shard with a valid receipt, budget a reuse lookup, a
HEAD, a receipt GET and two range GETs. An oversized footer needs another
range. An equality field adds one projected range per present row group.

Store one footer, one verified index and one reuse record per new shard, one
checkpoint page per 32 shards, a reuse record per multi-shard page and
one root. For 2,048 distinct 512 MiB shards (1 TiB), that gives 6,273
derived creates before retries and 64 extra lookup GETs on first build.

An unchanged revision needs two derived GETs per multi-shard page plus
a verification GET for a conflicting root create. At 64 full pages that
is 129 reads and one conditional create attempt, down from 4,161 reads
and 65 conditional create attempts. Git metadata resolution still visits
each path.

A single-block cold seek with one projected LFS range uses four derived reads, a HEAD, a
receipt GET and a range GET. A repeated seek can use the cache for all seven.
These budgets exclude Git, Cell operations, grants, recovery and retries.

The server exports `crab_dataset_storage_requests_total` by `stage` and
`method` and `crab_dataset_storage_bytes_total` by `stage` and `direction`.
The `index` stage covers derived artifacts and reuse records. The `prepare`
and `page` stages cover sharded LFS sources and proofs. Counters include
backend attempts at the Crab storage boundary. Compare their deltas with
provider metrics for actual billing.

HTTP 200 responses from rows, filter, search, profile and SQL include a
`Crab-Dataset-Storage` header for those same derived and sharded LFS reads.
For example, `get=5, head=1, range=1, bytes=1720000` describes seven read
attempts. The byte count covers response bodies. Native payloads, Git,
Cell and grant operations are outside these counters.

A zero count can
mean a cache hit or a path outside this coverage. For a read-only S3
Standard estimate, multiply `(get + head + range) / 1000` by your effective
regional price per thousand reads. Add applicable retrieval and network
charges separately. Backend attempts do not capture all provider retries.

```sh
RUST_MIN_STACK=8388608 cargo nextest run --locked -p crab-server --lib \
  --run-ignored all -j 1 -E 'test(sharded_lfs_) & !test(wide_taxi)' --success-output immediate
```

The large local test uses one real 640 MiB Parquet object under 16,384 paths.
It seeks across the 100 GiB and 1 TiB boundaries and to the final row at
over 10 TiB of logical addressing with physical deduplication.

It does not
measure throughput for 10 TiB of distinct inputs. For the wide-group test,
set `CRAB_TEST_TAXI_FILE` to the original January 2016 NYC TLC yellow taxi
Parquet file and remove ` & !test(wide_taxi)` from the filter. The test
checks its SHA-256, payment frequencies, last row, and read budget.

Local HTTP qualification with an in-memory object store and existing
verification receipts produced the following results. The derived size
counts only the dataset objects. Each last-row request projected one field.

| Input | Rows | Derived bytes | Cold reads | Warm reads |
| --- | ---: | ---: | ---: | ---: |
| January 2016 yellow taxi, 151,251,087 bytes | 10,905,067 | 12,006 | 7 | 0 |
| 16,384 references to the same Parquet object | 4,294,967,296 | 4,100,017 | 7 | 0 |

The taxi index read the header, footer and one payment column. Its five
payment counts matched DuckDB. The repeated-object test read two source
ranges and passed through 16 worker claims. This test includes fixture
generation, the HTTP server and in-memory storage in one process.

#### Check tenant fairness and pruning costs

After building the embedded UI, run the server tests against the local
object-store counter. No cloud credentials or external data are required.

```sh
RUST_MIN_STACK=8388608 cargo test --locked -p crab-server --lib -- --nocapture --test-threads=1 \
  dispatcher_serves_another_organization selected_shard_categories \
  columnar_lfs_serves_boundaries nested_fields_export export_ledger_is_private
```

The dispatcher test holds all foreground dataset request and maintenance
permits and leaves one background compute slot available. Two organizations
submit three jobs across three repositories. The second organization must
start between the two jobs from the first. Five local runs completed in
4.53–8.33 seconds each including test setup and shutdown.

From dispatch through readiness, the in-memory store saw 24–33 HEADs, 35–48 full GETs,
no ranges, 6–7 PUTs and 12,223–15,984 response bytes per run. Counts
include concurrent discovery and status reads. A busier concurrent
suite run took 2.84 seconds from dispatch through readiness with 105 HEADs,
130 full GETs, 8 PUTs and 39,306 response bytes.

Polling volume varies with
elapsed time. The cold negative category tests each read two derived objects
(root and page or file index) without opening data blocks. With repository
lookups included each used three HEADs and five GETs (~2.6 KiB).

Queuing, polling, replaying and downloading one JSONL row used 24 HEADs, 33 full GETs,
one PUT and 8,243 response bytes including repository reads. Only one GET
read the export itself. These checks cover dispatch order and
bounded I/O. They do not establish latency percentiles, sustained
throughput or isolation under mixed production traffic.

#### Verify the original 48 monthly files

The optional `taxi` tier exercises the private repository HTTP endpoints
against a dedicated loopback RustFS process. Provide a local checkout with
`inventory.json` and hydrated `data/yellow_tripdata_YYYY-MM.parquet` files
for January 2016 through December 2019. The runner checks the ordered
source hashes and streams each file to the isolated origin. The tier leaves
the checkout and any deployed cluster untouched.

Use the built server library test executable and a fresh report directory
under the mounted workspace's `crabbuild-target` directory. Set
`TAXI_DIR`, `SERVER_TEST_BINARY` and `REPORT_DIR` to the respective paths.

```sh
CARGO_TARGET_DIR="$REPORT_DIR" python3 -B scripts/e2e/run_dataset_scale.py \
  --tier taxi --taxi-dir "$TAXI_DIR" --binary "$SERVER_TEST_BINARY" \
  --run-id taxi-a --report "$REPORT_DIR/taxi-a.json"
python3 -B scripts/verify-dataset-scale-report.py \
  --require-tier taxi "$REPORT_DIR/taxi-a.json"
```

Use a new run ID and report name for each run. The verifier accepts
`--compare` with a second report from the same build. It checks all six
payment groups, the source byte budget, a cold and warm last-row lookup,
and a cold wave of eight identical requests.

It also requires zero source
reads for a README-only revision, less than 1% derived storage and a
sampled test-process peak RSS of at most 1 GiB. The runner samples the
server test process and the RustFS process separately every 500 ms. The
test process includes uploads and the HTTP client, so its measurements
do not isolate a production worker.

Two local runs each covered 432,101,963 rows in 6,135,700,517 source
bytes. With existing LFS receipts, preparing the payment index read
69,827,153 source bytes in 144 ranges plus 48 HEADs. All six payment
group counts matched DuckDB. The extra two reuse records and page
commitments added 565 bytes, bringing the total to 548,542 bytes.

| Action | Dataset reads before | Dataset reads after | All store reads before | All store reads after |
| --- | ---: | ---: | ---: | ---: |
| Build with receipts | 288 | 290 | 289 | 291 |
| Reuse on a README-only revision | 99 | 5 | 100 | 6 |
| Cold last row, one column | 7 | 7 | 14 | 14 |
| Repeat with warm cache | 0 | 0 | 7 | 6 |
| Eight identical cold requests combined | 7 | 7 | 60–63 | 53 |

The warm request made three authentication GETs and three fixture catalog
HEADs. It still checked access before and after the query. Only a reader
opening a new LFS stream performed the additional grant check. Production
catalog membership uses Cellar. These local counts cannot predict S3 bills.

#### Qualify physically distinct shards

Use a fresh directory on the mounted workspace with the DuckDB CLI
installed. `--gib 1` is a two-file smoke test. The larger tiers use
200 or 2,048 distinct uncompressed files. Each contains 131,072 rows
in disjoint ID ranges. The generator checks space before writing.

```sh
python3 -B scripts/e2e/generate_dataset_shards.py "$CRAB_TEST_PHYSICAL_DIR" --gib 100
CRAB_TEST_PHYSICAL_DIR="$CRAB_TEST_PHYSICAL_DIR" RUST_MIN_STACK=8388608 \
  "$SERVER_TEST_BINARY" distinct_physical_shards --ignored --nocapture
```

Use `--gib 1024` on a sufficiently large volume for the 1 TiB tier.
The test links the original shards into an isolated filesystem store and
verifies SHA-256 through the LFS implementation before measuring indexing.

The test catalog and writable metadata use an in-memory store with
conditional updates.
It checks the split count and cold seeks at the start, middle and end.
No upload bandwidth or remote latency is measured. The generated directory
remains available for repeated runs.

The 100 GiB run used 200 distinct SHA-256 digests, 107,696,728,000
physical bytes and 26,214,400 rows. The full test including initial
hashing took 1,115 seconds. Preparation with receipts took 4.15 seconds
and read 223,008,800 source bytes via 6,800 range GETs and 200 HEADs.

Two source requests ran concurrently at peak. Each cold seek projected
one ID using seven dataset reads, including one 32,797-byte source
range. These timings reflect a local debug build and OS file caches.

## Render repository content safely

Markdown README files render beneath directory listings. Recognized file views switch between source and a format-aware preview; ordinary UTF-8 Git blobs also offer blame.

Rust, JavaScript, TypeScript, Python, Go, Java, C, and C++ source files offer a
searchable current-file symbol outline. Selecting a definition jumps to its
line, and selecting a captured token shows same-file definitions and references.

The Tree-sitter runtime, language grammar, and tag queries load lazily and parse
inside a dedicated browser worker; this feature does not create a server-side or
repository-wide symbol index. Results are search-based rather than
compiler-semantic, so cross-file resolution and type-aware disambiguation remain
out of scope.

Preview-capable formats include raster and SVG images, PDF, common audio and
video containers, CSV/TSV, JSON/JSON Lines, Jupyter notebooks, Office Open XML
and OpenDocument packages, SQLite, Parquet, Arrow/Feather, NumPy/NPZ,
Safetensors, GGUF, ZIP-derived packages, and TAR archives.

CSV/TSV, JSON/JSON Lines, Parquet, Arrow IPC/Feather, and SQLite open in a local
SQL workbench with syntax highlighting, dialect- and schema-aware completion, a
searchable multi-relation schema browser, sortable and searchable paginated
results, and quick charts. DuckDB queries the flat and columnar formats; SQLite
runs in a dedicated browser worker against an isolated copy and exposes its user
tables and views.

The workbench can explain a query, generate a column profile, stop a running
query, export the loaded result as CSV or JSON, and restore recent successful,
failed, or stopped SQL from browser-local history. Each query returns at most
1,000 rows and renders 100 rows per page; the source can contain far more rows.

Parquet uses authenticated HTTP byte ranges so projection and row-group pruning
do not require a full browser download, while CSV and JSON remain full-scan
formats and Arrow and SQLite load the file into browser memory.

Notebooks never execute cells or HTML outputs, and model previews inspect
metadata without loading or running weights. Office previews preserve document
text, worksheets, and slide structure rather than promising pixel-identical
desktop rendering.

Preview parsers are loaded only for the selected format and run in the signed-in
browser. Crab does not send repository contents to a third-party conversion
service. Workbench results and its 15-entry-per-file run history remain in that
browser; result exports are generated locally.

DuckDB loads its signed Parquet and JSON WebAssembly extensions on demand from
the official DuckDB extension service; the content security policy permits only
that external connection. Source text is embedded in JSON only through 1 MiB;
recognized larger text formats fetch their exact bytes for preview.

Unrecognized binary formats use a bounded universal inspector with extension
hints, magic-signature detection, a safe text sample when applicable, and a
512-byte hex/ASCII view. Whole-file interactive previews, including Arrow and
SQLite workbenches, are capped at 50 MiB.

The range-backed Parquet workbench is exempt because it bounds query output and
can scan the source incrementally. Actual source capacity remains subject to the
configured repository read budget, browser WebAssembly memory, query shape, and
file encoding.

Expensive joins, sorts, or aggregations can still exhaust a browser even when
their output is small; use filters and projections, and prefer Parquet for
repeated large-data analysis. Oversized formats without a range-backed reader
retain exact raw and download actions with an explicit fallback instead of
attempting unbounded parsing.

Relative links stay inside the selected repository revision. Relative raster images load through the signature-checked `asset` endpoint. SVG, other local formats, and external images remain links. This prevents repository content from becoming same-origin active content or forcing signed-in browsers to contact third-party hosts.

### Asset previews

![The browser requests a file preview from Crab Server for the selected revision.](../../diagram/crab-server/file-preview.svg)

Open **Preview** on a Git LFS or native Crab file to inspect its stored
content at the displayed commit. Opening the pointer alone fetches no payload.
These budgets apply per preview or mip selection, regardless of repository
size. Native media playback depends on the browser, codec and seek pattern.

| Format | Available in the file view | Browser payload budget |
| --- | --- | --- |
| GLB and glTF 2.0 | WebGL 2 orbit, front, top and right cameras, material, solid and wireframe views, animation clips | Full scene up to 32 MiB including linked bytes. JSON up to 8 MiB. One scene GET and at most eight linked files, each with one metadata GET and one content GET |
| Large GLB or external glTF buffer | Point sample from the first primitive in local coordinates, using uncompressed float positions | GLB over 32 MiB starts with 1 MiB for LFS or Git and 4 MiB for native Crab. Larger manifests add one GET through 8 MiB plus chunk headers. Position samples use at most 4 MiB and reuse the prefix where possible. External buffers add a metadata GET |
| STEP/STP and IGES/IGS | Triangulated solids and surfaces, part isolation where available, section cuts and distance in millimetres | One full GET through 40 MiB. Above that, opt in to one 4 MiB range at the start of STEP or end of IGES |
| IFC | Placed surfaces, product types and entity IDs, section cuts and distance in metres | One full GET through 96 MiB. Above that, opt in to one 4 MiB prefix GET |
| OBJ and ASCII STL | Geometry only, up to 400,000 triangles. OBJ can show points before faces appear | Up to 12 MiB total. One GET for OBJ and up to two for ASCII STL, including format detection |
| Binary STL | Full geometry through 400,000 triangles. Above that, a sample of 131,072 triangles | One GET through 12 MiB. Larger complete files use a header and one geometry GET. Samples use 6.25 MiB plus 84 bytes in one native range or four LFS or Git ranges |
| OpenEXR, Radiance HDR, TIFF | Single-part scanline EXR, -Y +X HDR and first TIFF image with unsigned 8- or 16-bit samples. Exposure on floating-point images | One GET up to 50 MiB, up to 8,388,608 decoded pixels and 16,384 per side |
| KTX2 | Single 2D RGBA8 or Basis texture, selectable mip | One GET through 4 MiB. Above that, an 848-byte header GET and one RGBA8 mip up to 32 MiB or a complete Basis file up to 50 MiB and 16,777,216 source pixels |
| Audio and video | Timestamp links and issue drafts, audio waveforms and video stepping at the selected frame rate | Audio through 8 MiB uses one GET and clips up to 180 seconds can show a full waveform. Larger audio and all video use native metadata preload and streaming, which can transfer the entire file |
| [DDS](https://learn.microsoft.com/en-us/windows/win32/direct3ddds/dx-graphics-dds-pguide) | 2D DXT1, DXT3 and DXT5 textures with a legacy DDS header | One GET through 4 MiB. Above that, a 128-byte header GET and at most one mip GET up to 16 MiB |
| [TGA](https://www.opennet.ru/docs/formats/targa.pdf) | 8-bit grayscale or 24/32-bit true color, raw or RLE, without a color map or interleaving | One GET through 50 MiB. Decoding allows 16,777,216 pixels with at most 8192 per side |
| [PSD and PSB](https://www.adobe.com/devnet-apps/photoshop/fileformatashtml/) | Canvas dimensions, channel count, color mode, depth and an embedded RGB JPEG thumbnail (resource 1036) when present in the prefix | One GET up to 1 MiB |
| FBX | Binary or ASCII object hierarchy, geometry and material names, animation stacks, layers and curve count | One GET up to 32 MiB. A prefix can omit later connections |
| USD, USDA and USDC | Authored primitive paths, face counts, material bindings and animation time samples | One GET up to 32 MiB |
| USDZ | Stored USD layers in small archives. Root layer only above 4 MiB | One GET through 4 MiB. Larger archives use a 64 KiB prefix and at most one additional range for an uncompressed root up to 32 MiB |
| [Blender](https://developer.blender.org/docs/features/core/dna/) | Little-endian project blocks, object parents, meshes, materials, collections and actions. Accepts gzip and Zstandard | One GET up to 32 MiB. Expansion limited to 64 MiB |
| Illustrator AI | PDF-compatible pages. Toggle and reset saved PDF optional content groups | One GET up to 50 MiB. A flattened PDF has no layer switches |
| [Unreal UAsset and UMap](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/CoreUObject/UObject/FPackageFileSummary?application_version=5.5) | Classic package summary, identified imports, soft references and first available PNG or JPEG thumbnail | One GET up to 64 KiB and at most one more range for recognized packages, 4 MiB total |
| [Unity Prefab](https://docs.unity.com/en-us/engine/6000.3/manual/working-with-scenes/text-scene-format/yaml-prefab-serialization) | Text serialization, object hierarchy, component counts and external GUIDs | One GET up to 8 MiB and at most 10,000 serialized records |
| Other binary assets | Format hint, signature, optional text sample and first 512 bytes in hex and ASCII | One GET up to 64 KiB |

glTF scenes accept relative links inside the same repository at the displayed
commit. The viewer limits scene complexity and combined texture size to
16,777,216 pixels. Sparse accessors, required Draco or Meshopt compression,
GPU instancing and required Basis material textures need an external viewer.
OBJ material libraries are ignored. A sample banner identifies partial data.
The viewer stops drawing when idle and pauses rendering offscreen.

Above the surface limits, the CAD worker reads no payload until **Preview
points** is selected. It looks for STEP or IFC Cartesian points or IGES line
and point records in that range. The sample holds at most 120,000 positions.
If the range lacks usable coordinates the viewer reports this and stops.

Within the limits, files of at least 4 MiB can show a provisional sample
from the same region of the full GET without another request. Conversion
can use considerably more memory than the file. The viewer admits up to
50,000 parts, 2 million vertices and 1.5 million triangles.

STEP and IGES
also have a 250,000 source face limit. Models containing only curves or
annotations have no surface preview. Unsupported elements and styles may
be absent. STEP and IGES report import warnings and skipped faces when
available. Raw point samples omit assembly placement and have no dimension
readout.

Measurements and XYZ extents are approximate mesh values. Section
cuts clip surfaces without filling the cut. Controls run locally. Returning
to a completed model or texture in another repository tab reuses decoded
data. Retrying, reopening a closed preview or resuming an interrupted load
can start another read.

For large meshes, adjacent native reads can each fetch and verify a complete
storage block. The viewer takes one contiguous sample where possible. Git
LFS uses up to four bands to show more of a spatially ordered model.
**Scan shape** is a separate user action.

It requests the entire OBJ or
ASCII STL, all binary STL records or the first glTF position span in one
GET. A worker keeps at most 300,000 points. Canceling terminates the worker
and preserves the previous view. The scan can transfer gigabytes and the
button shows the expected size before the request.

DDS chooses the largest available mip up to 2048 pixels per side. If the
smallest available level is larger, it can display up to 4096 pixels per side.
The status line gives the decoded resolution and identifies a reduced mip.

**Export PNG** saves the selected channel and orientation of that preview at
its decoded resolution. Channel inspection, rotation, flipping and zooming
require no more reads. They leave the repository and original file unchanged.

For PSD and PSB, **Inspect layers** loads the remaining bytes through the
layer section in one range when its end is known. Otherwise it loads through
the end of the file. This is a separate action with a 32 MiB total budget,
including the initial prefix.

Compositing supports 8-bit RGB or grayscale
up to 8,388,608 pixels, 16,384 per side, 512 layers and a 96 MiB decoder
budget. The browser draws saved raster layers with opacity and supported
blend modes. Masks, clipping, adjustments, effects and isolated groups can
differ from Photoshop. Layer switches and reset are local to the preview.

Scene and engine inspectors are searchable inventories of saved data. They
display up to 5,000 entries and never run project scripts, resolve external
references or scan the repository for companion files. Unversioned Unreal
packages can show candidate paths from their name table. They do not provide
a verified dependency graph. Unity GUIDs remain unresolved and a text prefab
does not supply a rendered thumbnail.

These are browser GETs. Origin reads also cover authorization, Git and storage
metadata. For each LFS range with a matching receipt, the default origin reader
uses one object HEAD, one receipt GET and one range GET.

Missing proof can add
a full verification GET per range. Native Crab verifies the underlying chunks
and cold packed Git can reconstruct the whole object. Previews perform no idle
polling and store no derived thumbnails in object storage.

For example, a
sampled LFS STL with receipts costs four object HEADs, four receipt GETs and
four data GETs in addition to repository metadata. Payload reads do not list
or write objects. Server coordination and background work can issue additional
LISTs and writes. See the [RustFS measurements](../../docs/benchmarks/asset-previews-rustfs.md).

### File downloads

Directory rows show logical file sizes, LFS or Crab/Xet badges and download
actions pinned to that directory page's commit. Metadata reads inspect only the
bounded page and never hydrate pointer payloads. Packed Git metadata retains its
existing CRC/read budgets. Directories and submodules have no download action.

The file view shows the logical size of Git LFS and native Crab files.
**Download Git LFS file** or **Download Crab file** streams the payload for the
displayed commit. **Raw pointer**, the ordinary `/blob` endpoint, and ZIP
archives serve the committed pointer text.

`GET /api/repos/{owner}/{name}/lfs-content?rev=COMMIT&path_hex=PATH` requires
read access, a reachable full SHA-1 commit, and a valid Git LFS pointer at
that path. The server selects the object ID and size from the verified blob
and streams through the Git LFS transfer budget and integrity checks.

The response supports single byte ranges and `If-Range` with the object ETag.
`HEAD` checks Git visibility, object existence and declared size without
reading payload bytes or taking transfer capacity; GET verifies the bytes.

`GET /api/repos/{owner}/{name}/crab-content?rev=COMMIT&path_hex=PATH` requires
the same repository access and commit identity and a native Crab pointer.
The server checks the file hash and logical size against the captured repository
catalog.

It retains that catalog against garbage collection during reconstruction
and verifies the selected chunks and output length. Full reads also verify
the file's BLAKE3 hash. This endpoint accepts single byte ranges and
`If-Range`. `HEAD` validates Git visibility and catalog metadata.

Add `download=true` to either stored-content endpoint for the browser download
action. When `[downloads].url` is configured, the response is a non-cacheable
307 to that separate HTTPS viewer. The encrypted ticket binds repository UUID,
ownership epoch, exact commit/path, ETag, size and issuing session for ten minutes.

The edge's viewer-request gate calls `HEAD /downloads/{delivery}/{uuid}/{epoch}/{commit}/{path_hex}?ticket=...`
before every cache lookup. The origin reloads the session and current grants.
The gate marks its HEAD with `X-Crab-Download-Probe: 1`; the origin's shared
range parser returns `X-Crab-Download-Range: full` or `bytes=START-END`, or `416`.
The edge applies this selection before cache lookup and strips internal response
headers.

Ordinary HEAD requests continue to ignore Range.
The ticket proves the file identity validated at issuance; cache-hit admission
does no Git or payload I/O. Cold GETs resolve the file through the same reader.
Public tickets require current public visibility. This endpoint also serves
GET/ranges on cold fills.

Files through 50,000,000,000 bytes use the cached
behavior; larger files use the same reader through an uncached CDN stream.
The delivery policy is part of the authenticated path.
Logout or access loss denies subsequent cache hits. Preview requests omit
`download` and keep their existing same-origin transport.

Without `[downloads]`,
download actions use the existing origin reader. Successful stored downloads
include a UTF-8 filename in `Content-Disposition`.
See [the edge deployment and qualification contract](../deploy/downloads/README.md).
The supplied browser profile is CloudFront-specific; the physical-object Azure
Front Door and GCP Cloud CDN profiles do not implement this browser endpoint.

For recognized formats, choose **Preview** to read the stored bytes at the
displayed commit. **Pointer** returns to the Git representation.
Parquet uses the range-backed SQL workbench. Whole-file previews are
limited to 50 MiB, with a 1 MiB limit for Markdown and notebooks. Larger
files remain available through the download action.

## Stream a repository archive

`GET /api/repos/{owner}/{name}/archive?rev=revision_name` streams a ZIP pinned to the selected commit.

Archive generation:

- Uses bounded remote tree and blob reads
- Creates no checkout or local Git object database
- Has a 10-minute transfer budget
- Caps the encoded response at 3 GiB
- Retains repository entry and uncompressed-byte limits
- Cancels traversal and releases capacity after a disconnect

The Code menu uses this route for **Download ZIP**.

## Create, edit, and delete files

Use `POST`, `PATCH`, or `DELETE` on `/api/repos/{owner}/{name}/contents`. Identify the branch, its exact head, a raw path, and a commit message.

To initialize an empty repository, use `POST` on `contents` or `uploads`.
Set `branch` to the full `unborn_head` from the refs response, set
`expected_head` to forty zeros and omit `new_branch`. The first commit
has no parent. As with native Git, pull request protection applies once
a branch exists. Other ref rules still apply. A competing first commit
causes a conflict. Refresh refs before starting a different change.

```json
{
  "request_id": "9ad41e44-4586-43b0-9d6c-b056fb0120bd",
  "branch": "refs/heads/main",
  "expected_head": "0123456789012345678901234567890123456789",
  "new_branch": "docs/update-reference",
  "path_hex": "646f63732f7265666572656e63652e6d64",
  "content": "# Reference\n",
  "message": "docs: add reference"
}
```

Every file operation requires a nonnil `request_id`; uploads use that same
UUID-bearing command contract. A retry with changed input or qualified actor
conflicts. Exact committed replay returns its original `request_id`,
`repository_id`, branch, commit and result paths after current authorization,
archive and captured ownership/placement checks, even when the branch has moved
or the path has disappeared.

First Git author/time stay frozen. Unproven attempted
plans remain uncertain and must retain the original UUID/input. Private explicit
`cells prepare-file-commands` is required on existing repositories after old writers
stop and full-root/external-key backups; no historical tagged receipts are invented.

Create and edit requests include UTF-8 `content`. Edit and delete requests also include `expected_blob`. The optional `new_branch` publishes directly to a new proposal branch and leaves the source branch unchanged.

For an uncommitted command, the server rejects:

- Stale branch or blob state
- Existing or namespace-conflicting proposal branches
- Existing-path creates and missing-path edits or deletes
- Invalid paths and unsupported tree entry kinds
- Unchanged edits
- Direct writes to protected branches
- Content larger than 900 KiB
- Commit messages longer than 256 characters

The server creates Git objects in process and sends the pack through the native publication path. Deletion prunes empty trees.

### Browser file command recovery

File create/update/delete and multi-file upload require one nonnil `request_id`.
The Repository Cell freezes qualified actor, canonical input digest, catalog-relative
placement, first Git author/time and one intended ref edit. Content stays in the
HTTP/Git owners; no file bytes enter native command envelopes or documents.
Only the canonical capsule plan receipt proves commitment.

A matching retry checks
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
stay available from root recovery for review/export/discard.

Unsaved text remains
exportable in memory when storage fails, and no command is sent until both draft
and submission checkpoints are durable. Exact acknowledgement clears only the
captured draft copy, including after the editor has unmounted.

The account-bound tab journal retains exact text commands and compact upload
manifests. It stores no uploaded file bytes. Upload recovery requires reselecting the
original files and verifying their names, sizes, SHA256 and reconstructed wire
identity before HTTP. Reload never retries automatically. Storage failure blocks
HTTP and keeps an exportable volatile copy; access failures retain the original.

## Change multiple files atomically

Use `POST /api/repos/{owner}/{name}/uploads` with 1 to 1,000 entries in `files`.
Each entry takes `path_hex` for the full repository-relative path, including
directories. Choose one of UTF-8 `content`, `content_base64`, or an `lfs`
object. Inline content is limited to 900 KiB per file and 4 MiB decoded per
batch. The upload JSON body limit is 8 MiB, including paths and encoding.

For Git LFS, first send the raw file to
`PUT /api/repos/{owner}/{name}/uploads/lfs?sha256={digest}&size={bytes}`
with the same browser CSRF and repository UUID headers. Use a lowercase SHA-256
digest and a positive size within the repository's
[provider object limit](git.md#apply-lfs-limits). The server streams the body
to reserved local disk before multipart storage. A successful PUT stores or
reuses the repository object without changing a branch. Then include
`"lfs": {"sha256": "<digest>", "size": 1048576}` with the actual digest
and byte count in the file entry. Repeated content needs only one PUT per
batch. The server constructs canonical pointers and verifies dependencies
before publication. A failed commit can leave unreferenced LFS objects subject
to normal repository retention and garbage collection.

The commit appends literal LFS rules to each affected directory's
`.gitattributes`, preserving existing rules or using the inline edit supplied
for that path. Existing attributes must be ordinary files within 900 KiB each
and 4 MiB combined. The receipt lists only the submitted paths, in order.
The 1,000-file maximum leaves room within Git receive's 1,024 pointer
dependency limit even when every selected file uses LFS.

For capacity planning, a folder with 999 small inline files and one new
1 GiB LFS object requires one browser PUT and one commit POST. The LFS
storage path normally issues one HEAD, multipart initiation, 128 part PUTs
at 8 MiB, completion, a verification receipt PUT and a full 1 GiB origin GET
before publication. This estimate excludes retries, the Git pack and metadata
operations. Each additional distinct new object incurs its own transfer and
verification. Repeated content shares storage. There is no idle polling.

Supply content to create a file at an absent path. Add `expected_blob` with
the parent version's full Git blob ID to replace an existing file. Supply
`expected_blob` without content to delete the file.

The server checks all paths
and blob IDs against `expected_head` before publishing a single commit. It
rejects duplicate or overlapping paths and leaves the branch unchanged if an
entry fails. Base64 transfers preserve binary bytes.

## Create and delete branches

Use `POST /api/repos/{owner}/{name}/branches` to publish an existing visible commit as a new branch:

```json
{
  "name": "feature/readable-docs",
  "source_oid": "0123456789012345678901234567890123456789"
}
```

The destination must be absent and cannot conflict with another ref namespace. The source must be a visible commit in the current snapshot. Protected names require the pull-request path.

Use `DELETE` on the same route with `name` and `expected_oid`. The server rejects deletion of the default branch, a protected branch, or a branch whose tip changed.

Both operations use native ref leases, GC fences, visibility evidence, journal publication, and cache invalidation. Branch creation uploads no Git objects.

## Change repository settings

Repository administration routes require `admin` access:

| Method and route | Request contract |
| --- | --- |
| `PATCH /api/repos/{owner}/{name}/settings/default-branch` | `name`, current `expected_head`, and target `expected_oid` |
| `PUT /api/repos/{owner}/{name}/settings/branch-protections` | `expected_version` and the complete `rules` set |
| `PUT /api/repos/{owner}/{name}/rulesets` | `expected_version` and the complete `rulesets` set |
| `PUT /api/repos/{owner}/{name}/settings/archive` | `expected_version`, `archived`, and exact `owner/name` confirmation |

Changing the default branch records a new symbolic HEAD through the ref journal. It copies no objects and applies immediately to browser defaults and native Git discovery.

Branch protection uses exact short branch names. A configuration can seed version zero; after the first administrative save, the stored object is authoritative across restarts and server instances. Set `require_conversation_resolution` to require resolved review threads.

**Allow deletions** (`allow_deletions`) permits repository writers to delete an
exact protected branch through Git or the browser. It also permits eligible PR
head cleanup when the repository enables automatic deletion.

The default branch,
applicable rulesets, archive state, and dependent PR checks still govern deletion.
The branch continues to require pull requests for direct updates. The setting is
off by default, and changes to deletion permission share the affected ref lease
with publication.

**Require approval of the most recent reviewable push** is available in exact
branch protection and in repository and organization branch rulesets. A
currently eligible writer other than the authenticated pusher must approve
the current head publication and comparison merge base.

The rule also
applies to fork heads, auto-merge, queued merges, and final publication.
The merge panel shows whether an independent approval is pending or the
pusher could not be verified. Older or imported heads without authenticated
publication evidence need a new push before the rule can be satisfied.

Archived repositories remain readable and searchable. Browser writes, native pushes, and LFS uploads return a read-only error. Native Git and LFS check archive state again immediately before publication.

## Manage branch and tag rulesets

Open **Settings → Rulesets** to create, edit, disable, or remove a named ruleset.
Repository readers can open **Rulesets** from Branches or Tags to see active
rules. Pull requests list the active rulesets that match their base branch.

Choose a branch or tag target. Use short ref names and patterns such as
`release/*` for one path segment and `release/**/*` for nested names. Use
`~ALL` for every ref of the selected target and `~DEFAULT_BRANCH` for the
current default branch.

A ref qualifies when any include matches and no
exclude matches. `?` matches one character within a segment. Positive bracket
classes such as `v[0-9]*` match character ranges.

Both targets can restrict creation, updates, and deletion independently.
**Restrict updates** freezes existing matching refs. An eligible **Always**
bypass can skip the rule for Git updates. A PR targeting a frozen branch
requires an explicit, authorized bypass of each applicable freeze rule.

The merge panel shows the restriction, and publication rechecks it under the
same policy lease as ruleset changes. Branch rulesets can also
require a pull request before an existing ref is updated, a minimum number of
eligible approvals, code owner review, conversation resolution, named checks, and specific
CI connections. Reviews and checks imply the pull request requirement.

Matching rulesets and classic branch protection apply together. Crab applies
the highest required approval count and includes every distinct required check
and connection. Any applicable rule can require the head to contain the current
base commit or require the merge queue. Each setting requires at least one
required check or connection.

In a repository or organization branch ruleset, **Force pushes** can allow or
block non-fast-forward updates on matching branches. Use an active allow rule
for topic branches that contributors rebase locally. Native Git pushes require
an explicit allow rule. A matching block takes precedence unless the pusher has
an **Always** bypass for it.

The PR and linear-history rules still apply.
Crab checks the exact advertised tip, current rules, and paths protected by Git
LFS locks before publishing a rewrite. A block also prevents the browser from
rebasing a matching PR head.

If a later rewrite restores the exact predecessor for a previously committed
Git request, sending that request again uses a new publication plan bound to
the current ref transactions. A former success receipt stays valid for
transport recovery when the request's expected predecessor is no longer live.

**Require linear history** is available in classic branch protection and in
repository and organization rulesets. Crab checks the commits introduced by
each matching ref update, including objects already reachable from another
ref. For a new branch or commit-targeted tag, the check covers its history.
An existing merge below the previous tip can remain in place.

A PR with this rule uses squash or rebase. The merge panel shows the permitted
methods. If neither is enabled, a repository administrator can enable one in
merge settings. Queue policy uses the configured queue method.

The manual CI
candidate uses the first enabled linear method and publishes the exact
tested commit. Final publication rechecks the rule and the candidate history
under the ref and policy leases.

`GET /api/repos/{owner}/{name}/rulesets` returns the version, rulesets, and
`can_manage`. Administrators can see disabled rulesets and replace the complete
collection with matching `expected_version`.

Each entry contains `id` (UUID),
`name`, `target` (`branch` or `tag`), `enforcement` (`active` or `disabled`),
`include`, `exclude`, `restrict_creations`, `restrict_updates`, `restrict_deletions`, optional `force_pushes` (`allow` or `block`),
`require_pull_request`, `required_approvals`, `required_code_owner_reviews`, `require_last_push_approval`,
`require_conversation_resolution`, `require_up_to_date`, `require_merge_queue`, `require_linear_history`,
`required_checks`, `required_integrations`, optional `required_workflows`,
and optional `review_dismissal`. Exact branch protections and repository
branch rulesets accept up to 16 distinct, nonzero workflow UUIDs per rule.
Organization rulesets cannot name repository-local workflows. See
[required workflows](checks.md#require-a-crab-actions-workflow) for
enrollment, merge blocking and candidate limitations.
Branch-only settings must have
empty or zero values on tag rulesets. A stale replacement returns HTTP 409.

Rulesets govern Crab Server Git HTTP, browser Git changes, releases that create
tags, and PR merges. Deployments that rely on mandatory server policy must
limit direct object-store writes through storage IAM.

## Apply organization rulesets

Organization owners can open **Rulesets** on the organization page to manage
branch and tag policy. Target every repository, a set of repository UUIDs, or
repository names using include and exclude patterns, or repositories matching
custom property conditions. Dynamic targets also evaluate newly created repositories.

Repository readers see matching active rulesets under **Inherited from
organization**. Repository administrators can edit local policies. Organization
rulesets combine with local rulesets and classic branch protection at ref
publication, including organization Git imports. Approval counts use the
strictest requirement. Named status checks apply across repositories.
CI connections are configured per repository.
Organization rules can require the merge queue with a named status check.

`GET /api/organizations/{id}/rulesets` returns `version` and `rulesets`. To
replace the collection, send those entries with `expected_version` to `PUT`
on the same route. Each entry contains a `ruleset` and `repositories`. The
repository selector is `{"kind":"all"}`, `{"kind":"selected","ids":[...]}`,
`{"kind":"name","include":[...],"exclude":[...]}`, or
`{"kind":"properties","conditions":[{"property":"<uuid>","value":true}]}`.

For name targeting, enable **Prevent renaming of target repositories** or set
`protected: true` on the name selector. Active rules enforce this against
the current name at catalog publication, including transfers to a different
name. Each matching protection requires its own Always bypass.

Upgrade all serving peers before enabling this option.
Property conditions use all-match semantics. A multi-select condition tests
for one selected value. An `exclude: true` condition matches when the value is
absent or different. A stale write returns HTTP 409.

An explicit PR bypass references a local rule by UUID and an inherited rule
by `{"organization":"<uuid>","ruleset":"<uuid>"}`. The scopes are independent.
Organization team bypass requires active membership in the non-secret team
and current write access to the repository.

## Manage repository properties

Open **Organization → Properties** to define text, boolean, single-select, or
multi-select fields. Select up to 50 repositories across search pages and
choose **Edit properties**. The editor shows shared and mixed values. For
each field you can keep existing values, set an override, or restore defaults.

A default applies to repositories with no override, including new repositories.
To require a property for all repositories, specify a default of the property's
type. Repositories inherit that default until an override is set. Clearing the
override restores inheritance.

Enable **Require an explicit value** on a required property to require a choice
from people who can set it. This applies to new repositories, organization
Git imports and forks, transfer acceptance, and single-repository property
saves. A bulk edit can leave an explicit property alone or set an override.

Existing repositories with no override continue to inherit the default.
Previously accepted creation requests and import jobs retain their saved
choices on retry.
The **New repository** dialog shows creation-time property fields. Organization
owners can set all fields. Members can set fields delegated to repository
administrators.

The organization creation options endpoint returns the eligible
`properties`. The creation request accepts initial values in a `properties`
object keyed by definition UUID. The exact request binds these values and
saves them before catalog publication.
One save applies the entire selection.

A stale selection prevents every write
in the batch. Retry a lost response with the same submission to recover the
original receipt. Open the repository's **Properties** tab to view its effective
values. Public repositories publish these values to signed-out visitors.
Organization owners manage definitions and overrides.

Enable **Allow repository
administrators to set this property** on a definition to delegate its value
to each repository's current administrators, including members of teams with an
Admin grant. On **Repository properties**,
**Edit properties** shows the fields the signed-in account can edit. Delegation
includes restoring defaults. Changes to a delegated value can change which
organization rulesets apply.

Select **Matching repository properties** in an organization ruleset and add
the conditions that repositories must satisfy. Built-in **Repository type**
matches source repositories or forks. **Repository name** matches a glob such
as `release-*`. Combine these with custom properties in one filter.

Ruleset checks use the cataloged repository type and name, including the reserved
destination when an import or fork is being published. In the API, built-in
conditions use `{"system":"fork","value":true}` or
`{"system":"name","value":"release-*"}`. Any condition may set `exclude`.
Upgrade serving peers together because native ruleset lookups now include the
repository type.

Property changes and Git publication share the organization
policy lease. Imports hold that lease while rechecking creation restrictions and
publishing the catalog entry. A repository transfer starts a new set of explicit
overrides under the destination's property definitions. When a destination
organization owner reviews an incoming transfer, the offer response includes
the available `properties`.

Send a `properties` object keyed by definition UUID
when accepting. The values become visible with the new ownership. Replay the
same values to recover a lost acceptance response.
Organization audit events record changes to definitions and repository values.

Use `GET /api/organizations/{id}/repository-properties` for the versioned
definitions and `PUT` with `expected_version` and `definitions` to replace
them. Use `GET /api/repos/{owner}/{name}/properties` for the definitions and
versioned overrides. A repository `PUT` accepts `schema_version`,
`expected_version`, and the complete `overrides` object keyed by property UUID.
`editable` lists the property UUIDs the signed-in account may edit.

Definitions use `values_editable_by` with `organization` as the default and `repository` to
allow repository administrators. A repository administrator's save must retain
the current overrides for organization-managed properties.
Required definitions use `required: true` and must have a valid `default`.
Set `require_explicit_values: true` on a required definition to enforce an
explicit selection.
Public-only readers receive `{properties:[{name,value}]}` with the effective
values of set properties.

The organization schema and editing controls require
their respective signed-in access.
Organization owners can use `GET /api/organizations/{id}/repository-properties/values?repositories={uuid},{uuid}`
to capture the schema, repository IDs, ownership epochs, value versions, and
effective values. A `PUT` to the same path takes a `request_id`, `issued_at_ms`,
`schema_version`, the captured `repositories`, and a `changes` map keyed by
property UUID.

Use `null` to clear an override. Reuse the same payload after
a lost response. The receipt contains the number of repositories updated.
Remove a rule's reference before deleting a definition. Retained definitions
keep their type and allow existing select values to remain valid.

## Filter organization repositories by property

Open the organization's **Repositories** tab and choose **Filter by property**
to add a qualifier to the search. Start typing `prop` in the search box to
choose a property and a suggested value. Use the arrow keys and Enter to
insert a suggestion, then submit the search. You can also type a qualifier
directly, such as `props.regulated:false` or `props.location:"US East"`.

Prefix a qualifier with `-` to exclude repositories with that value. Combine qualifiers
with name or description terms. Every qualifier must match. Property names and
boolean values ignore case. Text and choice values match exactly. A multi-select
qualifier matches one selected option. Defaults apply when no override exists.

Use `GET /api/repos?organization={id}&q={query}` to run the search. The scope is
one organization. `GET /api/organizations/{id}/repository-properties/filters`
lists the definitions available through current repository access. The catalog
checks readability before resolving properties and again before returning results.

The server considers up to 512 candidate repositories per page in batches of
128. Follow `next` even after an empty page. Continuations bind the account,
query, property revision, and readable candidates. If they change, start at the
first page.

## Filter repositories by archive and fork state

Use **Archive status** and **Fork status** on the home or organization catalog.
The controls add `archived:true`, `archived:false`, `fork:only`, or `fork:false`
to the search, and combine with text and custom-property qualifiers. `fork:true`
includes source repositories and forks, as does the unfiltered Crab catalog.
Fork rows carry a **Fork** badge.

The server reads archive state from the Repository Cell after checking repository
access. It examines up to 128 candidates per archive-filtered response. Follow
`next` even after an empty page. A cursor binds the archive revision of its
boundary repository and the readable candidates. If either changes, restart at
page one. Later pages read live archive state for their candidates.

## Filter by visibility and sort repositories

Choose **Visibility** to add `is:public` or `is:private`. **Sort repositories**
uses `sort:name-asc`, `sort:name-desc`, `sort:created-asc`, `sort:created-desc`,
`sort:updated-asc`, or `sort:updated-desc`.
Best match keeps the catalog's normal search order. Sorting runs on the server
across all matching repositories. A continuation binds visibility and sort, so
switching either starts at the first page.

Catalog registration records `created_at_ms` in the same write that reserves
the repository. Retries and later renames, transfers, and restorations retain
that date. Entries without a recorded date appear after dated repositories
when sorting by creation. The catalog leaves those dates blank.

Updated order uses `metadata_updated_at_ms`. This timestamp changes when
repository name, owner, description, topics, visibility, or fork details
change in the catalog. Repositories without a recorded edit sort by creation
date when available. Entries without either date sort last. An update can
invalidate an updated-order continuation and require restarting at page one.

## Grant ruleset bypass access

Ruleset administrators can grant bypass access to repository administrators,
repository writers, organization owners, and non-secret teams already granted
repository access. The actor must have current write access. A grant in
**Always** mode can bypass that ruleset during direct Git and browser writes.

**Pull requests only** applies to branch rulesets and requires explicit
confirmation on the PR merge panel. Other matching rulesets, classic branch
protections, repository merge methods and Git publication checks still apply.

The administrator ruleset response includes `bypass_options` for role and team
selection. Use the optional `bypass_actors` list on a ruleset with entries such
as `{"actor":{"kind":"team","id":"<uuid>"},"mode":"pull_request"}`. Role kinds
are `repository_admin`, `repository_write` and `organization_owner`. Readers
can view active rulesets without seeing bypass grants.

A PR merge may include `bypass_rulesets`, a list of eligible matching ruleset
UUIDs. The reserved merge binds those IDs to the request. Before publishing,
Crab checks the original actor's current authority and the selected rules.
Completed PRs record the selected IDs. Direct publications log the ruleset
IDs and committed Git transaction ID when bypass is used.

## Require conversation resolution

Enable **Require conversation resolution** in **Settings → Branches** or in a
branch ruleset. The merge panel shows the number of unresolved published inline
review conversations and links to the filtered list in **Files changed**.
Outdated threads count until resolved. General comments, replies and private
review drafts have no separate resolution state.

The merge route checks the count before admission and again before writing the
Git ref. During a pending merge, contributors can resolve existing threads.
New threads and reopen requests wait until the merge completes or aborts, so
the unresolved count cannot increase during publication.

## Create and manage releases

Release routes use durable request reservations and versioned records:

| Method and route | Purpose |
| --- | --- |
| `GET/POST /api/repos/{owner}/{name}/releases` | List or create releases |
| `GET/PUT /api/repos/{owner}/{name}/settings/releases` | Read the publication policy or change it as a repository administrator |
| `GET /api/repos/{owner}/{name}/releases/generate-notes` | Preview generated Markdown for an exact target commit |
| `GET/PATCH/DELETE /api/repos/{owner}/{name}/releases/{number}` | Read, edit, or tombstone one release |
| `GET /api/repos/{owner}/{name}/releases/tag/{tag}` | Read by unique tag, including slash-containing tags; same draft visibility as numbered reads |
| `POST /api/repos/{owner}/{name}/releases/{number}/assets` | Upload a release asset |
| `GET/DELETE /api/repos/{owner}/{name}/releases/{number}/assets/{asset_id}` | Download or remove an asset |

Creation includes a stable universally unique identifier (UUID) in `request_id`, short `tag_name`, full target commit OID, title, Markdown body, prerelease flag, and draft state. The target must be a visible commit.

Repository writers can pick a previous tag and generate a preview in the new
release form or an existing draft. The preview includes merged pull requests
in the Git range, contributors, and a link to the commit history for that
range. Inserting the preview appends editable Markdown to the release body.

The preview route accepts a full `target_oid` and an optional `previous_tag`.
Omitting `previous_tag` selects the highest-numbered published release whose
tag still points to its recorded commit and whose commit is a strict ancestor
of the target. An empty string includes all history. An explicit tag must
resolve to the target commit or an ancestor.

The response returns the pinned
`target_oid`, the selected `previous_tag` and `previous_oid` (both null for
all history), the selected `configuration_file` or null, and the Markdown
`body`. Crab checks merged pull requests in pages against the pinned Git
range. PRs outside the selected range do not count toward the 64 KiB body
limit. Git operation limits still apply to the scan.

To group release notes, commit a `.github/release.yml` or
`.github/release.yaml` file. Crab reads it from the selected target commit
and prefers the `.yml` file when both exist. API callers may pass
`configuration_file_path` to select another repository-relative file.
The preview identifies the file it used.

```yaml
changelog:
  exclude:
    labels: [skip-release-notes]
    authors: [automation]
  categories:
    - title: Features
      labels: [enhancement]
      exclude:
        labels: [internal]
    - title: Other changes
      labels: ["*"]
```

Global exclusions remove pull requests from all sections and from the
contributor list when they have no other included pull requests. The first
eligible category wins. Category exclusions let the pull request match a
later category.

Use `"*"` to include changes that match no earlier category,
or omit `categories` to keep the default list. Label names match current
repository labels case-insensitively. Author selectors use current Crab
profile handles, with an optional leading `@`. The configuration is limited
to 32 KiB, 32 categories, 128 label entries, and 128 author entries.

An existing lightweight or annotated tag is accepted only when it peels to the exact target. A new published release creates a lightweight tag through canonical ref publication. Drafts reserve their release tag but do not publish a new Git tag until a version-bound edit publishes the draft. Republishing a withdrawn release verifies the existing Git tag again before notifying watchers.

Readers cannot list or open drafts. Writers can recover drafts after restart. Replaying the same request recovers the same release; changing the payload or racing for the tag returns HTTP 409.

Release limits include:

| Resource | Limit |
| --- | ---: |
| List page | 20 default, 50 maximum |
| Search query | 256 characters |
| Request body | 80 KiB |
| Markdown notes | 64 KiB |
| Tag name | 255 bytes |
| Title | 256 characters |
| Asset | 512 MiB |

Release asset POST requires request_id/name/version/size/sha256 (64 lowercase hex, no prefix). It reserves exact byte identity before streaming to immutable digest paths. The record stores asset ID, name, content type, byte size, SHA-256 digest, uploader, and creation time. Duplicate names return HTTP 422. Deleting a release keeps its Git tag and records a durable tombstone.

### Lock future releases

The default is off. In **Settings → General → Immutable releases**, an
administrator can lock releases on publication. Existing publications remain
editable. The setting applies to new publications, including prereleases and
previously saved drafts. Disabling it leaves existing locks intact. Pull
mirrors cannot enable it.

Read `settings/releases` for `version`, `lock_future_releases` and `mirror`.
To enable locking at version zero, send the following JSON with PUT. Use a
fresh UUID per change and reuse it only for an identical retry.

```json
{
  "request_id": "5dd04795-78a1-4903-9ed2-6377fb1ce7f1",
  "expected_version": 0,
  "lock_future_releases": true
}
```

The response contains the new version and setting. A stale version or
conflicting UUID returns HTTP 409. Include the reviewed `policy_version`
when creating a published release or publishing a draft with PATCH. A
changed policy returns HTTP 409 before reservation. Clients omitting the
field accept the policy in effect at reservation.

1. Create a draft, upload all files and verify their sizes and SHA-256
   digests. Publishing directly locks an empty file list.
2. Finish or cancel outstanding uploads. Otherwise publication returns
   HTTP 409 with `release_assets_pending`.
3. Publish the draft with its current `version` and `draft: false`.
   Inspect `immutable`, `locked_at_ms`, `tag_oid`, `target_oid` and
   `assets` on the release. Unlocked releases have a null lock time.
4. Use a new tag for corrections. A locked release rejects edits,
   withdrawal, deletion and asset changes with HTTP 409 and `release_locked`.
   Git rejects a push that moves or deletes its tag, including an atomic
   push with other refs. Administrators have no override.

After an ambiguous response, read the release and retry the same publication
if still pending. A refused tag creation can leave an editable draft with
a new version. Review it before publishing again.

**Deployment requirement.** Use a fully upgraded set of Crab Server writers
with exclusive control of the repository and a prepared release asset
ledger. Older writers and direct storage edits can bypass enforcement.
Keep incompatible writers offline even if the setting is later disabled.
See the [qualification and recovery plan](../../docs/architecture/crab-immutable-releases.md)
before enabling in production.

### Recover uploads and prepare existing release asset ledgers

Release-asset uploads require the original request UUID, expected release version,
name, declared byte size and lowercase SHA256. Native reservations bind those
bytes before canonical storage writes. Existing repositories require explicit
`cells release-assets-status --owner OWNER --name REPO` and
`cells prepare-release-assets --owner OWNER --name REPO`: stop every old writer
and back up the complete root plus external keys first.

Preparation converts attached receipts in bounded frames and permanently retires old unbound Pending
IDs; it does not reconstruct requests deleted by an older version or fence an
old binary. New repositories initialize prepared. Current reads/downloads remain
authorized independently of preparation.

Writer-only numeric/tag release detail includes `pending_assets` (null while
preparation is required), containing only ID, name and original expected version.
The existing asset DELETE can cancel unfinished or not-yet-arrived requests by
ID using a reviewed current release version. Metadata-only cancellation releases
the filename and capacity without changing the release version or emitting an
asset event.

Attached removal retains permanent request identity. Old UUIDs never
recreate removed/cancelled uploads; a deliberate replacement uses a new UUID.
Active and Pending reservations share the 96-asset bound. Content-addressed bodies
are not blindly deleted by cancellation/removal because other assets may share them.

## Understand read caching and readiness

The repository cache checks the authoritative root, transaction-consistent ref
positions, and derived-index record after two seconds. An unchanged state
reuses its authenticated immutable reader; changed refs or indexes reopen it.
Git fetch always opens a fresh snapshot. Interactive reads have a five-minute
operation budget, an 8 MiB response limit, and process-wide admission for 16
concurrent requests.

Capsule maintenance publishes the verified graph before building complete path
attribution. Historical commit reads can use that graph while attribution still
reports indexing. Both publications use the same bounded derived record, exact
visible-state digest, generation ownership, GC fences and conditional updates.
A reusable attribution prefix is durably checkpointed before graph publication;
restart can resume it without exposing incomplete attribution as ready.

When a readable generation lacks its split commit graph, the server builds that derived index from bounded remote commit reads and attaches it before retrying deep blame. This process downloads no full packs and creates no checkout.

Catalog maintenance also repairs a missing standard Git pack sidecar. It downloads the canonical pack only when `.idx` or `.rev` is absent, verifies the manifest size, pack trailer, BLAKE3 identity, and object count, and rebuilds both sidecars with Gitoxide in temporary storage.

The immutable store accepts the regenerated bytes only through content-addressed
create semantics. Existing malformed sidecars fail closed, and pack bytes never
stand in for journal-owned visibility evidence.

The management listener exposes the separate `GET /integrityz` contract. One
server replica acquires a renewable deployment-wide storage lease, runs the
background pass without blocking readiness, and publishes one bounded
CAS-protected aggregate report. Other replicas reuse that report instead of
redownloading every dependency.

The pass repeats hourly, with at most two
repositories active and a twelve-minute cooperative budget per repository.
Adoption and integrity scrubbing admit up to 8 GiB of complete Git source
bodies and, separately, 8 GiB of installed pack input, matching the native
receive/import intake budget.

Capsule control metadata and the uncheckpointed
frontier retain their separate 2 GiB limits.
These are independent phase limits; source framing counts toward the complete
source-body budget.
Each successful proof records the exact v2 state digest and counts for
Git-reachable Crab pointers, LFS objects, catalog files, shards, and xorbs.

Missing or corrupt dependencies return `503` from this endpoint while
`/readyz` continues to enforce only the bounded serving-readiness contract.
`202` means that no complete proof exists yet or the inspected state changed
during the pass. A failed pass retains the prior complete proof for audit.

`Server-Timing` separates repository open, read, application, and total handling time where applicable. It excludes HTTP response transmission. The browser measures its complete fetch and JSON round trip separately.
