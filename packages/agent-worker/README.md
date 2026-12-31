# Crab Agent qualification

Exercise the [Phase 0 design](../../crab/docs/architecture/crab-agent.md#phase-0--qualify-the-pi-and-cellar-boundary)
on macOS or Linux with Node 24, npm, Rust and `ps`. This disposable experiment
has no production server route. It uses a synthetic `hello.txt` in a native
Cell. Run only on a trusted development host. The loopback listeners have
no authentication and the worker has no OS sandbox.

## Run the server integration tests

The [offline installer](../../crates/crab-server/CELLAR.md#install-the-agent-worker-offline)
packages locked dependencies and Node for the Linux ARM64 trial. Its
`check` command verifies the installed files and runs a synthetic Pi tool
exchange as the service account in Bubblewrap.
The source checkout below is for development.

The worker forwards `run_command` and `import_files` only when the server
supplies their schemas. A [capture](../../crates/crab-server/docs/repository-apis.md#import-generated-text)
returns paths and a digest to Pi. Crab keeps the file bytes in the private journal.
The [offline command trial](../../crates/crab-server/CELLAR.md#agent-command-qualification)
executes it in a separate disposable guest. The Pi process never starts
a shell or reads the repository checkout.

The [Ask pilot](../../crates/crab-server/docs/repository-apis.md#run-a-private-ask-conversation)
uses the same Pi stream adapter with server-supplied tool schemas. After the
UI build and worker install below, install Chromium with
`npx playwright install chromium` from `packages/ui`. The peer fixture
uses OpenSSL 3 to create temporary TLS certificates. Check `openssl version`
and put OpenSSL 3 first on the test process path if macOS selects LibreSSL.
Run these loopback tests from the repository root. They use a temporary
fixture credential and never contact DeepSeek.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib -- api::agents::tests::pi_ --ignored --test-threads=1
```

Expect a Git read, a streamed answer and a follow-up with three model requests.
The clarification fixture starts a second Pi process after the author answers
`ask_user`. Only two model calls should reach the fixture, including when
Chromium loses the acknowledgement and reloads the saved answer.
An unconfirmed response keeps its reservation and blocks further spending.
Two organization repositories compete for one shared budget. Only one
conversation can reach the provider and finish its answer.
The embedded browser tests cover file selection, reload, continuation
from the last saved event, idle expiry and cancellation or deletion from
another tab. Check the private [worker metrics](../../crates/crab-server/deploy/operations.md#monitor-crab-agent)
for three new model calls in the two-turn fixture. Chromium also starts
[Develop from an Ask answer](../../crates/crab-server/docs/repository-apis.md#develop-from-an-ask-answer),
recovers a lost admission response, deletes the original Ask and verifies
the copy. The issue fixture opens **Implement with Agent**, checks the
preview against the model's `read_issue` result and verifies that the
approved draft references the selected issue after a lost HTTP reply.
After a lost Git acknowledgement, **Check publication** must
recover the commit without creating a draft. **Retry draft PR** starts
the missing step using the same approval.
The text-editing trial covers concurrent approvals, a published review
and hidden root cleanup. Run the same command with the filter
`api::agents::tests::publication::` to exercise lost branch and draft
acknowledgements, a changed comparison and required commit statuses. The
two-node fixture exercises continuation after a Cellar handoff using
local storage and mutual TLS. A second handoff interrupts a Git read
after the saved decision. Allow at least a minute for lease expiry.
The replacement owner must finish without a connected browser or
another provider call for that decision.

Run the same command with the filter `api::agents::tests::page_tests::`
to exercise a lost upload reply, encrypted history beyond the inline limit,
interruption on a damaged page, explicit recovery and deletion. Selecting
one archived answer should fetch just its page once each for preview,
admission and the worker.

On a disposable Linux Actions host, use the [required workflow trial](../../crates/crab-server/CELLAR.md#agent-command-qualification)
to follow a failed check from the PR through a reviewed repair in Chromium.
It uses the loopback model and separate guests for an advisory run and
two required checks. The [browser trial](../../crates/crab-server/CELLAR.md#offline-agent-browser-trial)
uses a dedicated Agent host for a small Rust and React repair.

### Verify a server conversation in Chromium

From the repository root, run the following with the built UI, Pi and
Chromium installed. The default run uses a loopback model.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib -- \
  --ignored --exact api::agents::tests::qualify_synthetic_ask_in_chromium --nocapture
```

Expect a citation for line 2 of the synthetic file `asset`, a follow-up
after reload and an aggregate usage report matching three saved decisions.
The browser deletes the conversation after verification.

**A paid run sends the synthetic prompt, file excerpt and conversation to
DeepSeek.** Only after approval, verify the [model and peak rates](https://api-docs.deepseek.com/quick_start/pricing/).
The trial assumes `deepseek-flash` maps to V4.1-Flash-1214 with at most
$0.30 per million input tokens and $1.20 per million output tokens. Set
`CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE` for that command only to the absolute
path of a private file containing just the key. Confirm the test reports
`Qualifying paid DeepSeek Ask`. It limits the session to 16,000 input tokens,
1,024 output tokens, one tool call and $0.01. A fresh invocation can incur
another charge.

### Verify a synthetic Develop change

Use the same UI, Pi and Chromium installation, with Git, Python 3.11
and a Rust 2024 compiler available through `rustup which rustc`.
Set `PLAYWRIGHT_BROWSERS_PATH` to the Chromium installation directory
used by Playwright. From the repository root, run the loopback trial first.

```sh
env -u CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE RUST_MIN_STACK=8388608 \
  cargo test -p crab-server --locked --lib -- --ignored --exact \
  api::agents::tests::qualification::qualify_synthetic_develop_in_chromium --nocapture
```

Expect a failing Rust regression and a missing alert at `base`. The
loopback model reads one file twice and deliberately submits another
file's version. Crab must refuse the whole batch. The model then uses
the returned reference to submit the correction. Chromium
opens issue 1, requests a fix and reloads the exact three-file review.
Both `review` and `published` must pass the regression, show the alert and
allow a valid save. The [verifier](../../crates/crab-server/tests/agent_validation.py)
accepts only the fixed fixture bytes before running local code. The trial
compares the reviewed bytes with a Git fetch and checks that `main` stayed
unchanged. For recovery and merge policy, run the
[cold restore trial](../../crates/crab-server/CELLAR.md#verify-a-rust-and-react-fix).

**A paid Develop trial needs separate approval.** It sends a synthetic
issue, Rust and React files, test specification, tool results and Git IDs
to DeepSeek. Verify the model and rates above, then replace `-u` and the
variable name with `CRAB_AGENT_QUALIFY_DEEPSEEK_KEY_FILE=/absolute/private/key-file`
for that invocation only. Expect `Qualifying paid DeepSeek Develop`. One
turn allows seven tool calls (five planned and two for recovery), 80,000
input tokens, 3,000 output tokens and $0.03. Corrections count against
those limits. Crab never retries a paid request automatically. A rerun
can incur a new charge.

## Run the deterministic check

1. From the repository root, [build the embedded UI](../../crates/crab-server/README.md)
   and the Rust example. The UI is a build prerequisite of `crab-server`.

   ```sh
   npm ci --prefix packages/ui
   npm run build --prefix packages/ui
   cargo build --locked -p crab-server --example qualify_agent
   cargo test --locked -p crab-server --example qualify_agent
   ```

2. Install the pinned Pi dependencies and run the offline checks.

   ```sh
   npm ci --prefix packages/agent-worker --ignore-scripts
   npm run typecheck --prefix packages/agent-worker
   npm test --prefix packages/agent-worker
   npm run qualify --prefix packages/agent-worker
   ```

3. Expect one edit from red to blue at version 1, an unchanged replay,
   a rejected divergent request and 54 passing crash cases. The harness
   reports resident memory in KiB and fixture token counts. It deletes
   its temporary storage on exit.

The [harness](test/qualify.mjs) counts calls outside the three processes it
interrupts. [Pi](worker.ts) requests a read, an edit and a summary. The
[Rust supervisor](../../crates/crab-server/examples/qualify_agent/main.rs)
releases a decision only after the [Cell](../../crates/crab-server/examples/qualify_agent/owner.rs)
acknowledges it. The fixture allows one extra request only for a response
lost before the decision save.

## Optional paid check

Verify that [DeepSeek's model mapping](https://api-docs.deepseek.com/quick_start/pricing/)
still maps `deepseek-flash` to the approved DeepSeek-V4.1-Flash-1214.
With `DEEPSEEK_API_KEY` in the local environment, run from the repository root.

```sh
npm run qualify --prefix packages/agent-worker -- --live
```

This sends synthetic data to [Chat Completions](https://api-docs.deepseek.com/api/create-chat-completion/).
The launcher passes the key only to the Rust supervisor. The [gateway](../../crates/crab-server/examples/qualify_agent/gateway.rs)
allows three requests, each with at most 8 KiB of JSON input and 512 output
tokens. It stops on an unconfirmed charge. A fresh invocation creates a new
session and can incur new charges.

Expect usage for all three decisions, a streamed answer after cold recovery,
and identical receipts when the harness replays the task without the key.
The paid run interrupts the supervisor after the edit and restarts the Cell
owner with empty local state. See the [live qualification results](../../crab/docs/architecture/crab-agent.md#live-deepseek-qualification-on-2026-12-25).
