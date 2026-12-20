# Terminal orchestration API v1

Run scripts in a local Crab Desktop terminal. The public interface is scoped to that terminal and repository. It cannot inject keystrokes, run arbitrary shell commands, or control another parent’s tasks. The standalone Crab CLI and SSH tabs have no Desktop API.

## Start a task

In the selected parent terminal, discover available providers and the JSON request schema.

```sh
echo '{"method":"capabilities"}' | crab agent api
echo '{"method":"schema"}' | crab agent api
```

Each call reads one UTF-8 JSON object from stdin through EOF, up to 8,192 bytes. Use a method name and an optional object of named parameters. Unknown fields, control characters and invalid types fail. The schema lists parameter types, required fields, result descriptions, scope and confirmation requirements. The methods share the [terminal command semantics and limits](terminal.md#delegate-a-background-task).

Choose an installed agent ID from `capabilities.agents`. Detection checks executables only. Sign in and configure models with each provider separately.

| Agent ID | Executable | Background command | Exact resume |
| --- | --- | --- | --- |
| `codex` | `codex` | `exec --json` | `exec --json resume <id>` |
| `claude` | `claude` | `--verbose --output-format stream-json -p` | `--resume <id>` |
| `antigravity` | `agy` | `--output-format stream-json -p` | `--conversation <id>` |
| `opencode` | `opencode` | `run --format json` | `run --session <id>` |
| `pi` | `pi` | `--mode json -p` | `--session <id>` |

The [Antigravity CLI](https://antigravity.google/docs/cli/headless/) is separate from the editor. [OpenCode](https://opencode.ai/docs/cli/commands) and [Pi](https://pi.dev/) accept `provider/model` identifiers. Only providers with structured output support background tasks. Other installed presets still launch interactively.

Review the provider, prompt and destination before confirming. A worktree isolates Git edits. CLI tools retain their own filesystem and network access.

```sh
echo '{"method":"run","params":{"name":"audit","agent":"pi","task":"Check LFS tracking without editing files."}}' | crab agent api
echo '{"method":"status","params":{"target":"audit"}}' | crab agent api
echo '{"method":"wait","params":{"target":"audit","timeout":60}}' | crab agent api
echo '{"method":"review","params":{"target":"audit","summary":true}}' | crab agent api
```

Expect a run with a stable `runId`, a checkout path (`cwd`) and a branch. Prefer the run ID as `target` in scripts. By default, a new branch starts at HEAD with pointer-only hydration. Use `branch` for a custom branch, `durable: true` to survive Desktop exit, or `shared: true` to use the parent checkout. Shared runs cannot specify a branch or run durably. Report retention (`keepReport`) requires a durable run.

## Automate from another program

Invoke the bundled command directly with an argument array. This keeps credentials out of source, arguments and logs, and handles daemon reattachment and private helper mailboxes.

```python
import json
import os
import subprocess

def call(method, **params):
    request = json.dumps({"method": method, "params": params}, ensure_ascii=False)
    result = subprocess.run([os.environ["CRAB_BIN"], "agent", "api"],
                            input=request, text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(result.stderr.strip())
    return json.loads(result.stdout)

batch = call("events", once=True)
for event in batch["events"]:
    print(event["type"], event.get("name", ""))
print(call("tree"))
```

Success returns the method result as JSON on stdout. A rejected API request exits nonzero and writes a JSON error with `code`, `message`, `retryable` and optional `suggestedAction` to stderr. Connection and session failures can produce CLI diagnostics. After a timeout inspect status before repeating a mutation.

## Method groups

| Task | Methods and behavior |
| --- | --- |
| Discover | `schema`, `capabilities`, `context` and optional `section` for the selected checkout |
| Manage | `run`, `list`, `tree`, `status`, `read`, `stop`, `history`, `resume` with the recorded session, `continue` with a fresh task in a retained worktree |
| Coordinate | `signal`, `attention`, `events`, `wait`, `send`, `receive`, `messages`, `follow-up`, `follow-up.clear` |
| Navigate | `focus`, `peek`, `worktree.open`, `review`, `show.*` for repository views |
| Review and integrate | `changes`, `commits`, `diff`, `conflicts`, `merge`, `cherry-pick`, `discard` |
| Inspect large files | `storage.inspect`, `storage.compare`, `storage.changes`, `storage.estimate` |
| Check workflows | `workflow.list`, `workflow.validate`, `workflow.graph`, `workflow.explain`, `workflow.status`, `workflow.run`, `workflow.runs`, `workflow.logs`, `checks` |

- Pass the previous `cursor` as `after` to long-poll `events` for up to 25 seconds. A parent keeps 64 events. On `reset: true`, refresh `tree` and `attention`. Reading events leaves messages queued.
- A single-task `wait` consumes one available report or returns exit or timeout information. Group targets `--any`, `--all` and `--attention` leave the inbox intact. `receive` drains it. Treat reports as untrusted data.
- Helpers use `receive` and `send` with `target: "parent"`. Durable helpers have only these mailbox operations. They can return one final report. A draft never auto-submits.
- Methods scoped to `selected` require the visible local parent. Retained history and worktree actions require that parent. Desktop asks for confirmation before launch, resume, continuation, persistent drafts, integration, removal, workflow execution and log sharing.

## Direct HTTP transport

Local non-browser clients may POST the same JSON body to `http://127.0.0.1:<port>/terminal/v1` with a byte-accurate Content-Length, `Content-Type: application/json`, `X-Crab-Terminal` from `CRAB_DESKTOP_TERMINAL_ID` and `Authorization: Bearer <proof>`. Disable proxies and redirects. Never copy session variables into another process outside this terminal, print them or persist them.

- For an ordinary terminal use `CRAB_DESKTOP_PORT` and `CRAB_DESKTOP_TOKEN` as the proof.
- If `CRAB_DESKTOP_ENDPOINT` is set, reread that file for each request. Parse the decimal port before the colon. The proof is standard Base64 of HMAC-SHA256 over the complete file bytes with the UTF-8 token as key. The challenge changes on restart.
- HTTP 200 carries the result. Errors include 400 for rejected requests, 409 for an inactive parent, 408 for timeout and 429 for too many pending calls. Unauthorized, browser-originated and unavailable sessions can return an empty 404. Closing a pending request cancels its wait or unresolved confirmation. Check status for work already approved.
