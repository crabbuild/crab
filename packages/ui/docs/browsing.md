# Browse a repository

Use the section links to return to a list. Use the tabs beneath them to
switch between open items in the same repository.

## Navigation

| Action | Result |
| --- | --- |
| Switch sections | Resume the last URL during this sign-in. Settings always opens at its entry page. Creation forms leave saved URLs alone. |
| Select the current section | Return to its starting page. Datasets and Tables start at the last Git revision, then remember their own choices. |
| Open a file | Code, Blame and Edit share a tab. A new line link wins over the saved position. |
| Open an issue or pull request | Each has its own tab. Pull requests retain the selected subpage. |
| Open a split, dataset file or table | Each opens a tab. Panels and snapshots update the current tab. |

On section links, use Left/Right, Home or End to move focus and Enter to open.
On phones, **Pulls** opens pull requests. **Repository files** opens the tree
and path search. Use the parent link or **..** to go up.

### Manage open items

- **Find** with the magnifier or Alt+Shift+O. Combine path, revision, type,
  number, title, split or table terms. Use ↑/↓, Enter or Escape.
- **Open the menu** with right-click, long press or Shift+F10. The **…**
  button acts on the selected tab.
- **Pin** to group tabs on the left. Drag to the blue line or choose
  **Move tab left** or **Move tab right** within a group.
- **Close** an unpinned tab with ×, middle-click or Delete. The next tab
  on the right takes focus, then the left. Back can reopen the URL.

Closing other tabs or tabs to either side spares pins. **Close unpinned tabs**
keeps only pins. **Close all tabs** includes pins. Editing a multiline field
prompts for confirmation on close, even after undo.

### What survives a refresh

The URL selects the active view. Session storage keeps pins, order and positions
for the current sign-in and browser tab. Without storage, the strip works in memory.

| View | Saved state |
| --- | --- |
| All open items | Page position until closed. Background content and searchable titles load when visited. |
| Files | Code or Preview, horizontal offset and tree expansion per commit. Refresh preserves tree scroll. Switching files reveals the active row. |
| Grids and tables | Row and column offsets, schema and statistics scroll. Restoring a tab never runs SQL or downloads a snapshot. |

Save edits before leaving. The layout excludes editor text, unsent comments
and SQL. See [draft recovery](recovery.md) for editor-specific behavior.

## File workspace

```text
main / src / app.ts                            Copy path
┌────────────┬─────────────────────────┬────────────────┐
│ Explorer   │ Code  Blame         Top │ Symbols        │
│ src/       │  1  export function     │                │
│   app.ts   │  2    start() {         │ start       2  │
│   util.ts  │  3    …                 │                │
└────────────┴─────────────────────────┴────────────────┘
             ↑                         ↑
        resize tree              resize outline
```

Start in [the workspace](../src/features/repository/files/workspace.tsx).
Open a long file and jump to a symbol. The page should move vertically
without resetting horizontal source scroll.

| Check | Expected behavior |
| --- | --- |
| Scroll to the footer | Sticky headers stay reachable. The toolbar uses the measured navigation height. |
| Narrow the viewer | Symbols stacks below source. Tablets keep the tree column. Phones put the tree above the file. |
| Resize either pane | Both grips support arrow keys and double-click reset. The tree keeps the pointer's grab offset. |
| Open a long path | Breadcrumbs scroll while Copy path stays visible. |

### Layout measurements

- Start both panes at 320px. Use 16px viewer gutters, 32px search fields
  and rows, and 28px actions. Both searches share the same input.
- Center 3×24px grips in the viewport. Keep 24px mouse and 44px touch targets
  clear of the tree scrollbar. Use layout offsets to avoid fractional transforms.
- Keep short outlines compact and scroll long ones internally. Separate toolbar
  and body borders. Keep resize gutters transparent.
- Use Primer light/dark colors, blue focus, neutral hover and 6px corners.
  Joined actions keep their outline on hover.

### Find a symbol or a file

