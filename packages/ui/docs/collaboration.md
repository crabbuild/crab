# Issues and pull requests

Use the shared [discussion components](../src/components/discussion/) for
search, comments, metadata, conflicts and permalinks. See [recovery](recovery.md)
for lost replies and unfinished submissions.

## Search and save a view

1. Press `/` in the list or choose **Add filter**. Select a qualifier,
   then use ↑/↓ and Enter or Tab to insert a suggested value.
2. Apply with Enter or **Search**. Preview the results, sort and page.
   **More filters** exposes extra choices on narrow screens.
3. In Issues, choose **Save view**, enter a name and choose an icon.
   Personal views stay private. To publish a view for repository members,
   open **Views → Repository**, apply filters and choose **Save view**.
   Maintainers can edit and delete shared views in active repositories.

| Control | Behavior |
| --- | --- |
| **Sort → Reactions** | Right opens the submenu, Left exits and Escape dismisses. Sorting retains the query and direction and clears the cursor. |
| Saved view selector | Open, edit or delete. Changes require an explicit save. Cancel keeps applied filters. Conflicts retain edits until discard and reload. |
| **Mentioned** / **Recent activity** | Open issue mentions for this repository or sort open issues by latest update. |
| Density | Change at widths of 768px or more. Both lists use the saved choice at all widths. |

Saved views offer 16 Lucide icons. Older views use a bookmark. Keep **Only you**
beside the label on phones, above the full-width selector. Narrow layouts
collapse saved navigation and allow horizontal filter scrolling.

### Search implementation

The server parses and validates the query and returns authorized suggestions
with UTF-16 replacement offsets. Keep input focus and settled timing details
stable during selection. Filtering one page cannot produce repository counts.

The [bulk controls](../src/components/discussion/bulk/) share page and range
selection, versioned changes and recovery. Require current Triage access and
the original repository UUID. Apply only metadata deltas. Search the full
milestone catalog. See [coverage](../../../crab/docs/architecture/github-ui-parity.md).

## Organize a tree

Choose **Tree** → **Organize tree** with triage permission. Drag a handle
onto an issue to make it the parent. Drop near a sibling’s top or bottom
edge to put it before or after that sibling. Click a handle for keyboard
controls, including **Make root** and moving to a parent by number.

Organizing uses the full branch’s saved order, initially issue number.
Only matching issues on this page are shown. Use the pencil to rename an
issue you can edit. **Undo** reverses the last acknowledged edit on this
page. Refresh after a conflict. Changing a filter or leaving clears undo.

## Preview and triage issues

1. Click the eye beside an issue or focus its title and press **Space**.
2. Press **J** or **K** to move through visible issues. Drag the left edge
   or use its arrow keys to resize on desktop.
3. Assign, label, close or reopen the issue. Choose **Browse hierarchy**
   to see children outside the page. The drawer stays read-only during
   bulk selection. **Open issue** opens the full conversation.
4. Press **Escape** to return to the original row. After edits, the list
   refreshes. An older page restarts at the first page with the same filters.
   After opening the full issue, **Back to issues** returns to the filtered
   page and restores collapsed branches and row focus when the row is present.

Try `is:ready`, `is:blocked` or `is:blocking` to triage open work.
Use `parent-issue:42` for direct children or `descendant-of:42` for all
levels. Combine these with `is:open` to hide closed issues.

Use **Board** to group matching issues into lanes, initially by state.
**Timeline** groups this page by opening month and shows elapsed time to
closure or today. It does not infer due dates. Switch layouts to keep
filters and selection. Expand folded branches before selecting across
layouts. Triage users can close and reopen issues inline. The pencil
edits titles where permitted. **Undo** reverses the last edit on this page.

Save a personal or repository view to capture layout, grouping and hidden
columns. Changes to an open saved view stay local until explicitly saved.

