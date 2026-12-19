# Crab Desktop contributor guides

Start with the [build instructions](../README.md#build). They cover the
native tools, platform requirements and the first development launch.

![Electron forwards repository operations to the Rust agent. The agent uses the SDK, Git or the bundled CLI.](../../../diagram/crab-desktop/runtime.svg)

## Trace a change

| Task | Start here | Follow the implementation |
| --- | --- | --- |
| Edit and save a file | [Workspace](workspace.md) | [State management](architecture/state-management.md) and [events](architecture/event-system.md) |
| Open a remote repository | [Storage connections](storage-connections.md) | [IPC protocol](architecture/ipc-protocol.md) and [Rust agent](architecture/agent-sidecar.md) |
| Run a terminal | [Terminal guide](guides/terminal.md) | [Terminal subsystem](architecture/terminal-subsystem.md) and [PTY daemon](pty-daemon.md) |
| Work over SSH | [Remote guide](guides/ssh-remote.md) | [SSH subsystem](architecture/ssh-subsystem.md) |
| Run an agent task | [Orchestrator](guides/orchestrator.md) | [Task orchestration](architecture/orchestrator-system.md) and [teams](architecture/agent-teams.md) |
| Build an installer | [Native build](native-build.md) | [Packaging](architecture/build-and-packaging.md) |

## Find a feature

| Area | Guides |
| --- | --- |
| Navigation | [Dashboard](guides/dashboard.md), [command palette](guides/command-palette.md), [shortcuts](guides/keyboard-shortcuts.md), [settings](guides/settings.md) |
| Files | [Explorer](guides/file-explorer.md), [search](guides/search.md), [large files](guides/large-files.md), [language servers](architecture/lsp-integration.md) |
| Repositories | [Clone](guides/cloning-repositories.md), [branches](guides/branches.md), [worktrees](guides/worktrees.md), [stashes](guides/stashes.md) |
| Review | [Changes](guides/changes.md), [diffs](guides/diff-viewer.md), [conflicts](guides/conflicts.md), [pull requests](guides/pull-requests.md) |
| History and automation | [Timeline](guides/commit-timeline.md), [workflows](guides/workflows.md), [diagnostics](guides/health-diagnostics.md) |

## Check a design

- [Architecture](architecture/overview.md), [principles](design/design-principles.md) and [data flow](design/data-flow-patterns.md)
- [Security](design/security-model.md), [error handling](design/error-handling.md) and [performance](design/performance.md)
- [Theming and accessibility](design/theming-and-accessibility.md)