| Tool | Scope |
| --- | --- |
| **Go to file** | Server search includes unopened directories. |
| **Find in file tree** | Prepared paths in the [changed-file tree](https://trees.software/docs). |
| **Filter by path** | Both the tree and displayed diffs. |
| **Symbols** | Name matches in the current file, excluding strings and comments. No scope or overload resolution. |

The explorer uses Pierre Trees' `complete` icons. The diff tree adds Git status,
thread counts and expand/collapse actions beside **Changed files**.

Symbol rows show kind, name and line. Choose a symbol to see definitions and
references, then **All symbols** to return. Each preview highlights every
occurrence on that line. Line and symbol links preserve horizontal scroll.

### Compare or edit files

[The diff toolbar](../src/features/repository/diff/workspace.tsx) applies
Split/Unified, whitespace, viewed-file and theme choices across files.
Below 900px, the stacked layout scrolls to the selected file and disables Split.

- Commit and comparison diffs open Markdown in Preview. Pull request reviews
  and thread links open raw lines so comments stay anchored.
- Keep one filename header per file. Distinguish omitted text from binary
  content and link to the blob at that revision.
- Create and Edit share [CodeMirror](../src/features/repository/files/code-editor.tsx).
  Filename and theme changes preserve selection, undo, indentation and drafts.
- Preview resolves links relative to the draft directory. Cancelling the
  shared commit review keeps the draft.

Use one [Highlights](https://diffs.com/docs#highlights) backend per browser
thread for source, diffs, symbol previews, Markdown and editors. Incremental
UTF-16 changes update viewport decorations. WebAssembly requires `wasm-unsafe-eval`.

### Upload files and folders

Choose **Add file → Upload files**. Select or drop a folder and review
the paths and Git LFS badges. The [upload command](../src/features/repository/files/commands.tsx)
saves the ordered manifest, uploads each distinct LFS object once per
attempt and sends one commit request. See the [limits and tracking rules](../../../crates/crab-server/docs/browser.md#upload-files-and-folders)
and [recovery steps](recovery.md#upload-workers).

To check a retry after an interrupted transfer, run the
[folder upload tests](../tests/browser/repository.e2e.ts) from `packages/ui/`.

```sh
npm run test:browser -- repository.e2e.ts --grep 'folder upload'
```

## Data Studio

On a phone, open **Dataset controls** to switch revisions, browse files or
review dataset details. **Expand SQL editor** gives a longer query more room.
Use **Full screen results** to focus on a table or chart. Press Escape to
return without losing your search, page or column layout.

### Explore rows

Choose **Grid** in Rows or a SQL result to pin columns, hide fields or use
compact rows. Pins stay left while space allows. Drag a header edge to resize
it, or focus the edge and press Left or Right. Select a cell and use its copy
button, or move between cells with the arrow keys and press Enter to copy.
Layout changes are local. Hidden columns still participate in searches,
charts and downloads. **Columns to read** changes the request to the server.

In **Rows → Charts**, choose **Copy view** or **Views** to pin the chart,
current page, read columns, filters and sort order. Review search and filter
values before sharing. Charts describe the displayed page. Sharded charts
use a source row offset because continuation tokens expire. On a shared
page, **Previous page** steps back when the page boundary is known.
For filtered or sharded links without that history, **Back to start**
returns to the first page with the same filters.

### Manage saved views

**Views** stores named links in this browser for the current account and
repository. Star a favorite to move it to the top. Search by name or folder.
Open the menu beside a view to rename it, assign a folder, duplicate it,
replace its link with the current view or delete it.

### Compare revisions

Open **Lineage, quality and releases**, select a revision and choose
**Changed fields only**. The same comparison is available in **Dataset
changes** on a pull request. Missing rates combine null and absent values.
The delta is in percentage points. Distribution changes compare histogram
bins and top-value shares. Partial profiles leave uncovered fields unknown.
Follow a field's **Base** or **Selected** link to inspect its pinned profile.

## SQL workbench

| Format | Browser read |
| --- | --- |
| CSV or TSV up to 50 MB | Detect a Unicode byte order mark, then try UTF-8, then Windows-1252. Only the query copy changes. |
| Larger CSV or TSV | Stream UTF-8 over HTTP. Raw downloads keep the original bytes. |
| JSON and Parquet | Stream over HTTP. |
| Arrow and SQLite | Load in isolated memory. |

Toggle **Schema** to give results more room. The schema starts open on desktop
and closed on mobile. Results start in **Table**. Your browser remembers
schema visibility and the **Table** or **Chart** choice separately for each
layout across datasets, query runs and page reloads. **Explain** shows the
query plan without changing your result preference.

Data Studio keeps SQL drafts in this browser tab across reloads and panel
changes. Each account, repository, commit, split or file and SQL engine has
its own draft. Shared links open their own SQL first. Review a restored draft
before running it. In Browser SQL, choose **Sample rows** for the default
relation to clear the draft.

**SQL edited** means the visible results or plan came from different SQL.
**Restore SQL** brings back the query that produced them without running it.
Charts and downloads still use the visible result until a new query succeeds.

**Search loaded rows** filters the completed result across all pages without
rerunning SQL. Table and Chart share the search and sort order. Switching
views keeps your table page and chart settings. A new result resets them.
**Next** and **Previous** show the first row of the selected page and keep
the horizontal scroll position. The chart reports how many matching rows it
could plot and how many it omitted.
Integers outside ±9,007,199,254,740,991 stay exact as text in Browser SQL
tables and downloads. Use those columns as labels. Charts exclude them from
numeric axes and warn when an aggregation exceeds the safe integer range.

With a search active, **CSV** and **JSON** let you download the filtered rows
or all loaded rows in table order. With no search, both download all loaded
rows directly. The result header flags queries capped at 1,000 rows.

For **Server SQL**, run a query explicitly. Press Ctrl+Enter or ⌘+Enter
to submit from the editor. Table and Chart use the returned rows. Searching,
sorting and downloading them do not start another scan. Review the full-split
scan option before running a shared query. The result header shows the
mode used for the completed run. Changing **Scan entire split** affects
the next foreground run. **Restore scan** matches the checkbox to the
displayed result without running SQL. Background jobs use the full split.

### Share a SQL chart

1. Run a query in Data Studio, switch to **Chart** and choose the axes.
2. Choose **Copy view** to review the chart, then **Copy link**. To keep a
   named link in this browser, choose **Views**, enter a name and save.
3. Open the link, review the SQL and choose **Run query** or **Run on server**. If the chart
   cannot be restored, the workbench explains why and shows the table.

The URL includes the commit, split, executed SQL, chart settings, sort
order and literal search text. Clear sensitive searches before copying or
saving. Anyone opening the link needs repository access. Results stay local.
If the editor has changed, you can share the edited draft alone. Opening a
shared chart leaves your personal layout preferences unchanged.

### Workbench layout

The heading shows engine, format and encoding. CodeMirror owns completion
and shortcuts inside the shared `InputGroup`. Align schema and result headers
above the column filters. Use [shared controls](design.md) for charts and history.

Explain preserves DuckDB diagram whitespace with horizontal scrolling.
SQLite shows step columns. Failed or cancelled runs keep the last completed
result's presentation mode.

## Check repository navigation

Run from `packages/ui/` with the [browser test setup](../README.md#checks).

```sh
npm run test:browser -- --grep \
  'repository tabs|open items|tab pinning|tab actions|tab menu|tab dragging|file tree'
```

For a live check, start a [local server](../../../crates/crab-server/docs/development.md)
with the [S3 listener](../../../crates/crab-server/docs/s3.md#enable-the-s3-listener).

1. Open two files at different lines, filtered issues, pull requests on
   **Files changed**, dataset splits and tables. Enter distinct drafts and SQL.
2. At phone width, verify each URL, draft and tree. Reselect a section and use Back.
3. After loading, focus, pin, drag in both groups and search tabs.
   Check that these actions start no repository requests.
4. Refresh on an issue. Verify order, pins and URL. Background files and
   datasets should stay unloaded. Close other tabs and verify pins survive.

## Check Iceberg Tables

At 1280 pixels and wider, use **Toggle table explorer** to show or hide
the sidebar. **Find tables** focuses the search field or opens a dialog
on smaller screens. **Browse namespace** loads siblings on demand. Use
the up arrow to visit the parent and **More entries** to page through it.

**Filter names on this page** narrows the visible catalog. Use **Find tables**
to search across namespaces at the selected commit. Each **Search** or
**Continue** makes one request for up to 100 matches. A partial response
can contain zero matches. **Cancel** preserves earlier results. Narrow the
search locally or submit a new term for a different result set. Open a
match and verify the URL uses the displayed commit.

Signed-in readers can pin up to 20 table revisions and save up to 20 search
terms per repository and account in this browser. A pin opens the original
commit. A saved search runs against the displayed commit. Reload to check
that this browser tab remembers the last search text for the commit.
Press Enter to fetch matches. Reloading alone starts no search.

**Connect** offers copyable settings and PyIceberg and PySpark examples.
Choose **Pin to commit** to keep a branch or tag from moving under a read.
Selecting a historical snapshot pins it automatically. With the S3 listener
configured, set your Crab S3 credentials in the client environment. Run the
example to list namespaces or preview up to ten rows from the selected table.
The row limit does not cap bytes scanned.

As a repository administrator, open **Table operations** in the catalog.
**Activity** shows append grants, query queues, recovery and quality checks
across branches. **Storage** shows reserved query capacity, rewrite sizes
and retention. Git history can keep older files even when a rewrite reduces
their size. **Runs** shows recent maintenance outcomes. Refresh manually
or leave automatic updates on for a check every 15 seconds while visible.
Opening this view reads repository counters and history without scanning rows.

Open **Table maintenance** from the catalog. Verify the target branch,
next run and recent outcomes. Filter failed runs and copy a run ID for
investigation. **Write recovery** shows interrupted jobs and the next and
last replay cleanup times. Administrators can schedule compaction and snapshot expiry
on one branch. Changing an enabled schedule makes it due immediately when
idle. Clearing both tasks stops future runs. An active run keeps its policy.

Choose **Storage trends** in **History**. Switch between reported size,
data files and delete files. Missing values should appear as a dash. Open
a bar to see the pinned snapshot. Changing metrics reads no table rows.

Open **Compare** on a table or choose **Compare** beside an older snapshot
in **History**. Pick a branch, tag or commit for each side, then optionally
pick a retained snapshot within that revision. **Copy link** pins both
commits and any explicit snapshot IDs. Opening a link reads only metadata.

**Schema** matches top-level fields by Iceberg ID, including renamed fields.
Open **Migration preview** and filter to **Needs review**. Check the SQL
aliases against the original field names. A dropped ID prevents copying a
projection even when a new column has the same name. Choose **Copy SQL**
and **Open target in SQL**. Verify the new tab matches the **To** commit
and snapshot before pasting and running the query.

**Rows** needs a unique, non-null key. Combine columns if necessary. Matched
rows show changes in shared columns. Added and removed columns appear in
the schema diff.

With compute access, **Rows** defaults to **Server**. **Compare rows**
starts a foreground scan. Watch row groups and bytes processed, or choose
**Cancel** to stop. Use the arrows or enter a page number to load 25
changes at a time. Filter by change type without repeating the scan.
Foreground pages expire after five minutes. Select **Run in background**
to retain the comparison. Navigate away, reopen **Saved comparisons** and
verify the last page and **Download changes** without a second scan.
The download includes every change, even when a filter is active. Retry a
truncated download from the same result. After a worker interruption, check
the pinned versions and ordered key before selecting **Retry comparison**.
This creates a new run and keeps the interrupted receipt.

### Review table writes

On a writable branch, open **Table actions**.

- **Edit schema** stages up to 64 edits by field ID. Add or rename a column,
  widen its type, make it optional or drop it. **Preview changes** checks
  the pinned schema before committing. A required addition needs a compatible
  v3 default. A new column with a reused name gets a new ID.
- **Restore snapshot** pages through retained history. Check the reported
  totals, compare rows if needed and type the table name to confirm.
  The restore keeps the current schema and writes a new Git commit.
- **Data pull request** prepares a review of the whole branch. Check
  the pinned comparison before opening the PR. In **Files changed**,
  choose **Tables only** to focus on table changes.

If a reply is lost, reopen Tables in the same tab and account. Choose
**Unconfirmed table write** and review the branch, commit and changes.
**Retry original write** can complete an unsent request. The original
request body stays in tab session storage until resolved or discarded.
After the 30-minute replay window, check the branch before discarding.
If the saved record is unreadable, inspect it and check the branch history.
**Confirm discard** clears only that copy. It cannot undo a commit.

In a same-repository PR, **Resolve conflicts** can combine
independent appends to an unpartitioned, unsorted v2 Parquet table.
**Check append compatibility** shows file and record counts. **Stage
combined snapshot** writes immutable files. Review the combined result
for duplicate records before **Commit merge** updates the branch.

In a PR, expand **Iceberg table changes** to check field IDs, renames and
snapshot totals. Choose **Check impact** to inspect the team library. Choose
**Quality** to check row count, null rate and non-null uniqueness on a pinned
target. The [server guide](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench)
describes Git rules and CI setup. **Schedule checks** prepares rules and a
cron entry for a [trusted runner](../../../crates/crab-server/docs/checks.md#schedule-a-table-monitor).
See the [server limits](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench).

**Browser** downloads both snapshots, including deleted records still
in the files. The browser applies deletes before comparing. Each version
must fit the local preview limits of 100,000 physical rows, 64 files,
16 MiB stored and 32 MiB expanded. Changing filters or keys reuses loaded
data. Leaving **Compare** releases it.

With compute access, choose **Overview** → **Query columns**. Select fields
across schema pages or searches and choose **Open in SQL**. Review the draft
at the selected commit and snapshot before running it. Each selection opens
a separate tab and leaves existing queries intact.

### Work with loaded rows

1. Pick a column in Preview or SQL results. Choose a text match, numeric
   threshold or null check. **Keep filter** adds a condition. Every
   condition must match. Remove a chip to drop just that condition.
2. Choose **Sort** to order by several columns. On desktop, Shift-click
   a header to add a tiebreaker. Null values come last in either direction.
3. Select a row number to inspect its full values. Use 25, 50 or 100 rows
   per page. **Grid** → **Save layout** stores column preferences on this
   device for the same account, revision, snapshot and matching column list.
4. Check **Copy CSV** and charts against all matching rows across pages.
   For SQL downloads choose **Filtered rows** or **All loaded rows**.
   **Reset** clears filters and sorting without running SQL or fetching rows.

### Resume SQL drafts

Use **Duplicate query** to edit a copy. To run part of a draft, highlight
one statement and choose **Run selection** (Cmd/Ctrl+Shift+Enter).
**Open executed SQL** opens that statement separately when it differs
from the draft.

**Keep SQL tabs on reload in this browser tab** is off by default.
Turning it on stores up to eight drafts, their names, the active tab and
the second table in browser session storage. SQL can include sensitive
literals. Reload the same table, commit and snapshot to check that drafts
return without results or automatic execution. Clear the checkbox to remove
that saved session. Private server history has a separate recovery setting.

From **SQL**, choose **Explain**. Check the commit, physical operators
and selected files. Enter a price in **Scan cost** and confirm that changing
the rate makes no network request. **Edit SQL** returns to the same draft.
Only **Run on server** should add a history entry.

Search **Query history** by SQL, table, run ID, status, commit or snapshot.
**This commit** limits the list and totals to the displayed Git revision.
Choose **Cancel run** on a running background query, then check the
refreshed status. If the query completed first, **View result** still
opens its retained output. After an error, use **Refresh history** to
confirm the state.
With statement recovery enabled, run SQL, reload and choose **Reopen**.
Edit the new tab and rerun to see a fresh result. The original tab stays
intact. SQL literals remain in private history until deletion or rollover.
Mark a run as a favorite, then filter by **Favorites**. Delete the finished
run and confirm that a reload no longer offers the result or statement.

Open **Quality & access** as an administrator. From a snapshot, select a
branch in **Settings** and verify that its columns appear. Choose **Test
rule** for one full SQL scan. Change the thresholds and confirm the verdict
updates without another query. Save the schedule and check that **Checks**
shows the next run or an alert. Follow a linked commit to inspect the
checked revision. Confirm the new settings in **Audit**.

Open **Quality** in the Tables header. Filter by owner and check that
the active schedule links to its branch. Enable **Watch alerts** and
close the dialog. Dismiss a failing result and verify that only a new
failure raises another notification. Turn off watching to stop polling.

Edit the owner, switch tabs and reopen the dialog. Confirm the draft
survives. Save a different owner in another session and verify the stale
draft cannot overwrite it. With a second SQL user, verify that private results
and the audit are hidden. Restrict new SQL runs and confirm the member
can still browse the table but cannot run server queries.

In **History**, choose **Analyze files**. Change the number of monthly scans
and verify the estimate updates without another server request. An older
snapshot should show the distribution without recommending a rewrite.

Open **Column lineage** on a result. Select a source to see affected
outputs, then a result to see its inputs. **Reset trace** restores all
connections. Select a filter column and choose **Check impact**. Verify
that shared SQL hints and matching dashboard panels link to the executed
commit without running another query.

Use **Profile** to check a field's completeness and most common values. **Team library**
opens shared queries and dashboards without starting compute. Review SQL
before running any shared definition. Profile scans and dashboard refreshes
use the same compute limits and history slots as interactive queries.

Run the mocked [Tables](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench)
suite with Arrow results and local DuckDB from `packages/ui/`.

```sh
npm run test:browser -- iceberg-tables.e2e.ts
```

For a live comparison, build the UI, then run
`cargo build -p crab-server --locked --bins` from the repository root.

1. Follow the [PyIceberg demo](../../../crates/crab-server/tests/demo_iceberg.py).
2. Open `team/private` on `iceberg-demo` and inspect `demo.events`.
3. Compare the server sample and local rows with PyIceberg before and after
   selecting the first snapshot.
4. Reload and verify the full commit and snapshot ID.

[Back to the UI README](../README.md)
