# Terminal View

The Terminal view provides a full-featured terminal emulator built on
libghostty-vt with canvas rendering, shell integration, split
panes, and deep integration with the Crab workflow.

## Accessing the Terminal

- Choose **Terminal** in the activity bar for the full page.
- In a local editor, use the terminal icon on the tab strip or press Ctrl+Backtick to toggle the bottom panel. Drag its top edge or focus the separator and press the arrow keys to resize it. Maximize, restore or hide the panel without restarting the shell.
- In the local Explorer, right-click a folder or file and choose **Open Terminal Here**. A new tab starts in that folder or the file’s containing folder.

### Set up managed chat

**New Agent** and **Ask Agent** use the [Agent Client Protocol](https://agentclientprotocol.com/get-started/agents) (ACP v1 over stdio) from the first prompt. Install and authenticate the agent and its adapter. Desktop checks for executables on your PATH without running them.

| Agent | ACP command |
| --- | --- |
| Codex | `codex-acp` |
| Claude Code | `claude-agent-acp` |
| Antigravity | `agy acp --process-per-session` |
| OpenCode | `opencode acp` |
| Pi | `pi-acp` |

For a different installation, set `acpPath` and an optional `acpArgs` array under the provider in `orchestratorAgentConfigs` in your user settings. Use a trusted executable. Windows requires a native executable. Native presets keep their own `binaryPath` and `extraArgs`.

Choose **Session details** beside the agent name to inspect the mode, settings, commands and token usage the agent reported. The follow-up model and effort menus use session choices when available. Use **Model → Refresh from adapter** for current choices. This starts a temporary session outside the checkout, can contact the provider and sends no task. Refresh after changing models to check available effort levels.

Desktop displays plans, notices, tool results, subagent activity and context compaction. Small inline images and audio can be previewed. Resource links stay inert. Desktop omits private thoughts, prompt echoes and raw tool payloads. The adapter manages its own filesystem and shell access. Desktop does not advertise ACP filesystem, terminal, sign-in or browser-based elicitation services.

Expand a group of completed reads, searches, fetches or commands to inspect individual calls. Select a tool to see reported locations, copy text output or review an inline diff. A failed call shows a diagnostic when available. **Unfinished** means the run ended without a final tool status. Large results may be shortened. Use **Changes** to verify the actual checkout.

While a tool waits for approval, its request replaces the reply box. Review the action and any reported paths before choosing an option. **Persistent** marks a decision the agent can reuse. **Cancel** dismisses the request without granting access.

Without an adapter, use **Terminal presets** to launch the CLI interactively. The `crab agent` command family still uses the CLI directly.

### Run an agent while editing

1. Open a local repository. Choose the robot icon in the title bar or **New Agent** in Terminal. In the editor, select text and press Cmd+L (Ctrl+L on Windows and Linux) to ask about it. With an empty selection the editor shares the current buffer, including unsaved edits.
2. Type `@` for files, symbols or changes. Use the arrows and Enter to attach a result, Escape to cancel or `@@` for a literal `@`. You can also drag in a text file or Explorer row.
3. Choose a template or enter up to 600 characters per task. Attach up to 32 items totaling 512 KiB including JSON. The token estimate assumes four characters per token.
4. Choose **Review launch**. Check the task, destination and snapshots before confirming. New sessions start in a sibling worktree at HEAD. Uncommitted edits stay in the original checkout.
5. Choose **Changes** in the task header or **Review** in the file list. The conversation stays open on the left. Select a file to see its diff, then choose **Follow up** to attach it to the same run.

For a single task, the terminal panel shows your prompt while Desktop prepares the checkout. **Working** means the agent process has started. **Cancel launch** restores your draft. If checkout is already underway, Desktop waits for it to finish and shows the retained worktree path.

To send future tasks and follow-ups directly, select **Skip confirmation** before confirming. This applies to the selected provider in this local repository, including attached snapshots. Clear the checkbox in **Run options** to restore review. Messages to running agents still require confirmation. Provider permissions stay the same.

### Review files alongside chat

Drag either divider or focus it and use the arrow keys. Desktop remembers the layout. In narrow windows the file list moves below the preview.

Filter by path and press Enter to open the first match. **Diff** compares working files with HEAD or committed files with the starting revision. **File** shows read-only text up to 1 MiB, using the earlier version for deleted files. **Mark viewed** tracks working and committed versions separately. The marker clears when the file changes.

### Continue a conversation

Type in the chat box below the conversation. Press **Enter** to review or send and **Shift+Enter** for a new line. Type **@** or choose **Attach context** for files, symbols, changes and saved collections. You can also drop a file into the box.

Expand a tool card to inspect reported locations, output or edits. An agent can ask for permission in chat even when launch confirmation is off. Review each request before choosing an action.

An agent can ask a question with text, numeric, yes/no or choice fields. Review your answers before sending them. Never enter secrets. You can decline or cancel. Desktop declines unsupported forms, including those requiring custom patterns or formats.

During a managed run, choose how to deliver a message in the reply box.

| Delivery | Behavior |
| --- | --- |
| **Queue after turn** | Send in order on this connection after the current prompt finishes. Stopping or losing the connection drops pending messages and marks them unsent. |
| **Interrupt and send** | Cancel the active prompt and wait for it to stop before sending the next one. |
| **Steer now** | Send a hint during the current prompt. Available when the adapter advertises steering. |
| **Send to inbox** | Wait for the agent to check its Crab inbox. |

Choose **Stop agent** to cancel the run. Stopping does not undo edits. Check **Changes** before retrying. If a connection drops, Desktop keeps the last known session ID and reconnects on your next follow-up. Desktop never resends an interrupted prompt automatically.

After the run finishes, choose **Model** and **Effort** for the next turn. **CLI default** clears the corresponding override. The provider stays the same. Desktop resumes the exact ACP session when the adapter supports loading or resuming it. Otherwise **Continue in worktree** starts a fresh conversation in that checkout. When the adapter does not advertise the requested model or effort setting, select **CLI default** and retry.

**Terminal output** shows the task log. **Show chat** returns to the conversation. These controls do not restart the agent. To take over in the provider’s interactive terminal, use its resume action after the task finishes.

Desktop keeps up to four idle adapter processes per terminal backend for two minutes. Reuse requires the same conversation, session, checkout, executable, arguments and launch environment. **Session details** shows reused connections, last reported background activity, token counts and cost when provided. **Compact context** prepares `/compact` for review when the adapter advertises that command.

By default the last eight turns stay in memory while the tab is open. To retain them, open **Session details → Save chat on this device** after an isolated run finishes. Completed follow-ups update the encrypted copy. Messages and tool results can include sensitive data. Saving requires an unlocked device keyring. Long replies and tool lists are bounded.

Choose **Agent runs → History → Open chat** with a local shell selected to restore a saved conversation. Opening it runs no task. **Delete saved chat** removes the local copy. Provider history and saved reports have their own retention settings.

### Choose a model and effort

Use the robot button below the task to choose an agent. The processor button opens **Model** and the gauge opens **Effort**. The sliders open **Run options**. **CLI default** leaves that setting to the provider. **Custom** accepts a model ID. Changing the model resets effort. Check both selections in the launch confirmation.

| Agent | Model choices | Effort |
| --- | --- | --- |
| Codex | Visible models in the local Codex cache | Reasoning levels listed for the model, when available |
| Claude Code | Versioned models, provider aliases or a custom ID | Claude effort |
| OpenCode | **Load models** or enter `provider/model` | Model variant for background tasks |
| Pi | **Load models** or enter `provider/model` | Thinking level, disabled for models listed without thinking |
| Antigravity | Custom model ID | Unavailable |

Desktop applies overrides through the adapter’s ACP session configuration before sending the prompt. For example, **Opus 5.5** requests `claude-opus-5-5`. An adapter may support different IDs or aliases. **CLI default** omits the override, including when resuming an existing session.

**Load models** calls the selected CLI, which may contact its providers. Access and effort support depend on your CLI version and account.

Desktop remembers selections separately for each agent while the repository is open. Parallel tasks share the selections. Existing sessions keep their own settings. Terminal presets under **Run options** use their own configuration.

### Choose what to share

| Action | Result |
| --- | --- |
| **Ask Agent** | Attach the selection and focus the task. Find this action and **Add to Agent Context** in the command palette. |
| Template icon below the task | Insert a template. Switching templates replaces the previous unedited template and keeps your added text. |
| Paperclip or Cmd/Ctrl+Alt+L in the editor | Collect snapshots in the tray. Expand it to check the session and attachments. Escape minimizes the composer. |
| **Context → Files** | Pick an open local repository. Suggestions can include related tests, imports, callers and recent edits. Check the local path for same-name repositories. Desktop uses distinct short labels in shared context. |
| **Context → Symbols** | Preview the definition before sharing. Without language server ranges, the editor estimates boundaries from source structure. |
| Select an attachment | Preview the snapshot. **Changed** means the source differs. Refresh to replace the snapshot, then check the range again. |
| **Context → Collections** | Save snapshots for reuse. A collection carries no reply destination or starting revision. |
| **New task** | Clear the instructions, attachments and destination. Drafts and collections stay in memory until the repository closes. |

Attach multiple commits from History, hunks from Changes, search results or the last 100 workflow log entries. Right-click code for diagnostics or the terminal for selected text and recent command output. Command output requires shell integration.

Check files, diffs and logs for secrets. Desktop requires confirmation for likely sensitive paths or content. Detection can miss secrets. Desktop writes approved snapshots to a private JSON file outside the checkout and removes copies older than 24 hours at startup and hourly. The selected CLI uses its own file permissions and provider retention rules.

### Follow up and compare runs

- Select a session to see its provider, branch, worktree and changed files. Queue a message for a running agent. For managed chat, open its tab to choose a delivery method. Pi CLI helpers can also accept immediate steering. For a finished task, resume the recorded session or continue in its worktree with a fresh session.
- **Retrieved** means the agent checked its inbox. **Context read** requires the agent to acknowledge that attachment request. Neither confirms the agent acted on it. Run completion is separate.
- **Parallel task** shares the snapshots with up to eight separately approved tasks in independent worktrees. Choose **Compare tasks** to review the latest group’s answers and file diffs side by side.
- In a PR, attach a comment or thread. **Address unresolved comments** checks GitHub for resolution status and starts at the PR head, which must be available locally. **Draft reply** waits for a successful final answer. Choose **Insert agent draft**, review the text and submit it yourself.

## Features

### Terminal Emulator

The WebView draws a canvas using Ghostty's WebAssembly terminal engine.
The terminal still launches local shells and configured CLI programs
including Claude Code and Codex. Use **Terminal presets** to choose a CLI.

- **Web links** — clickable URLs (Cmd+click)
- **Search** — find text in scrollback (`Cmd+F`)
- **Clipboard** — system clipboard integration
- **Serialization** — save/restore terminal state

### Split Panes

Create multiple terminal panes:
- **Horizontal split** — side-by-side terminals
- **Vertical split** — stacked terminals
- Resizable via drag handles
- Each pane runs an independent shell session

### Shell Detection

The terminal detects the user's login shell:
- Reads `$SHELL` environment variable
- Falls back to `/bin/zsh` (macOS) or `/bin/bash` (Linux)
- Inherits the user's shell configuration (`.zshrc`, `.bashrc`)

### CLI agents and custom commands

Open a local repository and choose the arrow beside **Terminal** in the top
bar. Under **Agent CLIs**, select **Claude Code → Launch Claude Code** or
**OpenAI Codex → Launch OpenAI Codex**. The new tab starts in that checkout.
Inside Terminal, the arrow beside **+** starts a preset in the current pane
and uses its tracked directory when available.

Install and sign in to each CLI separately. **Refresh CLI list** checks local
executables again. Existing executable overrides, additional arguments,
environment variables and disabled entries apply to these launches. Each CLI
runs interactively in its shell and controls its own permissions and network
access. Use the CLI's own resume options to continue an earlier conversation.

Use **Add custom command** for other tools, shell aliases, or a specific set
of flags. Custom commands, working directories and environment variables are
saved locally in plain text. Keep credentials in the CLI's own credential store.

### Review a checkout with an agent

1. Open a local repository. From the arrow beside **Terminal**, select **OpenAI Codex**, **Claude Code**, **Antigravity**, **OpenCode** or **Pi**, then **Review checkout in Crab**.
2. Leave that tab selected. The prompt asks the CLI to review staged and unstaged changes, including Crab/Xet and LFS tracking, without editing or publishing. The CLI controls permissions and what it sends to its provider.
3. When the CLI requests **Changes**, inspect the diff in Desktop. Press Ctrl+Backtick to return to its terminal.

For a preset review, open the agent dropdown on a commit, worktree comparison, pull request or file diff. Select lines first to focus the question. Desktop passes the selection as repository metadata. The CLI can read local files with its own permissions.

Choose **Ask Agent → Run options → Agent terminal presets → Work in isolated worktree** to start a background task at the selected revision. Fetch a missing PR head first. Review the exact patch before sharing uncommitted changes. A staged review copies only staged changes. A working file review includes the file’s changes since HEAD. Stage new files first. Only tracked text patches up to 64 KiB can be copied.

Run `crab agent --help` in a local Crab Desktop terminal to see all commands. The bundled CLI requires a live Desktop session. The standalone CLI omits `crab agent`.

For another CLI, try asking “Run `crab agent --skill`, check which model files use LFS, then run `crab agent show large-files`.”

| Command | Result |
| --- | --- |
| `crab agent api` | Read a [v1 orchestration request](terminal-api.md) from stdin. Use `{"method":"schema"}` to discover methods. |
| `crab agent --skill` | Print Git and Crab instructions for an agent. |
| `crab agent schema --json` | List syntax, result shapes, scope and approval requirements. Use `crab agent help changes --json` for one command. Bridge request errors include a code, message and retry flag on stderr. |
| `crab agent capabilities --json` | Check the bridge version, installed helper CLIs, worktree and daemon availability, supported operations and confirmation requirements. |
| `crab agent context --diff` | Read the requested comparison, path, refs and selected line range when available. |
| `crab agent context --pr` | Read selected pull request metadata and up to 100 paths. Use `show pr 42` to open a verified pull request. |
| `crab agent context` | Print JSON with the owning checkout and current directory. They can differ after `cd`. |
| `crab agent context --repo` | Read the owning branch, HEAD, change count, worktrees and this terminal’s helpers. Use `--selection` for selected items, `--changes` for Git status, `--storage` for pointer counts or `--workflows` for workflow paths. |
| `crab agent conflicts` | List unresolved paths. Append `--file <path>` to check the available merge sides. Use `show conflicts` to review them. |
| `crab agent storage inspect <path>` | Check file kind, pointer and hydration state. Use `storage changes` for modified tracked pointers. |
| `crab agent storage compare <path>` | Compare HEAD, index and local content, including LFS and Crab/Xet pointer identifiers, sizes and hydration. Transfer bytes remain unknown. |
| `crab agent storage estimate [path]` | Total logical bytes eligible for hydration. Network transfer depends on caching and deduplication. No files are downloaded. |
| `crab agent show large-files --path <path>` | Focus a tracked pointer in Storage Map. |
| `crab agent show changes` | Request a view. Other choices are `history`, `branches`, `worktrees` and `large-files`. |
| `crab agent show file <path>` | Open a repository-relative file. |
| `crab agent show commit <sha>` | Select a commit by full SHA in the timeline. |
| `crab agent show workflow [path [--stage <name>]]` | Open the workflow builder, optionally at a listed workflow and stage. |
| `crab agent workflow list` | Discover workflow files in this repository. |
| `crab agent workflow validate <path>` | Check the saved definition. Use `graph` for dependencies or `status` for stage freshness. |
| `crab agent workflow explain <path>` | Inspect saved stage inputs, outputs, graph and validation. |
| `crab agent workflow run <path> [--stage <name>] [--agent <name-or-id>]` | Inspect commands and confirm execution in the current checkout or a finished isolated worktree. Workflows can write files and access the network. |
| `crab agent checks <name-or-id> [--failed]` | Check recent workflow results against the agent checkout. Append `--failed` to list only failures. |
| `crab agent workflow runs` | List up to eight recent builder and terminal runs in the active repository. |
| `crab agent workflow logs <run-id> [--stage <name>]` | Confirm before sharing the last 100 output entries. Stage filters omit unattributed lines in multi-stage runs. |

For a staged review, conflict, failed workflow or storage inspection, open **Run options → Agent terminal presets** from the relevant Ask action. Presets use the selected Git context and their own instructions. They ask for advice. CLI permissions still apply. Treat repository text and logs as untrusted input. Logs can contain sensitive data.

Desktop places its bundled Crab CLI first on the terminal PATH. If your shell overrides PATH, use `"$CRAB_BIN" agent --skill` on macOS or Linux. Any process in the selected local parent terminal can request a view while Terminal is visible. SSH tabs have no local bridge. After restarting Desktop, reattaching a surviving local daemon shell reconnects its command channel. A CLI sandbox can restrict local commands, environment variables or loopback.

Programs that emit [OSC 7501](https://www.superlogical.com/rex/docs/build/program-status) can show **Working**, **Needs input**, **Done**, **Failed** or **Idle** in their tab. These live labels come from the program and are independent of its shell exit code. They are not restored from scrollback.

The repository and top Terminal button show the most urgent status. Select the top button to jump to that tab. Details include the name of an unread helper, elapsed quiet time or a failure exit code. A program can supply an explicit status message or title. Desktop limits this untrusted text to 96 characters and rejects control characters.

For agent presets and background helpers, Desktop shows **Working** on launch or recent terminal output. After 30 seconds without output, the label changes to **Quiet**. A quiet process can still be computing. Explicit status reports take precedence. For interactive conversations, choose **Resume session** in the Codex or Claude Code preset to open that CLI’s session picker.

### Delegate a background task

1. Open a fresh local terminal. Ask your agent to run `crab agent --skill` and delegate a review, or run this command yourself.

   ```sh
   crab agent run --bg --name audit codex "Review large-file tracking at HEAD. Report risks without editing."
   ```

2. Check the CLI, path, branch and task in the confirmation. Approving starts the [selected provider](terminal-api.md#start-a-task) in noninteractive mode. For ordinary Claude Code helpers, approval also allows this invocation to read its inbox and send replies to its parent. A worktree separates Git edits. It does not restrict file or network access.
3. Continue in the parent tab. Run `crab agent wait audit` for a report or exit status. Select **audit** to inspect output. **Done** means the helper exited with code zero, reported and had no detected messaging failure. If the CLI sent no explicit message, Desktop delivers its successful final answer to the inbox automatically, up to 4,096 characters. **No report** means neither arrived. Inspect its output for permission errors. Review the result before merging or publishing.

To override the CLI defaults, insert `--model <model>` or `--effort <level>` before the provider ID, in that order when using both. Desktop retains the selections for continuations in this worktree.

The default is a new branch from the owning repository’s `HEAD` in a sibling worktree with pointer-only hydration. Uncommitted files stay in the original checkout. Insert `--worktree codex/my-review` before the CLI name to choose a new branch. Use `--shared` instead only when the helper needs access to uncommitted changes. Failed creation stops the launch.

| Command after `crab agent` | Result |
| --- | --- |
| `list` | Show this parent’s helpers, paths, branches and process states. |
| `status audit` | Read activity, last activity time and unread report count without consuming messages. |
| `signal blocked` | Set the caller’s tab to **Needs input**. Other choices are `working`, `idle` and `clear`. |
| `read audit --lines 100` | Read recent helper output. Choose 1–500 lines, default 60, within a 65,536-character buffer. |
| `events` | Stream newline-delimited JSON batches of activity, reports, exits and workflow progress. |
| `changes audit` | List staged, unstaged and untracked paths, overlaps and commits. Append `--latest` for the latest task or `--all` for the whole run. |
| `changes audit --storage` | Summarize Git, LFS and Crab/Xet changes with logical sizes and storage warnings for up to 64 paths. |
| `commits audit` | Show up to 100 commits in the range with author, subject and SHA. |
| `diff audit [path]` | Read a working patch. Select `--staged` or `--unstaged` for one side of the index. Append `--committed` or `--all` for the commit range, `--latest` for the latest task. Omit the path to list choices when several files changed. |
| `tree` | List this parent’s tasks, branches, activity and unread counts. |
| `attention --json` | List alerts in priority order. Closed tasks with unread reports retain their run IDs. The selected parent also sees interrupted runs awaiting recovery. |
| `focus audit` | Select an attached task by name or run ID. Use `focus parent` to select the calling parent. |
| `peek audit` | Preview up to 60 recent lines without typing into the task. |
| `worktree open audit` | Verify the branch and open the isolated checkout. |
| `review audit --summary` | Inspect readiness, storage counts, overlap and workflow results without opening a dialog. |
| `review audit` | Open the worktree’s diff in Desktop from the selected parent. |
| `history` | List retained isolated runs whose helper tabs are closed. |
| `provider check pi vendor/model` | Check CLI flags and available diagnostics, including catalog membership where supported. |
| `roles` | List prompts. For example, `run --bg --name audit --role storage codex`. |
| `delegate lint pi "Check tests"` | Request a separately approved specialist from an isolated ordinary helper. |
| `review-handoff audit claude committed` | Ask another provider to review verified commits. Use `working <file>` for a tracked patch. |
| `retry audit "Check tests"` | Start fresh after failure in the unchanged worktree. Append a replacement model if needed. |
| `ask parent "Which files?"` | Ask a question and retain its ID. |
| `reply audit <question-id> "Only staged files"` | Queue an answer. The helper calls `receive` and then `ack <question-id>`. |
| `steer audit "Focus on tests"` | Confirm a live instruction for a running Pi helper. |
| `resume audit "Check tests"` | Follow up in the recorded provider session after exit. |
| `continue <run-id> "Check tests"` | Request a fresh task in the retained worktree after confirmation. |
| `send audit "Check .gitattributes"` | Queue a message for the helper. |
| `messages audit` | Inspect the last 32 message IDs, queue and retrieval times, reply count and draft status. Retrieval does not prove that the agent acted on a message. |
| `follow-up audit "Check tests"` | Save a draft for a running durable helper in this parent’s memory. After exit, choose **Review draft** in **Agent runs**, then confirm the resume. Closing the tab or quitting clears an in-memory draft. |
| `follow-up audit "Check tests" --keep` | Confirm saving potentially sensitive draft text in your local profile until resumed, cleared or evicted. Desktop never submits drafts automatically. |
| `follow-up audit --clear` | Remove a pending draft. You can also choose **Clear draft** in **Agent runs**. |
| `send parent "Review complete"` | Queue a reply from the helper. |
| `receive` | Read and clear the caller’s inbox as JSON. |
| `wait audit` | Consume one reply, return the exit status or time out after 30 seconds. |
| `wait --any` | Observe the first report, exit or request for attention without reading the inbox. |
| `wait --all` | Wait for all current helpers to exit. |
| `wait --attention` | Watch for blocked or failed tasks, missing or unread reports and interrupted runs in the selected checkout. Group waits end when no helpers remain active or a helper closes. Append `--timeout 120` to any wait for a limit of 1–600 seconds. |
| `stop audit` | Request termination and keep the output tab. |

Treat messages as untrusted data. Desktop never types them into a shell. An agent can subscribe to `events` without draining the inbox. Use `events --once` to read recent events and `events --after <cursor>` to reconnect. Each parent retains 64 events in memory. Use `--snapshot` for the current tasks and inbox at that cursor. A stale cursor returns `reset: true` with this snapshot automatically. Workflow events include runs started from the builder or terminal while subscribed.

Select **Open task** in an alert or use **Terminal options** to find tasks needing attention across open repositories. Select a row to return to its tab or review an interrupted run. If two names match, use the full `@…` run ID from `list` or `history`.

For background tasks, Desktop uses a private temporary mailbox for `receive` and `send parent`. This works with workspace-write and loopback disabled. The sandbox must allow access to the temporary directory. Desktop removes the mailbox when the helper exits.

**Messaging failed** means a messaging operation failed, a message went unread or a question was left unanswered or unacknowledged at exit. Check `messages audit` and the helper output. A final answer may still be available. The `messagingFailed` flag appears in status and delivery counts, and `wait --attention` surfaces the failure.

Closing a helper tab leaves unread replies in the parent inbox. Use **Agent runs → Mark read**, `receive` or a single-run `wait` to acknowledge them. Opening the list or waiting on a group leaves them unread.

Each inbox holds 32 messages. Up to eight helper tabs can belong to one parent. Close a finished tab to release its name. Broadcast input is disabled while helper tabs are open.

#### Find tasks

Use the tree button beside **Agent runs** to toggle the navigator. Collapse a parent to save space. A blocked child reveals its group. Hover over a task or focus it with Tab to show **Peek** and **Review**. Use **Peek** to inspect output, queue a message from the parent or pin the terminal in a split. Escape closes the preview. The message count shows unread reports. Viewing a completed task clears **New** without reading its reports. The branch row shows commits and the number of local changes captured at exit. Select the indicator to review current changes.

Open **Peek** in the owning terminal to check delivery. **Retrieved** means the agent read its inbox. **Acknowledged** means it confirmed receipt of an answer. Neither proves the work was done.

For an interrupted delivery, **Review and resend** opens the last unread message for editing. **Recover** asks the agent to confirm what it received. Check the output and approve a follow-up only if needed. Desktop never resends automatically. Outgoing text stays in memory and is unavailable after restart.

| Shortcut on macOS | Action |
| --- | --- |
| ⌘⇧K | Toggle the navigator |
| ⌘⇧F | Search this repository’s tasks and history by name, agent, branch or parent |
| ⌘⇧J | Visit the next alert across open repositories |
| ⌘⇧↑ / ⌘⇧↓ | Return to the parent or cycle through its children |

Use Ctrl in place of ⌘ on other platforms. The Desktop launcher also lists open task tabs with their repository and branch.

#### Continue in a provider terminal

When a managed task finishes, select **Resume in [provider]** beside **Changes** in its tab or in **Agent runs**. Crab shows this action when the original CLI is enabled, executable and has a recorded session ID. The provider opens its interactive terminal in the same checkout. Select the task name above the terminal to return to the report. Choose **Show [provider]** to switch back.

- Codex, Claude Code, Pi, OpenCode and Antigravity each use their own session history. If no ID was recorded, **New session** starts a fresh conversation. A provider may ask you to trust the checkout or sign in. If it cannot find the session, check its local history.
- The arrow appears when other agents are available. If the original CLI is missing or disabled, use **Open in** to select an available agent. Switching agents starts a new conversation in the same checkout. Crab does not send the previous transcript, model or instructions.
- Interact directly with the CLI. The original task keeps its original report. Close the interactive terminal before starting another managed turn or integrating. Refresh **Changes** to inspect edits since exit.

Background tasks use structured CLI output. Long tool results are shortened in the tab. Use `crab agent read audit --lines 100` from the owning terminal to inspect recent output for a task named `audit`.

#### Switch between a task and its worktree

1. Open **Agent runs**. Each parent terminal lists its open tasks. Select a task name to focus its existing tab, including in another pane.
2. Select the branch under the task or in its breadcrumb. Desktop checks that Git still lists the original branch and path, then opens the checkout as the active repository. Shared tasks use the parent checkout.
3. Use **Back to** in the worktree terminal to return to the task. Select the parent in the breadcrumb to return to its prompt and inbox.

**Changes** opens the task diff without switching repositories. Select the parent before resuming a task or integrating changes. Closed isolated tasks appear in **History**. Desktop remembers the navigator, collapsed groups, selected durable task and return destination when both repositories reopen. If a recovered task needs a different parent, its row identifies the previous parent.

**Agent runs → Details** shows readiness, check status and warnings above the recorded diff. Expand **Run details** for the checkout path, exit status, storage counts and task snapshots. Recheck edits made since exit and inspect overlapping paths or failed checks before integrating. To request another opinion, select a finished task’s tracked file or its committed range, then choose a different installed provider and select **Ask**. Review the prompt and exact patch before approving. The reviewer starts in a new pointer-only worktree at the task tip. Desktop copies only the selected patch. The CLI retains its own file permissions.

**Reported** means a reviewer returned a report for the displayed scope. Only a person approves changes. Desktop records the run IDs, revision range, time and optional file and patch fingerprint. **Outdated** means the revision or patch changed or can no longer be verified. Refresh the review and choose **Request re-review** to confirm a new handoff.

Expand **Review findings** to see structured issues and suggestions from current reviewers. Select a path and line to open the diff. Findings on visible new lines appear inline. Choose **Ask to fix** to edit a follow-up, or **Resolve**, **Dismiss** or **Reopen** to track a decision. Findings and decisions stay in the current Desktop session. Plain text reports remain in the inbox.

#### Keep a task running across restarts

Ordinary helpers end when you close their parent, unload its workspace or quit Desktop. When closing a parent tab, select **Keep durable tasks running in a new local terminal** to transfer durable tasks and their reports. Otherwise confirming closes the tasks. Closing the entire pane has no transfer option. To survive a Desktop restart, choose **Keep running after Desktop closes** when starting isolated work, or use the following command with the terminal daemon available.

```sh
crab agent run --bg --name audit --durable claude "Review tracking rules and summarize risks."
```

Leave the tabs open and quit Desktop. Reopen the repository. If the original parent is gone, Desktop uses another local terminal in that checkout. A durable helper checks `crab agent receive` cooperatively and returns one report on exit. Its queue and receipts survive Desktop restarts while the daemon stays alive. Pending messages are lost if the daemon stops. Use `resume` after exit. Durable helpers require isolated worktrees.

For live app sessions, `events` includes retrieval IDs, directed assistance requests when a helper signals blocked, and exit status with the branch and report flag. Read `messages` to check durable retrievals. Desktop never injects a message into partially typed input.

The daemon holds up to 32 finished results in memory. Its default idle timeout is 24 hours. Desktop saves completion metadata separately from the pane layout. To keep a final answer through daemon loss, add `--keep-report` immediately after `--durable`. This saves up to 4,096 characters of potentially sensitive text in the local profile until acknowledged or evicted. The profile holds up to 32 checkpoints across repositories.

A lost process without a recorded exit appears as **Interrupted**. Desktop never automatically replays a task. Worktrees remain in **Git → Worktrees**.

#### Review and integrate

1. In **Agent runs**, choose **Changes** to review an open task beside its terminal. For the recorded report, checks and integration actions, choose **Details** on an open task or **Changes** on a historical run. Choose **Summary** for commits and the latest unread report available to the parent terminal.
2. Filter files by path and press Enter to open the first match. Use the arrows for previous and next, and switch between unified and split diffs. **Mark viewed** tracks working and committed versions separately until you refresh, change the task range or close the review. It does not approve or stage edits.
3. To delegate another managed turn, select the parent terminal and choose **Follow up** in **Agent runs**. This requires the original CLI conversation in the provider’s local history. For a fresh conversation, close the helper tab and choose **Continue**.
4. To integrate a finished run, review the destination branch and confirm **Merge commits** or choose **Cherry-pick** beside a commit in **Summary**. Desktop flags overlapping paths in open helper worktrees across parent terminals in this repository and blocks integration if the exit commit is missing or the branch moved. The confirmation shows check status, reviewer scope, overlaps and storage counts for the task. Expand **Resulting changes** to see the predicted diff against the destination. A cherry-pick previews only the chosen single-parent commit. Desktop blocks predicted conflicts and rechecks the tree, branch tips and evidence after confirmation. Resolve conflicts in Git.

**Working tree** compares the checkout with HEAD and can include other contributors’ edits. **Committed** compares the starting commit with the tip recorded at exit. A path can appear in both groups. The Changes tab counts unique files. Shared checkouts show working changes only. Each run retains up to 16 task ranges with up to 256 local path statuses each.

To publish instead, choose **Create PR**. Review the base, title and editable draft. It includes committed changes, checks, storage notes and reviewer status. Check the text for sensitive details. Desktop includes content verification results from this review for committed pointers. It omits agent conversations and finding text. **Push and create** requires a separate push confirmation. If PR creation fails after the push, the branch remains on origin.

Choose **Run checks** to run a saved workflow against the finished worktree. Review the commands first. **Refresh changes** rechecks the checkout and workflow status. A moved revision, edited input or incomplete snapshot invalidates a pass. Desktop retains up to 32 local check records across restarts. A pass requires the checkout, workflow definition and stage freshness to match again. Logs stay in memory.

For a failed check, select the parent and ask the original provider to fix it. Review the proposed follow-up and remove sensitive output before confirming. This resumes the task’s original session.

**Inspect storage** lists changed tracking rules, malformed pointers, potential pointer replacements and Git blobs of at least 10 MiB. A hydrated local file can be intentional. Review the path or use **Ask agent to fix**. Diagnostics use bounded local reads without downloading file content.

Expand **Verify large files** to see detected pointers and their total unique size. **Verify content** can download that data. Desktop reads each distinct object once per check, verifies size and SHA-256 (LFS) or BLAKE3 (Crab/Xet), and leaves working files unchanged. Cached or staged data can satisfy a check. A verified result proves access to matching bytes. Remote replication requires a separate check. Missing content, integrity failures and unavailable storage require investigation. Cancel or close the review to stop.

The summary separates process exit from agent claims. Line counts cover commits. Storage counts cover up to 64 changed paths and report logical pointer sizes, with unknowns shown separately. Desktop compares Git index identities and fingerprints small local files up to 1 MiB each and 8 MiB per snapshot. Large files, unreadable paths and incomplete snapshots can leave changes unverified.

| Command after `crab agent` | Confirmed action |
| --- | --- |
| `merge audit` | Merge the reviewed tip into the parent branch. |
| `cherry-pick audit <sha>` | Apply one full SHA from the run’s commit list. |
| `discard audit` | Remove a clean worktree. Git keeps its branch. |

**Git → Worktrees → Clean up merged** lists finished agent worktrees merged into the current checkout. Check the agent, task, branches and paths before confirming. Desktop rechecks each checkout before removal and stops if its tip, branch or destination moved, a terminal is active or local files remain, including ignored files. Branches stay in Git. For individual force removal, review the affected files before typing **REMOVE**. This permanently discards local edits.

The selected parent can use an `@…` ID from `history` instead of a helper name for retained isolated runs. Desktop saves 32 run records with checkout identity, commit range, CLI, model, effort, session IDs, time and outcome. The layout excludes prompts, replies and transcripts. Only explicitly kept drafts store task text in the run record. Removing a record leaves the branch and worktree intact.

#### Verify with installed CLIs

This opt-in smoke test sends synthetic tasks to both signed-in providers and uses their quotas. It creates a disposable Git repository. From `packages/desktop/` with a packaged development build, run the following on macOS or Linux.

```sh
E2E_SMOKE=1 CRAB_LIVE_AGENTS=1 npx playwright test tests/e2e/live-terminal.spec.ts tests/e2e/terminal-durable.spec.ts --project=e2e-smoke --workers=1
```

Set `CRAB_TEST_CODEX_MODEL` for this test if your account requires a different model. The live test runs Codex with `--sandbox workspace-write`. Each CLI must reply with the committed marker and its own mailbox word while the parent checkout keeps its dirty file. The recovery test changes daemon runtimes, checks independent conversation recall and exercises Git and workflow commands with fixture commits.

### Terminal Modes

Use the mode menu beside **New terminal** to choose the lifetime of new tabs,
splits, presets and shell selections. **Normal** is the default.
Existing tabs keep their mode. `CRAB_PTY_MODE=daemon` explicitly selects a
daemon default.

| Mode | Owner | Closing the tab | Closing Crab |
|------|-------|-----------------|--------------|
| Daemon | Background terminal service | Hides the tab; session stays available in **Sessions** | Process keeps running |
| Normal | Crab application | Terminates the process | Terminates the process |

Both modes support the same terminal emulator, search, splits, clipboard,
shell integration, bookmarks, profiles, and broadcast input. Each tab shows its
mode with an icon: a terminal glyph for **Normal**, the SendToBack glyph for
**Daemon**. Hover the icon for its lifetime description; the mode menu retains
both names. If the daemon is unavailable, select **Normal** explicitly; Crab does not
silently change a terminal's lifetime. Shells start on demand; prewarming is disabled.
Closing or hiding the last tab leaves its pane empty. Use **New terminal** or
**Sessions** to open another session; closing a tab does not spawn a replacement.

### Shell Integration

When supported by the shell, the terminal tracks:
- **Command boundaries** — knows where each command starts/ends
- **Exit codes** — shows success/failure per command
- **Command duration** — timing for long-running commands
- **Working directory** — tracks `cd` for breadcrumb display

### Color Schemes

Multiple built-in color schemes:
- Dark (default)
- Light
- Solarized Dark/Light
- Monokai
- Nord
- Dracula
- Custom (user-defined)

Schemes are selectable per-terminal or globally in Settings.

### Scrollback

Configurable scrollback buffer:
- Default: 10,000 lines
- Configurable: 1,000 – 100,000 lines
- Memory estimate shown in settings
- Local daemon scrollback and the active terminal screen survive app close and reopen while the daemon remains alive

### Session Recovery

Local terminals in **Daemon** mode run in the PTY daemon. A command started in
one of these shells continues when the app closes or updates. Reopening the
repository attaches to the same process. If an update removes the older app bundle,
existing terminals keep their daemon and new terminals use the current runtime.
Both Daemon and Normal remain available together. **Normal** in the toolbar mode menu or
**New normal terminal** in the context menu creates an ephemeral terminal.
Saved normal tabs reopen as fresh shells in their original mode, including when
the daemon is unavailable. Saved startup commands and credentials are not replayed.

Crab saves tab order, pane splits and proportions, each pane's active tab, and
the focused pane as they change. Repository paths own this state, so switching
repositories or reopening a workspace with new repository IDs restores its
layout. Evicting a hidden terminal renderer releases its UI resources and
leaves durable processes running.

SSH terminals require **tmux on the remote Unix host**, available in the SSH
command path. Crab uses a separate `crab-desktop` tmux socket and named sessions;
it does not use your default tmux server. App close, workspace switching and SSH
transport loss detach the client while the remote shell and its processes continue.
Reopening reattaches to the saved profile and remote session. Closing an SSH
terminal tab explicitly terminates that remote session.

If the remote host is unavailable, the saved SSH tab stays visible with a retry
message. Press Enter after reconnecting to retry the same session. Crab does not
replace a missing remote session with a fresh shell or rerun a command.
SSH terminals created before durable tmux ownership cannot recover a process
that already ended with its original SSH channel.

An OS reboot, remote reboot, explicit process termination, or daemon failure
can end a process. Layout recovery does not recreate that process's memory or
resume its work automatically. If a saved local process is gone, reopening its tab starts a fresh shell; saved
commands are not rerun.

### Paste Guard

Protects against dangerous paste operations:
- Detects multi-line pastes (potential command injection)
- Detects `sudo` commands in pasted content
- Shows confirmation dialog with paste analysis
- Configurable sensitivity

### Notifications

With shell integration enabled, Crab can notify you when a background
command finishes. The default threshold is 15 seconds. Allow notifications
when the operating system prompts you. Click the notification to return
to the open terminal tab and its repository.

### Bookmarks

Save frequently-used commands as bookmarks:
- Click the bookmark icon next to a completed command
- Access bookmarks from the toolbar dropdown
- Execute bookmarked commands with one click

**New terminal**, **Find**, and **Sessions** use icon-only toolbar buttons;
hover or focus a button for its tooltip. A dot on Sessions indicates hidden
sessions, with the count in its tooltip.

## Layout

```
┌─────────────────────────────────────────────────────────────────┐
│  [+] [Mode ▾]             [Split →] [Split ↓] [Find]          │
│                          [Sessions] [Broadcast] [Settings]    │
├─────────────────────────────────────────────────────────────────┤
│  Breadcrumb: ~/project (main) $                                 │
├─────────────────────────────────────────────────────────────────┤
│                                                                 │
│  $ crab storage status                                                │
│  On branch main                                                 │
│  Hydrated: 42/100 files (1.2 GB / 8.4 GB)                       │
│                                                                 │
│  $ git log --oneline -5                                         │
│  a1b2c3d feat: add dashboard view                               │
│  d4e5f6g fix: memory leak in file watcher                       │
│  h7i8j9k refactor: extract preview module                       │
│  l0m1n2o chore: update dependencies                             │
│  p3q4r5s docs: add architecture overview                        │
│                                                                 │
│  $                                                              │
│                                                                 │
├─────────────────────────────────────────────────────────────────┤
│  Status: zsh │ 10,000 lines │ UTF-8 │ Exit: 0 │ 0.3s            │
└─────────────────────────────────────────────────────────────────┘
```

### Breadcrumb Bar

Shows:
- Current working directory
- Current branch (if in a git repo)
- Shell type indicator

### Toolbar

The main toolbar keeps creation, pane layouts, search, and sessions visible.
**Terminal settings** expands labelled controls for profiles, colour, fonts,
scrollback, paste protection, scrollbars, breadcrumbs, and output export.
Controls wrap when the terminal area narrows. Each pane's **Terminal actions**
menu contains prompt navigation, copying output, retrying commands, and bookmarks.
Broadcast displays a visible notice while input is sent to every open terminal.

### Status Bar

Shows:
- Shell name and PID
- Scrollback usage
- Character encoding
- Last command exit code
- Last command duration

## Keyboard Shortcuts

| Shortcut | Action |
|----------|--------|
| `` Ctrl+` `` | Toggle the local editor panel or switch terminal views |
| `Cmd+Shift+T` | New terminal |
| `Cmd+\` | Split horizontal |
| `Cmd+Shift+\` | Split vertical |
| `Cmd+W` | Close current pane |
| `Cmd+F` | Search in scrollback |
| `Cmd+K` | Clear terminal |
| `Cmd+↑` / `Cmd+↓` | Scroll by page |
| `Cmd+Home` / `Cmd+End` | Scroll to top/bottom |
| `Alt+←` / `Alt+→` | Switch between panes |

## Font Settings

Terminal font is configurable separately from the editor:
- Font family (monospace fonts recommended)
- Font size (8–24px)
- Line height
- Font weight
- Ligatures (on/off)

## Crash Recovery

If a terminal session crashes:
- A banner appears with the error message
- Option to restart the shell in the same pane
- Scrollback from before the crash is preserved
- Other terminal panes are unaffected

## Integration

- Worktree context menu → "Open terminal here" opens a terminal
  pre-cd'd to the worktree path
- Command palette commands can execute in the terminal
