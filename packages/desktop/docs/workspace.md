# Navigate a desktop workspace

Click the repository name for its Overview. Use the adjacent arrow to switch
repositories. Settings stays at the bottom of the rail.

| Rail entry | Find |
| --- | --- |
| Chat | Agent tasks and the Skills library |
| Files | Explorer and Search. Markdown has one Edit/Preview switch. |
| Git | Changes, History, Branches, Worktrees and Pull Requests when a forge is available |
| Large Files | Datasets, including read-only inspection before storage setup |
| Data Workflows | Workflow files and the stage graph |
| SSH Connections | Remote workspaces when enabled |
| Terminal | Full-page sessions, also available from the title bar |

Branches and Worktrees keep separate sidebars and selections. Forge discovery
probes Git network remotes only. Local, file and object-store URLs skip it.

## Skills

Create a Markdown skill in Chat or install a GitHub file, folder, raw URL or
`owner/repo/path/to/SKILL.md` on main. New skills open for review.

- **Agent folders** lists detected paths. **Scan again** repeats discovery.
  Check installation and sign-in separately.
- **Sync skills** retries links and preserves existing non-link folders.
- **Available in Crab chat** controls the picker independently. External
  skills require explicit import.
- Open **Settings → Diagnostics** for Health & Diagnostics.

## Terminal

Press Ctrl+Backtick to return to the previous view or reopen Terminal.
Sessions stay alive across navigation. Agent terminals belong to their tasks.
The app profile keeps logs, scrollback and layouts isolated by repository or task.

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
| **Arrange**, **Fit**, **Find stage** | Preserve dependency layers, show the graph or zoom to a stage. New nodes avoid manual positions. |
| **Edit YAML** | Edit axes and advanced settings in the working tree, including invalid definitions. |
| Save visually | Preserve defaults, policies, named groups and output metadata. Validate before atomic replacement. Failure leaves the original intact. |
| **Run All** or **Run Stage** | Run expanded stage names. Templates aggregate executions and report skips separately. |
| **Output** | Show stage events, command logs and errors, including failures before stage start. Keep structured stdout separate from stderr. |
| Cancel | Reserve the ID before dispatch. **Stopping** stays visible until the process owner confirms cleanup with a terminal response. |

Dependencies follow artifact paths and working directories. Foreach and matrix
templates remain editable source nodes. The parser expands edges and counts.

[Back to Crab Desktop](../README.md)