Choose **Table** on an issues-only page to compare progress, ownership and
parents. **Columns** and **Group issues by** persist in this browser. Group
counts cover the current page. Issues with multiple labels or assignees
appear once under the complete set. Keyboard navigation and range selection
follow displayed order.

In **Views**, choose **Personal** for private searches or **Repository**
for searches shared with members. Maintainers can edit repository views.
Switching between these collections clears the draft search.

## Browse an issue hierarchy

1. Open **Issues** and choose **Tree**. Matching children appear under
   their parents. **List** restores the search order. The browser remembers
   this choice separately from the pull request layout.
2. Use the chevron beside a child count to collapse or expand a branch.
   **J** and **K** move between visible titles. Bulk selection also skips
   collapsed rows.
3. Press **Enter** on a title. **Issue hierarchy** shows the path from the
   root to **Current**, then the direct children in priority order. Expand
   a child to load the next level, or open an ancestor to browse its other
   branches.

The list groups results on the current page. **Parent #** opens a parent
outside the page or filter. The progress bar counts all closed direct
children, including those outside the results. Public read-only views omit
the hierarchy.

With Triage access, type a title below the tree and press **Enter** to
create a child. Use **Add sub-issue** for a description or an existing issue.
Use the arrows to reorder children. **Change parent** moves the current
issue and its descendants. **Remove parent** detaches that branch.

See the [hierarchy tests](../tests/browser/issue-hierarchy.e2e.ts) for
keyboard navigation and retry after a failed branch load.

On the full issue, use the section bar to jump between the description,
hierarchy, activity and details. Project memberships show status, priority,
dates and populated custom fields. Select a progress count in a Project
to open the issue’s descendants.

## Trace blockers

Choose **View dependency map** in issue metadata. The map places blockers
before the selected issue and dependent work after it. Select a neighbor to
follow that path, use **Back** to retrace it, or open the center link for
the full discussion. Closed issues remain visible as history.

Choose **Analyze impact** to trace open paths through the selected issue.
Arrows point toward dependent work. The highlighted chain is the longest
by issue count. **Immediately unblocked** lists only direct dependents
whose last open blocker would close. A downstream count can include work
that still has other blockers.

Select a node to inspect its links. **Refocus map** starts from that issue.
A partial graph omits some paths. Refocus and analyze again to explore
farther. **Refresh analysis** loads a fresh snapshot.

Open **My work → Issues** and select **Created by me** or **Assigned to me**.
For open issues, choose **Ready**, **Blocked**, **Blocking others** or
**With sub-issues** to search across member repositories. **Unblocked
notifications** opens unread updates about the last blocker closing or
being removed from an issue you follow.

## Start an issue from data or a workflow

Use **New issue** on a dataset split, a data file or a workflow run.
On an artifact, use the plus button beside the download action. The editable
description links to the exact commit or run attempt. Artifact drafts also
include the SHA-256 digest. SQL, filters, log output and artifact contents
stay out of the draft. If a saved draft exists, choose **Insert source link**
to add the reference.

## Track tasks and follow up on comments

On an issue you can edit, check a Markdown task in the description to save
its state. Progress counts nested tasks. If someone changed the description,
refresh the issue before trying again.

With Triage access, open a visible comment’s menu and choose **Create
sub-issue**. Review the title, source link and quoted excerpt before saving.
The original comment stays in the conversation.

## Create or update an issue

| Task | What to expect |
| --- | --- |
| Open **New issue** from a milestone | Templates and reloads keep the editable milestone. Assignment needs Triage. A failed read shows an error. |
| Choose an issue type or project | Types come from the organization. Projects require Write. Save these settings after creation. Submit the milestone with creation. |
| Close or reopen | Include the comment draft in the same transaction. Changing the close reason alone leaves it unsent. |
| Pin or reorder | Write access enables sidebar pinning and keyboard or drag ordering above search. Reload after a confirmed failure. |

[Issue controls](../src/features/issues/) preserve drafts on failure and reject
stale writes. **Not planned** has distinct list, header and conversation events.

