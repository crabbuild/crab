# Navigate a desktop workspace

New repositories open in **Files → Explorer**. Returning to a repository
restores its saved view. Open **Git → Changes** to stage, review and commit.

In Explorer, click **Show revision and filters** at the right of the toolbar
to choose a branch or tag, filter paths, or show only tracked or untracked files.
The same panel contains the file and folder creation, refresh and collapse
buttons. Hiding the panel keeps your choices active. Hover over the dotted
sliders button to see which revision or filters are in effect.

Drag the empty space on either side of the repository name to move the window.
Click the name for Overview. Use the adjacent arrow to switch repositories.
**Cmd/Ctrl+Shift+B** toggles the sidebar. Open **Settings →
Diagnostics** at the bottom of the rail for Health & Diagnostics.

| Rail entry | Find |
| --- | --- |
| Files | Explorer and Search. Markdown has one Edit/Preview switch. |
| Git | Changes, History, Branches, Worktrees, Stashes and Pull Requests when a forge is available |
| Large Files | Track & Stage, Storage Map, Hydrate and Datasets |
| Data Workflows | Workflow files, the stage graph, status, queue and results |
| SSH Connections | Remote workspaces when enabled |
| Terminal | Full-page sessions, also available from the title bar |

Branches and Worktrees keep separate sidebars and selections. Forge discovery
probes Git network remotes only. Local, file and object-store URLs skip it.

## Crab Mini and Quick Terminal

Open **Crab Mini** from the title bar or tray. Type two or more characters
to search loaded file paths, local branches and the latest 40 local commits.
Use ↑/↓ and Enter to open a result. Pull, push and large hydration jobs ask for confirmation.

Under **Settings → General**, enable global shortcuts to use **Cmd/Ctrl+Shift+Space**
for Mini and **Ctrl+Alt+J** for Quick Terminal. The title bar remains available
if the desktop environment reserves a shortcut or lacks a tray.

Quick Terminal uses the current window and sessions. Toggle it again to
restore the workspace or hide it if summoned from another app. SSH terminals
require tmux on the remote host. Enable **Keep Crab in the tray** to keep the
app and sessions running when closing the workspace. Use **Quit Crab** to exit.

## Use a second window

Drag a file, diff or terminal tab outside Crab. You can also right-click a file
or diff tab and choose **Open in new window**, or use the arrow on a terminal
tab. The original tab stays open.

- File previews show saved content. Edit and save in the workspace.
- Local and SSH terminals share the original session and its dimensions.
  Commands entered in either window run in that session. Closing the second
  window leaves the session running.
- Open **Worktree changes** from the local status bar to review files beside
  another checkout. Choose **Refresh changes** after editing.
- In **Activity**, use the arrow to monitor transfers. Cancel or retry from
  the main window.

## Run CLI agents in parallel

1. Open a local checkout and select **Git → Worktrees → New worktree with agent**.
2. Name a new branch and select an installed CLI, a preset or a shell.
3. Check the sibling path and choose **Create and launch**. Repeat from the
   original checkout for another task. Large files stay as pointers.
4. Switch sessions in Mini or the tray. Review edits in **Git → Changes**.
   Stop the CLI and save any work before removing a checkout from **Worktrees**.

Worktrees separate files and indexes but share Git history and user permissions.

## Preview a push or checkout

In a local repository, choose **Push** or **Checkout**. Review commits,
changed paths, large objects, estimated Git bytes and pointer content before
confirming. Checkout also checks for conflicts with local edits and compares
the estimate with free disk space. Cancel leaves the checkout and remote alone.

Estimates use local tracking refs. Fetch first for a current comparison.
Missing objects, compression, cached content and deduplication can change the
transfer size. The preview shows up to 20 commits and 100 paths and inspects
up to 50,000 objects and 2,048 small blobs for pointers. If a reviewed ref moves, review again.

## Recover tracked changes

