# Terminal recovery verification

Check whether a terminal can reconnect to its original process after a
window closes. The [component smoke test](../../e2e/terminal-recovery.spec.ts)
uses the production renderer, preload, IPC handlers and terminal router.

```text
TerminalView → router → local terminal or detached daemon
SSH terminal → production SSH manager → loopback server → tmux
```

Use disposable test data. No user repository, real agent account, live
chat or Rust sidecar is required.

## Start the fixture

From `packages/desktop/`, build Electron and start Vite on port 5178.

```sh
npm run build:electron
npx vite --host 127.0.0.1 --port 5178
```

In a second terminal in `packages/desktop/`, create a disposable directory
for the profile, layouts, socket and proof files. Choose a writable scratch
location for `TMPDIR`. On the shared Mac, use `$HOME/Workspace`.

```sh
FIXTURE_ROOT=$(mktemp -d "${TMPDIR:-$PWD}/crab-terminal-XXXXXX")
printf '%s\n' "$FIXTURE_ROOT"
```

For SSH tests, [start the loopback server](#test-ssh-recovery) before
launching Electron. Use the same fixture directory in both terminals.

**Closing the window leaves the fixture daemon running.** Terminate that
daemon when you finish testing.

```sh
env -u ELECTRON_RUN_AS_NODE node_modules/.bin/electron \
  tests/fixtures/terminal-recovery/main.cjs --fixture-root "$FIXTURE_ROOT"
```

## Check rendering and process identity

The fixture header switches repositories, reopens workspaces with new IDs, and
changes the renderer cap. Split controls are the real terminal controls. The
task terminal toggle renders the production task shell.

Check normal, bold,
and italic text, CJK, emoji, box drawing, font-size changes, and pane resizing;
the renderer must keep the selected font even if canvas font parsing fails.
The automated smoke inspects rendered fonts in repository and task terminals.

The `agent.cjs` fixture is an interactive alternate-screen program: it records its
PID, input, cwd and resize events to a supplied disposable JSONL proof file.
Type `stop` to end that process.

## Test SSH recovery

For SSH QA, install tmux in the test environment and start the loopback server
in a separate process before launching the GUI. It verifies its generated host
fingerprint, listens only on localhost, and writes connection metadata to the
fixture root. Its tmux socket is isolated by TMUX_TMPDIR. Stop the SSH fixture
with SIGTERM to close its clients and clean its remote tmux server.

```sh
ELECTRON_RUN_AS_NODE=1 node_modules/.bin/electron \
  node_modules/vite-node/dist/cli.mjs \
  tests/fixtures/terminal-recovery/ssh-server.ts "$FIXTURE_ROOT"
```

Creating an `offline` file in the root makes the GUI fixture's SSH connector
fail without ending the remote process. Reopen the app, verify the saved tab and
retry message, remove that file, then press Enter to reattach the same PID.
`--daemon-entry` accepts a replacement entry path for the app-upgrade case;
`--renderer-url` lets CI use a Vite server on an ephemeral port.

## Test an unreadable checkpoint

To verify checkpoint read failures, close the app and replace one saved
`scrollback/<terminal-id>.bin` file in its isolated profile with a directory.
Reopening must retain the panes and reattach the same foreground processes.
The automated component smoke includes this failure during app replacement.

The automated component smoke is `tests/e2e/terminal-recovery.spec.ts`. It uses
real components and PTYs instead of a duplicate LRU model. Native transport
regressions live in terminal-session-lifecycle, terminal-snapshot-replay,
daemon-native-terminal and ssh-terminal-live specs. SSH native tests require
tmux; Windows clients use the same SSH transport, while the local loopback tmux
server test runs on Unix hosts.
