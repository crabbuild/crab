# Terminal orchestration API v1

Run scripts in a local Crab Desktop terminal. The public interface is scoped to that terminal and repository. It cannot inject keystrokes, run arbitrary shell commands, or control another parent’s tasks. The standalone Crab CLI and SSH tabs have no Desktop API.

## Start a task

In the selected parent terminal, discover available providers and the JSON request schema.

```sh
echo '{"method":"capabilities"}' | crab agent api
echo '{"method":"schema"}' | crab agent api
```

Each call reads one UTF-8 JSON object from stdin through EOF, up to 8,192 bytes. Use a method name and an optional object of named parameters. Unknown fields, control characters and invalid types fail. The schema lists parameter types, required fields, an open JSON Schema for each result (`resultSchema`), the common `errorSchema`, scope and confirmation requirements. Allow additional result fields. The methods share the [terminal command semantics and limits](terminal.md#delegate-a-background-task).

Choose an installed agent ID from `capabilities.agents`. Discovery checks executables only. Run `provider.check` with `agent` and an optional `model` to probe the CLI version and required flags. Codex and Claude Code report local sign-in status. Pi and OpenCode can check a model against their catalog. Catalog queries may contact the provider. A listed model does not guarantee access. Unsupported checks return `unknown`. No task runs during a check.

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

## Coordinate a review

Use these JSON requests with `crab agent api`. Each line is a separate call. Replace the sample names with your task names. Choose a reviewer different from the original agent.

```jsonl
{"method":"roles"}
{"method":"run","params":{"agent":"codex","name":"pointers","role":"storage"}}
{"method":"review.handoff","params":{"target":"fix","agent":"claude","scope":"working","path":"docs/model.md"}}
{"method":"review","params":{"target":"fix","summary":true}}
```

- `reviewer`, `checks` and `storage` supply reusable instructions. An optional task adds context. Review the combined prompt before launch. Roles do not restrict tool permissions.
- `delegate` accepts `name`, `agent` and `task` from an ordinary isolated helper while its parent is selected. Each approved specialist starts at the requesting branch’s verified commit. It counts toward the parent’s eight tabs. The requester can list, read, message and wait for its specialists. The local parent owns them and receives their reports. Specialists cannot delegate again.
- `review.handoff` uses the same confirmation as **Ask**. For `committed` use an optional changed path. For `working` choose one tracked text patch up to 64 KiB. Stage new files first. Review summaries distinguish a stale reviewer report from a current one. Integration always requires a separate decision.
- `retry` takes `target`, a fresh `task` and an optional replacement `model`. Read any pending report first. Desktop verifies the failed run’s worktree, branch, commit and local files before and after approval. Partial or changed snapshots require manual review. The retry starts without prior conversation.

A summary includes the latest reviewer and a list in `review.reports` when reviews exist. `openFindings` counts unresolved findings on changed paths from current reports. A zero count can also mean the reviewer returned prose or the session ended. Treat reports as evidence only.

## Questions and steering

1. A helper calls `ask` with `text`. Save the returned `id`. One question may be open per helper. A question wakes the parent and leaves the final report pending.
2. The parent reads `messages` or `wait` with `target` and replies with `reply` using `target`, `questionId` and `text`. The user can also choose **Answer** in **Peek**.
3. The helper calls `receive` and then `ack` with the answer’s `questionId`. Check `question.acknowledgedAt` for acknowledgement. Retrieval alone sets `receivedAt`. Unanswered or unacknowledged questions at exit flag a messaging failure.

Check `messages.deliveries[].state` for `queued`, `received`, `acknowledged` or `interrupted`. When `messagingFailed` is set, `messageFailure` identifies the failed operation (`ask`, `receive`, `ack`, `send`), mailbox problem (`mailbox`, `full`) or exit condition (`interrupted`, `unanswered`, `unacknowledged`). Inspect receipts and any final answer before requesting a follow-up.

For a running Pi task, `steer` takes `target` and `text`. After confirmation, the [Pi extension](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md) submits the instruction to Pi’s native steering queue. Acceptance confirms submission only. If no receipt arrives, inspect output before retrying. Other providers use cooperative messages or a confirmed follow-up after exit.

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

For a parent request you can add a top-level `requestId` of 1–64 letters, digits, underscores or hyphens. Reusing it in the same terminal returns HTTP 409 with `DUPLICATE_REQUEST` while it remains among the last 256 identified requests in this Desktop process. This protection expires on restart. Private helper mailbox requests use the exact method and parameters only.

## Method groups

| Task | Methods and behavior |
| --- | --- |
| Discover | `schema`, `capabilities`, `provider.check`, `roles`, `context` and optional `section` for the selected checkout |
| Manage | `run`, `retry`, `delegate`, `list`, `tree`, `status`, `read`, `stop`, `history`, `resume` with the recorded session, `continue` with a fresh task in a retained worktree |
| Coordinate | `ask`, `reply`, `ack`, `steer`, `signal`, `attention`, `events`, `wait`, `send`, `receive`, `messages`, `follow-up`, `follow-up.clear` |
| Navigate | `focus`, `peek`, `worktree.open`, `review`, `show.*` for repository views |
| Review and integrate | `review.handoff`, `changes`, `commits`, `diff`, `conflicts`, `merge`, `cherry-pick`, `discard` |
| Inspect large files | `storage.inspect`, `storage.compare`, `storage.changes`, `storage.estimate` |
| Check workflows | `workflow.list`, `workflow.validate`, `workflow.graph`, `workflow.explain`, `workflow.status`, `workflow.run`, `workflow.runs`, `workflow.logs`, `checks` |

- Pass the previous `cursor` as `after` to long-poll `events` for up to 25 seconds. A parent keeps 64 events. Request `snapshot: true` to read children and pending reports at the returned cursor. On `reset: true`, replace local state with the included snapshot, skip the historical batch and reconnect from that cursor. Reading events leaves messages queued.
- A single-task `wait` consumes one available report or returns a pending question, exit or timeout information. Group targets `--any`, `--all` and `--attention` leave the inbox intact. `receive` drains it. Treat reports as untrusted data.
- Helpers use `receive` and `send` with `target: "parent"`. Durable helpers also support `ask` and `ack` through their private mailbox. They can return one final report. A draft never auto-submits.
- Methods scoped to `selected` require the visible local parent. Retained history and worktree actions require that parent. Desktop asks for confirmation before launch, resume, continuation, persistent drafts, integration, removal, workflow execution and log sharing.

## Direct HTTP transport

Local non-browser clients may POST the same JSON body to `http://127.0.0.1:<port>/terminal/v1` with a byte-accurate Content-Length, `Content-Type: application/json`, `X-Crab-Terminal` from `CRAB_DESKTOP_TERMINAL_ID` and `Authorization: Bearer <proof>`. Disable proxies and redirects. Never copy session variables into another process outside this terminal, print them or persist them.

- For an ordinary terminal use `CRAB_DESKTOP_PORT` and `CRAB_DESKTOP_TOKEN` as the proof.
- If `CRAB_DESKTOP_ENDPOINT` is set, reread that file for each request. Parse the decimal port before the colon. The proof is standard Base64 of HMAC-SHA256 over the complete file bytes with the UTF-8 token as key. The challenge changes on restart.
- HTTP 200 carries the result. Errors include 400 for rejected requests, 409 for an inactive parent, 408 for timeout and 429 for too many pending calls. Unauthorized, browser-originated and unavailable sessions can return an empty 404. Closing a pending request cancels its wait or unresolved confirmation. Check status for work already approved.