1. Open **Recovery** in the local status bar. Choose a checkpoint or select
   **Save checkpoint** after the first commit.
2. Compare it with the working tree or another checkpoint. **Preview in new
   worktree** opens a detached sibling checkout with large files as pointers.
3. **Restore file** replaces one working copy and leaves the index intact.
   **Recover as branch** creates a branch at the saved commit.

Crab retains the latest 30 checkpoints per worktree in local Git refs under
`refs/worktree/crab-recovery/`. Desktop saves tracked changes before checkout,
pull, merge, rebase, discard, restore and CLI preset launches. Deleting a
branch saves its tip. During a merge conflict, launching a preset saves the
tracked working files with their conflict markers and leaves the index unresolved.
Untracked files, unsaved editor buffers and commands
typed directly into a shell are outside automatic recovery. A mirror push
can include private refs. Review them before mirroring.

## Keep files offline

Open **Offline files** in the local status bar, pin files or folders and
select **Save offline settings**. Check **Activity** for transfers. Pins apply
to the active worktree and resume after wake or reconnection. Downloads pause
on offline connections and when the OS reports a metered or constrained route.

The budget covers hydrated content in this worktree. Zero means unlimited.
When space is tight, raise the budget, unpin files or opt in to freeing space.
Crab replaces the largest eligible unpinned files with pointers first and
verifies content before replacement. Modified files are skipped. Unpinning
alone does not delete local content.

## Open committed files in another app

1. Open a local checkout and select **On-demand mounts** in the status bar.
2. Choose an empty folder outside a repository. On Windows, enter an unused
   drive letter such as `Z:`. The bundled helper needs a system NFS client.
3. Leave **Mount revision** at `HEAD` for the current branch, or enter a
   branch name. Select **Mount read-only**, then **Reveal**.
4. Open a file from that location. You should see the committed version
   even when the working copy has edits. Reads can fetch remote content.
5. Choose **Refresh** to pick up commits or **Switch ref** to view another
   branch. Close files in other apps and choose **Unmount** when finished.

The mount stays active after closing Desktop. Reopen **On-demand mounts**
in the same repository to manage it. The working copy stays unchanged.

## Review changes before committing

Open **Git → Changes → Zones**. A partially staged file appears twice.
Select **Staged for Commit** to review what the next commit includes or
**Working Changes** to review edits still on disk. Switch sides above the
diff. Unstaging a hunk keeps your working copy intact. Crab and LFS
pointers use whole-file actions. If notebook output stripping is enabled,
stage the whole notebook or disable stripping before committing a partial
edit. This keeps unstaged cells out of the commit.

## Inspect large files

Open **Large Files → Storage Map** to identify Crab/Xet and Git LFS files
before configuring storage. In **Hydrate → Custom**, filter by path,
storage and local state. **Select visible** affects displayed rows only.
Changing filters keeps earlier selections. Review the count and bytes or
choose **Clear all** before starting a transfer.

## Crab Server as a Git remote

Desktop works in a local checkout. Open an existing folder or choose **Clone
Repository → Crab Server**, paste the HTTPS Git URL, and choose a local
destination. The clone opens in **Files**. Use **Git → Changes** to commit,
fetch, pull and push. Repository administration, reviews, projects and datasets
stay on the server website.