### Retry only the failed step

An issue can exist even when its project assignment fails. Keep the issue
number visible so the author can open it while deciding whether to retry.

```mermaid
sequenceDiagram
    participant UI as New issue
    participant API as Crab Server
    UI->>API: Create issue with milestone
    API-->>UI: Issue 42 created
    UI->>API: Set type on issue 42
    API-->>UI: Type saved
    UI->>API: Add issue 42 to project
    API-->>UI: Assignment rejected
    Note over UI: Author chooses retry
    UI->>API: Add issue 42 to project
    API-->>UI: Membership saved
```

The [creation settings tests](../tests/browser/issue-creation-settings.e2e.ts)
check partial success, reload and transfer. For a missing response, follow
[submission recovery](recovery.md#when-the-reply-never-arrives).

## Write a comment

| Type or do this | Result |
| --- | --- |
| `/` on a new line | Insert alerts, code, details, tables, tasks, dividers or emoji. |
| `/saved-replies` | Insert an **Account settings → Saved replies** snippet. `%cursor%` places the caret. |
| `@` or `@org/team` | Search collaborators, verified SSO group members or configured team aliases. |
| `#` or `owner/repo#` | Find issues and pull requests by number or title. |
| Paste a URL over text | Link the selection to an HTTP or HTTPS URL. |
| Select, paste or drop a file | Attach it to a discussion or review. Retry or remove it while editing. |

Use arrows to select, Enter or Tab to insert and Escape to dismiss.
Suggestions insert Markdown links. Posting cross-repository shorthand binds a
stable link when the author sees exactly one match. Older shorthand resolves
with the reader's access.

### Comment actions

The conversation reader shares chronological comment, review and activity
cards in bounded windows. The **…** menu offers Copy link, Copy Markdown,
Edit and moderator Hide/Unhide on comments, reviews, inline threads and replies.

Choose **Show comment** before copying hidden Markdown or editing it.
Review version conflicts before saving. Escape dismisses menus. Return focus
from moderation to the menu or hidden-comment disclosure.

## Open a pull request

1. Choose **New pull request**. Check the base, compare branch and commit
   IDs. Use **Swap base and compare branches** to reverse a comparison
   within the same repository. Your title and description stay in place.
2. Check the file counts. **Review diff** moves to the changes and
   **Back to form** returns to the proposal.
3. Write a title or choose **Use title** to start from the last part of
   the branch name. Add a description and select **Ready for review**
   or **Draft** before submitting.

If a branch moves while your draft is saved, review the new changes
and choose **Use reviewed comparison** before submitting.

## Review a pull request

### Triage review requests

Open **My work → Pull requests → Review requests** for outstanding requests.
Filter this page by repository, title, author or number. Sort by the last
update to the PR. **Review files** opens the diff from this queue or a review
notification. **Unread review requests** opens filtered notifications.
Marking a notification read leaves the review request outstanding.

Pin a request to keep it first on its page. **Snooze until updated** moves
it to **Snoozed**. Refreshing returns it to **Active** when the source commit
or PR timestamp changes. If Crab cannot verify the commit, the request
stays visible in **Active**.
**Restore** returns it immediately. Pinning and snoozing replace each other.
They apply to this browser and account and leave notifications and reviewer
assignments unchanged.

### Explore a change

Expand **Change overview** below the PR description. The bar shows file
counts by path category. Select a category to narrow the list. A test file
can live alongside source files, so the grouping uses filenames as well as
folders. Select a path to open its diff, or **Review all files** to start
at the top. The overview uses the file list without loading file contents.

### Navigate a conversation

Search the loaded timeline by text, author or commit ID. Combine a search
with **Comments**, **Reviews**, **Decisions** or **Activity**. Decisions
shows approvals and requests for changes, including those on earlier commits.
**Latest** focuses the last visible match. Inline review threads have their
own navigation below the timeline.
Dates use your local time. Load earlier or newer activity to search another
window. Under **Review comments**, use **Next unresolved** and **Previous
unresolved** to cycle through loaded threads, including outdated comments.

Open **PR commands** with **Alt + Shift + P** outside an editor. Type to
filter, use the arrow keys and press **Enter**. **Esc** closes the palette.
On **Files changed**, **Review changes** opens the review form when available.
**Review merge requirements** jumps to the merge panel. Neither command
submits a review or merges the PR.

### Find the next step on a pull request

On open PRs, the status bar stays visible as you scroll. Select **Checks**
to inspect a failed run or **Conversations** to find unresolved threads.
If your approval counts toward a missing review, **Start review** opens
**Files changed**. Use **Review changes** there to submit your decision.

Select the status to jump to the merge requirements from any tab.
**Review merge** opens those controls. Check the target branch and merge
method before confirming. Public read-only views omit this bar.

### Inspect checks and confirm a merge

**Checks** shows failed and waiting requirements first. With three or more
requirements, use **Show passed** to reveal the rest. A status and a check
run with the same required name count as one requirement. Both reports
must pass.

The run list prioritizes current required runs on the displayed page.
**Failed** includes unsuccessful attempts, even when a later run passed.
Use **Active** for queued and running jobs. Search filters the list while
keeping the selected log open. **Jump to failed step** reveals its log.

1. Choose **Review merge** and verify both branch names and commit IDs.
   Use **Inspect commits** for the latest five commits or **Review diff**
   for the full comparison.
2. Open **Compare methods** to see examples of how each enabled strategy
   affects history. Fast-forward requires the source to include the target
   commit. If the branches conflict, resolve the files before merging.
3. Select the merge action and check the target. For a merge commit or
   squash, edit the message up to 256 characters. **Reset message** restores
   the default. Cancel keeps your draft for that method while the PR stays open.
4. Choose **Confirm merge**. If publication is pending, check the recorded
   commit IDs before retrying the original request.
5. After the merge, use **View commit**, **Copy commit SHA** or
   **Review merged files** to verify what landed.

### Follow the merge queue

Open **Pull requests → Merge queue** and choose a target branch. **View queue**
on a queued PR selects that branch and highlights the PR on its page.
The first page shows merge positions. Stage counts describe the current page.

- Open **Inspect checks** on one candidate to see its base, head and required
  results. A passing candidate waits for the entries ahead of it. **Candidate
  checks** opens the full report.
- The first page refreshes every 15 seconds while visible and nonempty.
  **Pause updates** stops polling. Use **Refresh queue** on any page.
- Open a row’s actions to remove an entry or, as an admin, move it to the
  front. Confirm the PR and target branch. Changing the order can require
  new candidates and fresh checks. If the response is lost, choose **Retry
  move to front** in the same dialog to recover the original result.

### Resolve merge conflicts

For a pull request from a fork, you need read access upstream and write access
on the fork to resolve conflicts. Merging upstream requires separate permission.

1. In **Conversation**, choose **Resolve conflicts**. Check the branch names
   and commit IDs. This merges the entire base into the pull request head.
2. Use **Previous conflict** and **Next conflict** to move through a file.
   **Keep head** takes the pull request lines, **Keep base** takes the target
   branch lines and **Keep both** puts head lines first. You can also edit the
   text directly. Remove the marker lines before continuing.
3. Choose **Mark as resolved** to move to the next file. You can revisit a
   file and undo a choice. Editing a resolved file requires marking it again.
   Closing the dialog keeps edits in memory while you stay on this comparison.
4. Choose **Commit merge** or create a branch and update the pull request.
   A protected head may require a new branch. Check the new head and review
   the diff and checks on the still-open pull request.

If the reply is lost, choose **Retry commit** to recover the same submission.
If a branch moved, copy any edits you want to keep before refreshing.
Use Git for conflicts outside the [browser limits](../../../crates/crab-server/docs/collaboration.md#update-the-head-branch-from-the-base).

### Follow a stack

1. Open a PR from `docs` into `main`. Push a branch called `guide` that
   builds on `docs`.
2. On the first PR, choose **View stack** → **Add to stack**. Check that
   the base is `docs`, then choose `guide` as the compare branch. A saved
   creation draft keeps its original branches.
3. Review the diff and create the PR. The new PR opens with **Current**
   beside its title in the stack and **After #** pointing to its parent.

**Add to stack** targets the current PR’s local source branch. A PR from
a fork can build on a local PR, but its branch cannot serve as a local base.

When the results page contains related PRs, choose **Stacks** to see only
those groups, **Tree** to include standalone PRs or **List** to restore the
original sort. The browser remembers your choice. Select a group's PR count
to fold it. Bulk selection and **J** / **K** follow visible rows.

**Review stack** opens the first listed PR’s **Files changed** tab. The
[stack switcher](../src/features/pull-requests/stack-switcher.tsx) shows
your position in review order, starting with the parent. Use **Shift + J**
for the next PR or **Shift + K** for the previous one. The review tab stays
open. On branching stacks, check the guides and target branch to see which
PR each change depends on. **View stack** opens the full overview.

Check and review badges describe the source commit. To check merge
requirements, use the eye button to preview one PR. **Files** opens its
diff directly. Public read-only views omit the merge preview.

The [tree](../src/features/pull-requests/stack-tree.tsx) matches target
branches of open PRs to unique local source branches. Cycles and
ambiguous parent links are omitted. PR details search beyond the list
page in up to four batches of 50 results. A partial stack means the search
hit a limit. See the [navigation tests](../tests/browser/pulls/stack.e2e.ts).

On a PR, **After #** identifies the immediate parent. Expand or collapse
its dependents with the arrow. **Check readiness** loads requirements for up
to four related PRs per click, including folded branches. **Needs attention**
shows issues such as drafts and failed checks with their parent paths.
Clear the filter to restore your folds.

The snapshot does not poll. **Refresh stack** reloads the tree and clears
related PR checks. Open each PR to verify conflicts and the target branch.
While viewing the stack, use **Merge order** to review the root first.
Merging a child directly updates its target branch.

### Merge a stack

1. Merge `docs` into `main`. Choose **Delete branch** and confirm that
   `guide` will move to `main`, or wait for automatic branch deletion.
2. If you keep `docs`, use **Change base** on the child PR to select `main`.
   **Merge into docs anyway** updates only `docs`.
3. Check the target on the child PR. If the merge panel lists conflicting
   files, choose **Resolve conflicts** or resolve them in Git and push the
   updated branch. Binary and structural conflicts require Git.
4. If the branch needs updating, use **Review rebase** in the stack on the
   Conversation tab, or **Branch update options → Update with rebase**.
   Verify both commits before confirming. Rebasing rewrites only the selected
   branch. Review its new diff and checks, then update dependents in order.
5. Merge the child and verify its changes on `main`. Follow the dependent
   PR links in the merge result to continue through the stack.

### Review changes

In **Files changed**, choose **Focus mode** to review one file at a time.
**Mark viewed & next** saves your progress before advancing. Select
**Unviewed** or **Viewed** above the file tree to narrow the list. You can
also filter by path. A changed revision of a file needs review again.

Select **added**, **modified** or **deleted** above the tree to filter by
change type. **Modified** includes file type and executable-bit changes.
Use the filter beside the search box to select one or more
file types or limit the list to files with open conversations. When the
thread list is partial, only loaded conversations count. **Clear filters**
restores the current comparison.

In a file with several edits, open the edit count to jump to a changed
line or use the adjacent arrows. Deletions show the old line number.
**Diff settings → Wrap long lines** keeps long code visible in either
layout. The browser remembers this setting for the PR.

Use **J** and **K** for the next and previous visible files. **U** skips
to the next unviewed file. Shortcuts pause while you type. The green and red
line counts reflect the displayed diff, including the whitespace setting.

Select the open conversation count on a file to jump to its first loaded
open thread. Use the arrows in the toolbar to navigate across files.
Select a line and choose **Add to review** to save private feedback.
**Review changes** shows the current progress and pending comments before
you submit.

#### Compare assets

In a mixed PR, select **Assets** to filter the file tree and diffs. Open
**Compare** for both revisions or **Preview** for an added or deleted file.
The revision links open the original files. Previews request missing bytes
on demand, up to 50 MiB per revision, including Git LFS and Crab payloads.
Returning to an open repository tab reuses the loaded preview for the same
file and revisions. Closing the preview releases it.

- **Images** — compare side by side at fit or actual size. Drag the **Swipe**
  divider or use its arrow keys. Adjust **Overlay** opacity to check alignment.
  **Difference** shows matching displayed colors in black after fitting both
  images against white. It does not compare the underlying bytes.
- **PDFs** — page and zoom each revision independently.
- **Audio and video** — play one revision, then use **Sync** to pause both at
  that time, limited by the shorter clip. Playback depends on browser codecs.

#### Review follow-up changes

On an open PR, use the range controls in **Files changed**.

- **Since my last review** compares your latest submitted review with the
  current head. Use **Check older reviews** to search earlier pages of 50.
- **Since last visit** uses the previous distinct head you opened in this
  browser, saved locally per account and PR. Refreshing keeps the same range.
- **Compare revisions** compares two commits directly. Choose the selected
  commit’s first parent as the starting point to isolate one commit.

These comparisons are read-only. Open a linked discussion to see its context.
After a history rewrite, the comparison can include base branch changes.
If an earlier commit is unavailable, choose **All changes**.

**Resume review** opens unviewed, updated files in the current PR diff.
**Review updated files** includes files already viewed. Comments and viewed
marks use the current PR. A submitted review covers the entire PR.

#### Review permissions and code owners

- Choose eligible people or teams in **Reviewers**. Team rows show pending
  requests or link to reviews. Both kinds use the same inbox.
- Enable owner approval under **Settings → Branches**. Ready pull requests
  request matching owners and notify them. The sidebar marks automatic requests.
- Check pending approvals and the base commit's CODEOWNERS in the merge panel.
  **Files changed** shows matching rules. On a file, **Code owners** uses
  the displayed commit.

[Review threads](../src/features/pull-requests/reviews/threads.tsx) keep one
draft per selected line range. Only Cancel or successful posting removes it.
Hidden panels pause reads and close menus. Editors and writes remain mounted
until the discussion closes.

[Rollups](../src/features/pull-requests/rollups/) use native counts and the
captured source commit without per-row requests. They summarize checks and
reviews. The merge panel determines eligibility.

## Notifications

The bell highlights unread mentions. Open the discussion or mark it read.
Group-backed repositories require a current SSO grant. Administrators and
organization owners configure aliases under **Settings → Team mentions**.

**Manage filters** saves repository, organization, reason, type and author
across sessions under current access. Clear one chip to keep other filters.
**Clear filters** keeps the inbox state. Sidebar navigation wraps on phones.

## Markdown rendering

Use Streamdown 2.8.1 with the shared [Highlights backend](browsing.md#compare-or-edit-files).
Static mode preserves unfinished syntax. Sanitize HTML, keep details, alerts,
scoped references and relative paths, and show external images as links.

- Load `@streamdown/mermaid` and Mermaid only for diagrams. Match the active theme.
- Preserve the plugin's `shiki` spelling in names and dark CSS variables.
  Highlights handles tokenization.
- Use one code surface with language and copy controls, bordered table cells,
  checkboxes and alert bars. Streamdown owns typography and footnotes.
- Keep a stable Write/Preview header and minimum height. Use 1rem padding
  in embedded previews and the wider page gutter in full file previews.

[Back to the UI README](../README.md)