For private Git access, choose **Sign in for Git** and **Authorize Git**.
Confirm the device code in your browser. Use **Settings → Integrations →
Crab Server** to sign in for an existing checkout or check the active
[Crab CLI account](https://crab.build/docs/cli/reference/crab-auth).
Desktop supplies credentials per Git command for matching HTTPS hosts.
Signing out removes local CLI accounts and the CLI’s Git helper for that host.

No separate Git or Git LFS install is needed. Desktop supplies the clean
and smudge filters to its Git processes without changing your global Git
configuration. Git LFS can install hooks in a checkout. If you also use
that checkout outside Desktop, your external Git client needs Git LFS on its PATH.

With an active account, choose the pointer option at clone time to defer downloads. Use
**Hydrate** on selected files or **Crab: Hydrate All** in the command palette.
Desktop downloads missing LFS objects from the signed-in HTTPS `origin` and
verifies the bytes before replacing pointers. **Dehydrate** restores a
committed pointer after checking the working file and its recoverable copy.
The Git LFS cache stays on disk.

**Crab Storage** connects directly to an object store. Choose it for serverless
remotes such as `crab://bucket/repository`.

## Terminal

Use the arrow beside **Terminal** to launch installed CLIs such as Claude Code
and Codex in the current checkout. Choose **Review checkout in Crab** to
ask the CLI to review changes and open the diff list. See the [terminal
guide](guides/terminal.md#review-a-checkout-with-an-agent) for agent commands,
live status labels and session recovery. You can also [delegate a background task](guides/terminal.md#delegate-a-background-task) in a separate Git worktree.

Press Ctrl+Backtick to return to the previous view or reopen Terminal.
Sessions stay alive across navigation.
The app profile keeps logs, scrollback and layouts isolated by repository.

Before opening a terminal, Crab checks the durable daemon's recorded runtime. If
that runtime has been removed, a daemon advertising guarded idle shutdown is
replaced only when it owns no terminals. Running terminals and older v2 daemons
without that capability are preserved.

Older daemons need one explicit shutdown after their terminals finish;
subsequent daemons support automatic idle recovery.

## Organize repositories

The repository toolbar orders Open Repository, Open Workspace, Clone Repository,
then More actions. Filter repositories by name or path; Escape clears the
filter. Each workspace has a single actions menu for dashboard, clone, refresh,
settings, and close. Pin repositories from their row or context menu.

Pinned repositories appear first, followed by five recent repositories and the
alphabetical remainder; worktrees stay nested. Workspace collapse, recent
access, pins, and sidebar scroll survive restarts. Changed-file badges are
neutral counts; errors retain error color.

Repository-local desktop state lives under `.crab/desktop/` at Git's worktree
root, including when opening a subdirectory. Its scoped ignore file keeps
generated state out of Git changes; existing tracked files and ignore rules remain.

## File comparisons

Use the file comparison selector for HEAD → Working tree, Index → Working tree,
or HEAD → Index. History compares a commit with its first parent; an initial
commit compares with an empty tree. Selected comparisons keep their version
selector through native recovery and refresh their content after the repository
reopens.

### Compare dataset metadata

In Changes or commit history, select **Compare metadata** on a supported file.
The table lists changed fields. A dash means the field is absent on that side.

| Format | Compared fields |
| --- | --- |
| Parquet | Columns, types, nullability, order, row counts, writer and first row group statistics |
| SafeTensors | Tensor names, shapes, types, parameter count and model metadata |
| NumPy NPY and NPZ | Array names, shapes and types, plus NPY storage order |
| JSON up to 1 MiB | Metadata fields by path |

Metadata equality does not guarantee identical rows or weights. Use the
[notebook comparison](#compare-notebooks) for cell changes. Comparing metadata
can fetch remote ranges. Each side has a 128 MiB preview read budget and a
4 MiB metadata limit. A storage provider can require a full object to verify
a range. Cancel an active comparison to stop further reads.

### What if you type while a save is running?

```mermaid
sequenceDiagram
    participant View as Editor
    participant Buffer as Shared buffer
    participant Writer as File writer
    View->>Buffer: Edit version A
    Buffer->>Writer: Save A
    View->>Buffer: Edit version B
    Writer-->>Buffer: A saved
    Buffer->>Writer: Save B
    Writer-->>Buffer: B saved
```

A late acknowledgement for A must leave B pending. The
[buffer tests](../tests/file-buffer-store.spec.ts) exercise this with
two views sharing one writer.

Clean local text/Markdown buffers refresh too; pending edits remain visible
until saving finishes. Local save failures retain the buffer and offer **Retry
saving**. Quit offers **Keep editing** or **Discard edits** while edits are
pending. Discarding drops unsent edits; Crab waits for admitted local saves and
their failure cleanup before exiting.

SSH document reads and saves retain the caller's native session. A replacement
blocks stale saves, preserves pending input, and lets the observed new runtime
retry the editor buffer.

## Preview notebooks and media

Notebook previews recapture after repository services recover and offer **Retry
notebook** after a read failure. HTML/SVG outputs render in isolated static
documents; scripts and automatic external resource loads are disabled.
Audio/video restore position, volume, mute, playback rate and paused/playing
intent after reader replacement.

If automatic playback is denied, the recovered controls remain available for
manual Play.

## Run a notebook

Notebook execution uses a selected local Python environment with Jupyter Client.
Run All waits for each cell to finish and stops on failure. Live outputs and
kernel variables survive tab changes and native-reader repair; interrupt,
restart and busy disconnect/Quit join the existing kernel owner. Runtime
discovery and optional installation use that Python environment asynchronously.

Background outputs remain attached to the current cell after it becomes idle;
rerunning that cell retires the old route. Cancel stops pending environment
preparation or kernel readiness/restart and joins process cleanup before retry.
Fresh-environment installation has packaged macOS proof.

To run a notebook on Jupyter Server, check the local Python runtime, enter the
server base URL with its token, and select **Connect to server**. Enter a kernel
name or use the server default. Cells run in the server environment, where their
input files must be accessible.

Use HTTPS for a network server or HTTP for a loopback server.

Installer failure/retry, abrupt kernel recovery, remote network loss, output
budgets and captured SQL-query recovery remain tracked in the acceptance matrix
below.

## Compare notebooks

Notebook comparisons show source, outputs, cell details and notebook metadata.
Show unchanged cells to inspect them, and use the page controls to reach any
cell or long text/output page. Outputs are displayed as text; comparison does
not execute notebook code. Cancel stops the current read or comparison, and
Retry starts it again.

Read and parse failures stay visible.

Structured notebook comparison supports nbformat 4, with a 16 MiB combined
input limit and 100,000 combined cells. A file beyond either limit reports an
error instead of comparing truncated content. Open or materialize the files to
inspect their complete content. Other format and transfer qualification remains
tracked in [the large-file acceptance matrix](large-file-support.md).

## Data workflows

Open a `crab.yaml` or `*.workflow.yaml` file in the sidebar. The
`crab-workflow` parser builds the graph, handles templates and converts DVC.
The bundled CLI owns status, queues and execution.

| Action | Behavior |
| --- | --- |
| **Dependencies → Use a workflow output** | Select a specific input from this workflow or another file. Dragging a connection from a stage with multiple outputs also offers a choice. |
| **Arrange**, **Fit**, **Find stage** | Preserve dependency layers, show the graph or zoom to a stage. New nodes avoid manual positions. |
| **Edit YAML** | Edit axes and advanced settings in the working tree, including invalid definitions. |
| Save visually | Preserve defaults, policies, named groups and output metadata. Validate before atomic replacement. Failure leaves the original intact. |
| **Run All** or **Run Stage** | Run expanded stage names. Templates aggregate executions and report skips separately. |
| **Status** | Check which stages are outdated and rerun them. |
| **Output** | Show stage events, command logs and errors, including failures before stage start. Keep structured stdout separate from stderr. |
| Cancel | Reserve the ID before dispatch. **Stopping** stays visible until the process owner confirms cleanup with a terminal response. |

Switching to Git in the same repository saves pending graph edits and
keeps a running workflow attached. Return to **Data Workflows** for the
output or to retry a failed save.

Dependencies follow artifact paths and working directories. Foreach and matrix
templates remain editable source nodes. The parser expands edges and counts.

[Back to Crab Desktop](../README.md)
