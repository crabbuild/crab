# Commit statuses and required checks

CI systems can report compact commit statuses or detailed check runs. The
direct reporting API requires a reachable commit and repository write access.
GitHub Actions uses the separate signed workflow endpoint below.

## Report a commit status

Use Basic authentication with a scoped write token:

```http
POST /api/repos/your_team/your_project/statuses/0123456789012345678901234567890123456789
Content-Type: application/json
Authorization: Basic base64_encoded_crab_and_token
```

```json
{
  "request_id": "01931b9e-4b3c-7b2a-b9f0-0123456789ab",
  "context": "ci/test",
  "state": "success",
  "description": "All checks passed",
  "target_url": "https://ci.example.com/runs/1234567890123"
}
```

State is `pending`, `success`, `failure`, or `error`. Context matching is case-insensitive. The newest report replaces the visible result for that context; replaying an older request returns its original record without replacing newer state.

`GET /api/repos/{owner}/{name}/commits/{sha}/status` returns the latest context results and combined state.
For a completed pull request, pass `?pull={number}` to read the exact recorded
source head or the published tested SHA. The same read scope applies to the
check run list and detail. Repository access and commit admission for reporting
still apply to writes.

Status limits include 1,000 submissions per commit, 128 retained contexts, 140 description characters, a 2 KiB target URL, and an 8 KiB request body. Target URLs require HTTPS, except loopback HTTP during local development.

## Create and update a check run

| Method and route | Purpose |
| --- | --- |
| `POST /api/repos/{owner}/{name}/check-runs` | Create a run for a reachable commit |
| `GET /api/repos/{owner}/{name}/commits/{sha}/check-runs` | List runs |
| `GET /api/repos/{owner}/{name}/commits/{sha}/check-runs/{id}` | Read one run |
| `PATCH /api/repos/{owner}/{name}/commits/{sha}/check-runs/{id}` | Update a run created by the same identity |

Runs progress from `queued` to `in_progress` to `completed`. Completed runs require one conclusion: `success`, `neutral`, `skipped`, `failure`, `cancelled`, `timed_out`, or `action_required`. Completed runs cannot reopen.

Each output can contain:

- A required title
- Markdown summary and optional Markdown text
- Up to 50 steps with bounded plain-text logs
- Up to 50 file and line annotations

Encoded output can contain at most 192 KiB. Requests can contain at most 256 KiB. A commit retains at most 100 runs. Lists default to 30 and accept 1 to 50 with an exclusive `before` cursor.

## Publish SARIF findings

Send `POST /api/repos/{owner}/{name}/check-runs/sarif` with repository Write
access or a repository-scoped write token using Basic authentication
(`crab` as the username). The JSON body supplies `request_id` (UUID),
`head_sha` (exact commit), `category` (stable scanner name), and `sarif`
(the SARIF 2.1.0 JSON object). Pass `?pull={number}` for the existing
authorized live fork-head scope. Resend the same request ID and normalized
findings to recover a lost response.

A report creates the completed check `Code scanning / <category>`.
It fails on errors by default. Use `"fail_on":"warning"` to fail on errors
and warnings. A run that reports unsuccessful execution also fails the check.
To require the scan before merging, add that exact check name to branch
protection or a ruleset. Provider-bound checks still require their configured
reporting integration.

The request limit is 1 MiB with at most 50 current findings across all runs.
The normal check-output size limits apply. Successful runs include an explicit
results array, including an empty array for a clean scan. Report findings with
inline text or Markdown messages. Emit explicit severity when a finding uses
external rule components or the run supplies invocation-level rule overrides.
Crab counts current findings and uses the first resolvable file and line per
finding. For absolute file URIs, supply `checkout_uri` or a `%SRCROOT%`
mapping. Unmapped or unlocated findings still count and appear in the check
details. PR **Checks** links annotations from a branch in the repository to
the reported commit and line.

PR **Checks** also compares a head or tested merge report to the exact base
shown in that view. The details API accepts `baseline=<sha>` for any readable
base commit in the repository. Crab uses the latest SARIF upload for that
commit from the same reporting identity and category. Scanner execution must
have completed on both commits with the same tool set. Findings can still
cause either check to fail.

Crab matches findings by tool, rule, and SARIF fingerprint. It uses
`partialFingerprints.primaryLocationLineHash` with the repository-relative
path when available and falls back to full fingerprints. Findings without
usable evidence and duplicate fingerprints with ambiguous matches remain
unclassified. The comparison shows counts for every finding and labels
source annotations. Required checks still use the conclusion of the scan for
the exact commit being evaluated.

## Browse repository scan history

Open **Security** to choose a branch and inspect its scan reports outside a
pull request. The branch tip shows its own report count. Older results are
displayed with their scanned commit and link to the source at that commit.

`GET /api/repos/{owner}/{name}/code-scanning/history` requires repository
membership. It defaults to the default branch and accepts `branch` as a full
`refs/heads/...` name. The server examines up to 30 first-parent commits
by default (`limit` accepts 1–50). Each page includes the exact branch tip,
its report count, scanned commits in that window, and a `next` cursor when
more commits exist. A page can have zero reports and still have older commits.
The cursor binds to the repository, branch, and tip. A branch move invalidates
the cursor. Start at the latest commits to refresh the view.

Add `scans_only=true` to commit check lists or individual check reads to
select reports ingested through SARIF. The detail keeps the original report
output and exact commit.

## Send repository webhooks

Repository administrators can create, update, pause/resume, rotate secrets for,
and delete outbound webhooks directly in **Settings → Webhooks**, and operators
can also pre-approve up to 20 repository destinations in server configuration.
Each repository supports up to 20 webhooks total.

Choose **Just Git pushes**, **Send all supported events**, or **Let me select
individual events** in the create and edit forms. Individual selection supports
15 event families. Each selected family can deliver all operations or an explicit
subset. All supported events selects the current catalog with all its operations;
new event families require a settings update. Existing subscriptions keep their
saved selection.

- **Repository-managed webhooks**: Created in **Settings → Webhooks** (or via
  `POST /api/repos/{owner}/{name}/settings/webhooks`) with a payload URL, active
  toggle, and subscribed events. In authenticated deployments, `auth.state_key_file`
  is required, URLs must use `https://` without embedded credentials or fragments,
  and private, loopback, link-local, or local/internal hosts (and DNS resolutions
  to non-public IPs) are rejected. In local loopback mode (`auth` omitted), `http://`
  and local/private addresses are permitted for end-to-end testing. Updating the
  URL, event selection, or active state preserves the existing signing secret
  unless **Rotate signing secret** (`"rotate_secret": true`) is requested.
- **Operator-approved receivers**: Add up to 20 distinct receivers per repository
  UUID in `server.toml` (requires `auth.state_key_file`):

```toml
[[outbound_webhooks]]
repository = "01900000-0000-7000-8000-000000000101"
url = "https://ci.example.test/events"

[[outbound_webhooks]]
repository = "01900000-0000-7000-8000-000000000101"
url = "https://audit.example.test/events"
```

The sender verifies TLS and does not follow redirects. Each webhook has its own
subscriptions, signing secret, and delivery history. Saving an operator
receiver or rotating a managed webhook's secret replaces the signing secret and
cancels outstanding deliveries for that subscription. Deleting a managed webhook
stops new deliveries and removes it from the repository's webhook list. Removing
an operator endpoint from `server.toml` stops delivery to it as peers take up
the new configuration.

The settings read (`GET /api/repos/{owner}/{name}/settings/webhooks`) lists
configured destinations with opaque IDs (`managed: true` for repository-managed
webhooks, `managed: false` for operator receivers) and includes the selected
destination's subscription, `event_types` (the canonical IDs, labels, descriptions
and supported operations used by the UI), `failed_deliveries` dead-letter count, optional
`circuit_cooldown_seconds`, and recent deliveries. Use `?destination=<id>` with
reads, updates, deletes, configures, disables, and redeliveries. `POST` accepts
`kind` of `create`, `update`, `delete`, `configure`, `disable`, `redeliver`, or
`redeliver_failed` (with optional `since_hours` in `1..=168`).

Each event type keeps its machine-readable `operations` ID list and also includes
`operation_details`, with an `id`, readable `label`, and short `description` for
each operation. The UI uses these labels and explanations in the change picker,
saved selections, and delivery history. For example, `demilestoned` appears as
**Removed from milestone**, and `synchronize` as **Commits updated**. Choose
**Choose specific changes** to show the checklist; **All changes** accepts every
supported operation for that event type. Subscriptions and deliveries still use
the original operation IDs.

Use the family's ID as its boolean subscription field. `push` and `pull_request`
are required fields; other event flags default to `false`. An omitted family in
`operations` accepts all its supported operations. An explicit entry must be a
nonempty subset for an enabled family. Unknown families, unknown operations,
empty sets, and filters on disabled families are rejected. `push` has no operation
filter; `create` and `delete` filter by `branch` or `tag`. Filters apply equally
to managed and operator receivers, including push-driven PR synchronization.
For example, select only issue closures and successful commit statuses:

```json
{
  "kind": "create",
  "id": "01900000-0000-7000-8000-000000000101",
  "url": "https://ci.example.test/events",
  "active": true,
  "push": false,
  "pull_request": false,
  "issues": true,
  "status": true,
  "operations": { "issues": ["closed"], "status": ["success"] }
}
```

| Event ID / subscription flag | Supported operations |
| --- | --- |
| `push` | One committed ref transaction; no operation filter |
| `create`, `delete` | `branch`, `tag` |
| `pull_request` | `opened`, `edited`, `closed`, `reopened`, `ready_for_review`, `converted_to_draft`, `synchronize`, `labeled`, `unlabeled`, `assigned`, `unassigned`, `locked`, `unlocked`, `milestoned`, `demilestoned`, `review_requested`, `review_request_removed`, `team_review_requested`, `team_review_request_removed`, `code_owner_reviews_requested`, `merge_queue_prioritized`, `linked`, `unlinked`, `project_changed`, `project_removed`, `marked_as_duplicate`, `unmarked_as_duplicate` |
| `issues` | `opened`, `edited`, `closed`, `reopened`, `labeled`, `unlabeled`, `assigned`, `unassigned`, `locked`, `unlocked`, `pinned`, `unpinned`, `milestoned`, `demilestoned`, `parent_assigned`, `parent_removed`, `dependency_changed`, `marked_as_duplicate`, `unmarked_as_duplicate`, `project_changed`, `project_removed`, `close_reason_changed` |
| `issue_comment` | `created`, `edited` |
| `pull_request_review` | `submitted`, `edited`, `dismissed` |
| `pull_request_review_comment` | `created`, `edited` |
| `pull_request_review_thread` | `resolved`, `unresolved` |
| `release` | `created`, `published`, `edited`, `unpublished`, `deleted` |
| `release_asset` | `created`, `deleted` |
| `label` | `created`, `edited`, `deleted` |
| `milestone` | `created`, `edited`, `closed`, `opened` |
| `status` | `error`, `failure`, `pending`, `success` |
| `check_run` | `created`, `in_progress`, `completed`, `updated` |

Crab POSTs a JSON object with `repository` (the stable UUID), `delivery` (the
delivery UUID), `occurred_at_ms`, and `data`. `X-Crab-Event` is an event ID from
the table. `X-Crab-Delivery` is the delivery UUID. Verify the raw bytes
with the configured secret and `X-Hub-Signature-256` (`sha256=` plus the
hex-encoded HMAC-SHA256), then deduplicate by delivery UUID before processing.
[Webhook signature guidance](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries)

- `push` contains `data.updates` for one committed branch or tag transaction.
  It covers smart HTTP Git and Crab browser writes, including file commits,
  branch creation and deletion, release tags, fork synchronization, and PR
  merges. Each update contains `ref`, `before`, and `after`. Creation and
  deletion use `null` for the missing side. Private merge-candidate refs and
  Git import traffic stay outside the subscription.
- `create` and `delete` contain `data.ref` (the branch or tag name without
  `refs/heads/` or `refs/tags/`) and `data.ref_type` (`branch` or `tag`). One
  delivery is reserved per created or deleted public ref and sent only after
  its exact Git plan commits. They cover the same publication paths as `push`;
  normal updates to an existing ref emit neither event. Selecting these events
  does not require selecting `push`. Imports and private candidate refs remain
  excluded. Delivery history shows the full ref name. The event names and ref
  fields follow [GitHub's create](https://docs.github.com/en/webhooks/webhook-events-and-payloads#create)
  and [delete](https://docs.github.com/en/webhooks/webhook-events-and-payloads#delete)
  events; the envelope and headers remain Crab's contract.
- `pull_request` contains `data.action`, PR number, title, draft state, version,
  base and head refs and SHAs, `head_repository`, and `merge_commit`. Actions
  include `opened`, `edited`, `closed`, `reopened`, `ready_for_review`,
  `converted_to_draft`, and `synchronize`. A base retarget uses `edited` and
  a merged PR uses `closed` with `merge_commit`. A `synchronize` delivery
  caused by a committed branch update includes `head_change.before` and
  `head_change.after`. The latter is also `head_sha`, the exact new head to
  check. A recreated branch has a null `before`. The `base_sha` describes
  the PR's recorded comparison. A browser head-branch switch emits the
  recorded new comparison without `head_change`.
- `issues` contains `data.action`, `number`, `title`, `state`, `state_reason`,
  and `version`. Lifecycle actions are `opened`, `edited` for title or description
  changes, `closed`, and `reopened`; metadata and collaboration actions are listed above. Closures from merges and commits use the
  same `closed` event as an interactive change.
- `issue_comment` contains `data.action` (`created` or `edited`),
  `subject` (`kind` of `issue` or `pull` and its `number`), `comment` (the
  comment number), and its `version`. This covers ordinary conversation
  comments and comments submitted with a close or reopen. Use the subject and
  comment revision to reconcile current state through the authorized API.
  Discussion bodies and private account identifiers are excluded from payloads.
- `pull_request_review` contains `data.action` (`submitted`, `edited`, or
  `dismissed`), the pull and review numbers, the review `version`, the exact
  reviewed `commit_oid`, and the original `decision`. Subscribe using **Pull
  request reviews**. The event covers published standalone and batched reviews,
  summary edits, and explicit dismissals. Draft saves and retries of a committed
  submission do not enqueue deliveries. Base and head changes that expire
  approvals are reported through the corresponding `pull_request` event.
  The payload excludes review text and dismissal reasons. Delivery history
  shows the reviewed commit and links directly to the review.
  [GitHub review event](https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request_review)

- `pull_request_review_comment` identifies the `pull`, `thread`, optional `reply`
  number (null for the root comment), and comment `version`. Root comments and
  replies use the same created/edited contract. Saving a private pending review
  emits nothing; publishing it atomically queues its public comments and review.
- `pull_request_review_thread` identifies the `pull`, `thread`, and thread
  `version` after resolution or reopening.
- `release` includes `action`, `number`, `tag_name`, `target_oid`, `title`,
  `draft`, `prerelease`, and `version`. Draft creation emits `created` immediately.
  A release created as published emits `created` and `published` only when its
  native Git publication is confirmed. Publishing an existing draft emits
  `published`; withdrawing a published release emits `unpublished`.
- `release_asset` includes `action`, parent `release`, asset UUID `asset`, `name`,
  `size`, SHA-256 `digest`, and the parent release `version`. Only completed
  attachment and committed removal emit events; upload reservations do not.
- `label` includes `action`, `number`, `name`, `color`, and `version` for a
  repository label definition. This is separate from labeling a discussion.
- `milestone` includes `action`, `number`, `title`, `state`, `due_on`, and `version`
  for a repository milestone definition. A state transition uses `closed` or
  `opened`; other actual edits use `edited`. Assignment to a discussion instead
  emits its `milestoned` or `demilestoned` action.
- `status` includes the reported `state`, immutable report `number`, commit `oid`,
  and status `context`. Operation filters match `state` rather than an `action`.
- `check_run` includes `action`, `number`, commit `oid`, `name`, `status`, optional
  `conclusion`, and `version`. Creation emits `created`; a check first reported
  as in progress or completed also emits `in_progress` or `completed`, respectively. Subsequent progress transitions emit
  `in_progress` or `completed`; other updates use `updated`.

Discussion metadata emits one event per changed category (`labeled`, `unlabeled`,
`assigned`, `unassigned`) in the same transaction as the change. A change that
adds several labels emits one `labeled` event, not one per label. Collaboration
operations include an `activity` number for authorized timeline reconciliation;
metadata operations use the discussion's `version`. Read the current discussion
and, when present, its activity through the authorized API to obtain affected
labels, assignees, related issues, reviewers, or projects. Bodies, private draft
text, and provider account identifiers are excluded from these event payloads.
No-op label, milestone, and release edits emit no event. Retried committed
creation/submission requests and rejected mutations enqueue no duplicates.

Upgrade all server replicas before enabling a newly supported event or operation.

A branch update emits one synchronization event per subscribed receiver for
each open PR already tracking that repository and branch when publication
reserves delivery. A private fork's update uses the upstream PR repository's subscriptions
even when the fork has no webhook. The worker skips a PR closed, reopened,
or rerouted before it expands the publication into deliveries. Deleting a
branch emits a push event when subscribed. Delivery is asynchronous, so check the current PR
head before scheduling work that would supersede a newer run.

Publication and delivery are separate. The worker resolves the committed Git
plan before queueing or sending a ref event. An unconfirmed plan is cancelled
after an hour. Delivery retries reuse the UUID (`X-Crab-Delivery`) and payload.
A `2xx` response confirms delivery.

- **Retries and permanent failures**: Transient failures (connection/timeout
  errors, HTTP `408`, `429`, and `5xx`) retry up to 8 times across ~4 hours
  (`10s`, `30s`, `2m`, `5m`, `15m`, `30m`, `1h`, `2h` with deterministic jitter,
  honoring HTTP `Retry-After` on `429` and `503` clamped to `1s..=2h`).
  Non-transient `3xx` and `4xx` responses (`400`, `401`, `403`, `404`, `410`)
  fail immediately without retrying.
- **Destination isolation**: HTTP deliveries fan out concurrently across
  different destinations with a bounded global semaphore (`32` concurrent
  requests). After `5` consecutive transient failures to a destination, its
  circuit opens for `30s..=600s` (exponential backoff) so failing or slow
  endpoints do not delay healthy receivers.
- **Dead-letter retention and bulk replay**: **Recent deliveries** shows the
  selected receiver's entries within the repository's latest 50 deliveries and
  the last ten HTTP outcomes per entry. Failed deliveries remain retained
  separately (up to `500` entries for `7` days) and can be replayed individually
  (`redeliver`) or in bulk (`redeliver_failed` / **Redeliver failed**). Disabling
  a webhook prevents new delivery attempts and cannot recall a request that
  already reached the receiver.
- **Metrics**: `GET /metrics` exposes
  `crab_server_webhook_delivery_attempts_total{status,http_class}`,
  `crab_server_webhook_delivery_latency_seconds`,
  `crab_server_webhook_queue_depth`,
  `crab_server_webhook_oldest_due_age_seconds`, and
  `crab_server_webhook_circuits_open`.
- **Receiver-side contract**: Verify `X-Hub-Signature-256` against the raw request
  body, deduplicate using `X-Crab-Delivery` (delivery is at-least-once and
  retries may arrive out of order relative to newer events), persist or enqueue
  work asynchronously, return `202` or `204` within the 8-second request
  timeout, and reconcile current branch/PR state against Crab's API when
  ordering matters.

## Connect GitHub Actions

Crab accepts signed GitHub.com workflow-run deliveries. An operator can use
one private GitHub App for multiple workflows, or a repository administrator
can use a dedicated push-check connection. Use a GitHub source repository that has the same commits as the Crab repository
and an Actions workflow triggered by pushes to the branches under review.
The Crab public URL must be reachable by GitHub. All serving replicas need
the same `auth.state_key_file`.

1. Open **Settings → Integrations** as a repository administrator. Enter
   the GitHub repository ID and workflow ID, and choose the check name.
   Use `gh api repos/OWNER/REPO --jq .id` and
   `gh api repos/OWNER/REPO/actions/workflows --jq '.workflows[] | [.id, .path] | @tsv'`
   to find the IDs.
   [Repository API](https://docs.github.com/en/rest/repos/repos#get-a-repository)
   · [Workflows API](https://docs.github.com/en/rest/actions/workflows#list-repository-workflows)
2. For a dedicated connection, configure a private GitHub App with the
   displayed webhook URL and secret, read-only Actions repository permission,
   and the **Workflow run** event. Install the app on the source repository.
   A workflow marked **Managed by the server GitHub App** uses the shared
   endpoint and operator-managed signing credential described below.
   [GitHub App registration](https://docs.github.com/en/apps/creating-github-apps/registering-a-github-app/registering-a-github-app)
   · [GitHub workflow-run event](https://docs.github.com/en/webhooks/webhook-events-and-payloads#workflow_run)
3. Push the same commit to Crab and the GitHub source. Open the Crab pull
   request's **Checks** tab to see the workflow and its GitHub logs link.
   If GitHub sends the result before the commit reaches Crab, ensure that
   the commit is reachable on Crab and redeliver from the app's recent deliveries.
   [GitHub redelivery](https://docs.github.com/en/webhooks/testing-and-troubleshooting-webhooks/redelivering-webhooks)
4. To enforce it, edit the target branch rule and select the workflow under
   **Required GitHub Actions workflows**. Each selection binds the rule to the
   connection ID for that workflow. A passed manual or differently scoped
   check cannot stand in for it.

The webhook verifies the signature over the raw request before parsing the
workflow. For dedicated connections, Crab derives the secret from the shared
state key and returns it to a repository administrator on connect or rotate.
Rotate that secret in Crab and update the dedicated GitHub App. Rotation retains
accepted runs. Disconnecting blocks new deliveries and leaves referring branch
rules blocked until edited.
Incoming deliveries are limited to 1 MiB and a repository can have up to 16
CI connections. The pull request shows the workflow's exact head SHA and opens
the corresponding GitHub run. Redelivery is idempotent and older runs and
attempts cannot overwrite the selected result. GitHub `pull_request` workflows
can run against a synthetic merge commit. Head checks use the `push` workflow
result for the matching Crab head.
[GitHub webhook signatures](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries)
· [GitHub workflow triggers](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request)

### Inspect accepted workflow deliveries

In **Settings → Integrations**, select **Recent deliveries** for a connected
workflow. Repository administrators can see its latest 50 accepted reports,
newest first. Each entry shows the receipt ID, Crab commit, GitHub run and
attempt, and whether the report changed the check. A report that already
matches the stored check or arrives after a newer result is marked **Check
unchanged**. Sending the same receipt again leaves one entry.

`GET /api/repos/{owner}/{name}/settings/integrations/{connection}/deliveries`
returns the same summaries. History starts with reports accepted after all
serving peers receive this update. It omits unrelated workflow events and
rejected requests. Use the GitHub App's delivery log to diagnose or retry a
failed request. Secret rotation retains history, and disconnecting deletes the
connection's history. [GitHub App delivery log](https://docs.github.com/en/webhooks/testing-and-troubleshooting-webhooks/viewing-webhook-deliveries#viewing-webhook-deliveries-for-github-apps)

### Configure the server GitHub App

Configure one private GitHub App with **Actions: Read and write** permission
and subscribe to **Workflow run**. Set its webhook URL to
`https://git.example.com/webhooks/github-actions/app` using Crab's public HTTPS
origin. Save the same webhook secret in the App and in a private file mounted
on every Crab replica. Use a randomly generated secret of 32–512 visible
ASCII characters. Install the App on the source repositories. Mount its
private key on each replica and configure the exact repository, installation,
workflow and trusted branch bindings:

```toml
[github_actions]
app_id = 7
private_key_file = "/run/secrets/github-actions.pem"
webhook_secret_file = "/run/secrets/github-actions-webhook"

[[github_actions.bindings]]
crab_repository = "01900000-0000-7000-8000-000000000001"
installation = 42
github_repository = 123
workflow = 456
branch = "main"
```

Each installation, GitHub repository and workflow tuple can route to one Crab
repository. Add another binding for each workflow the App should report.
Crab validates the App signature before looking up that tuple. The signature
authenticates the installation claims, and required checks still use the exact
Crab commit and connection. The App's signing secret stays with the operator.
To rotate it, update GitHub and the mounted files, then restart all serving
replicas. Redeliver any reports interrupted by the rollout.

Upgrade all replicas together and point the App at the shared URL. Existing
queue-dispatch connections use the App route after upgrade. A standalone
connection can switch by setting up queue dispatch after the operator adds its
binding, or by disconnecting and connecting it again. Switching to the App
requires a fresh signed head result. Clearing queue dispatch retains App
signing for head reports. Use **Disconnect** to revoke a connection and block
its use in branch rules.

The RustFS CI gate runs two standalone servers with an App signing fixture.
It verifies that a manual check with the same name, an unbound installation,
an older commit, and a downgraded reviewer cannot authorize a protected merge.
It uses authenticated scale-down to transfer ownership, retries an unread
merge reply through the surviving replica, and fetches the exact checked
commit using stock Git. A live App installation exercises delivery from
GitHub and remains part of deployment qualification.

### Start GitHub Actions for a merge queue candidate

In Crab, select **Set up queue dispatch** on an authorized connection. The
server requests an installation token scoped to that repository and to Actions.
Use a private Actions repository to test private Crab source. Define the
workflow on the default branch and the bound branch. Store Crab's canonical
HTTPS origin without a trailing slash in the Actions variable `CRAB_ORIGIN`.
Save the displayed checkout token as the Actions secret
`CRAB_QUEUE_READ_TOKEN`. Continue reporting signed head checks through the same
required connection. Use a separate Actions secret name in each workflow if
several connections share the Actions repository. Rotate the Actions secret
when changing dispatch settings or rotating the queue checkout token.

Add the dispatch trigger and job below to the connected workflow. Keep its
existing push trigger and run the push jobs only on push events. Add your
project's test steps after checkout so the checkout credential is out of scope
when project code executes. The endpoint serves Git objects reachable from the
active candidate. Git LFS and Xet hydration require separate access.

```yaml
run-name: ${{ github.event_name == 'workflow_dispatch' && format('Crab queue {0} {1}', inputs.crab_commit, inputs.crab_dispatch) || github.event.head_commit.message }}
'on':
  workflow_dispatch:
    inputs:
      crab_commit:
        required: true
        type: string
      crab_dispatch:
        required: true
        type: string
      crab_source:
        required: true
        type: string
jobs:
  queue:
    if: github.event_name == 'workflow_dispatch'
    permissions: {}
    runs-on: ubuntu-latest
    steps:
      - name: Check out the exact Crab candidate
        shell: bash
        env:
          CRAB_ORIGIN: ${{ vars.CRAB_ORIGIN }}
          CRAB_SOURCE: ${{ inputs.crab_source }}
          CRAB_COMMIT: ${{ inputs.crab_commit }}
          CRAB_QUEUE_READ_TOKEN: ${{ secrets.CRAB_QUEUE_READ_TOKEN }}
        run: |
          set -euo pipefail
          [[ "$CRAB_ORIGIN" == https://* ]]
          [[ "$CRAB_SOURCE" == "$CRAB_ORIGIN"/ci/queue/* ]]
          [[ "$CRAB_COMMIT" =~ ^[0-9a-f]{40}$ ]]
          auth=$(printf 'crab-ci:%s' "$CRAB_QUEUE_READ_TOKEN" | base64 | tr -d '\r\n')
          echo "::add-mask::$auth"
          git init .
          GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=http.extraHeader \
            GIT_CONFIG_VALUE_0="Authorization: Basic $auth" \
            GIT_CONFIG_KEY_1=http.followRedirects GIT_CONFIG_VALUE_1=false \
            git -c protocol.version=2 fetch --depth=1 "$CRAB_SOURCE" "$CRAB_COMMIT"
          git checkout --detach FETCH_HEAD
          test "$(git rev-parse HEAD)" = "$CRAB_COMMIT"
```

Crab binds the candidate to the returned GitHub run ID. It can recover a lost
response from the dispatching App's run title or a matching signed delivery.
Candidate checks link to the bound run. The GitHub run's `head_sha` describes
the workflow definition branch. Crab uses the dispatch's candidate SHA as the
tested commit. A superseded or published candidate loses checkout access.
[GitHub workflow dispatch API](https://docs.github.com/en/rest/actions/workflows?apiVersion=2026-03-10#create-a-workflow-dispatch-event)
· [GitHub App installation authentication](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation)

For a private organization fork, configure the connection on the upstream Crab
repository. Include `crab/pulls/**` in the GitHub workflow's `push` branches and
test the pushed revision. Copy the **GitHub Actions mirror refspec** from the
open Crab pull request's **Checks** tab. Fetch the fork commit locally, then run
`git push <github-remote> <copied-refspec>` for the connected GitHub repository.
Restrict writes to the mirror and review workflow changes before pushing a fork
commit. The GitHub repository and workflow are trusted to report the result.

The mirror branch includes the upstream Crab repository UUID and pull request
number. Crab verifies that the signed delivery comes from the configured GitHub
repository and that the SHA matches the fork's current head or its recorded
merged head. A new result for an outdated head is rejected. Retries of an
already accepted delivery remain idempotent. After the fork branch moves, copy
the updated refspec and push the new commit to run its checks. If the fork
branch was rebased, fetch the current mirror branch before updating it with
`--force-with-lease`.
[GitHub push workflow trigger](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)

## Connect a CI pipeline

Crab can start an operator-authorized CI pipeline for each ready pull request,
including open PRs when a connection is first enabled. It also runs on active
merge-queue candidates when the target branch requires the connection. Crab
starts a build of a pinned control commit, and the trusted job fetches the exact
Crab SHA over Git HTTP. A private PR does not need a copy on another Git host.
Each result links to its provider build on the PR **Checks** tab. **Settings →
Integrations → Recent runs** shows dispatch IDs and results. Buildkite is the
supported pipeline provider, and CodeRabbit is the supported advisory reviewer.

The operator binds each pipeline to one Crab repository. Add the same bindings
to every serving replica and configure the same shared `auth.state_key_file`
used for the other integrations. Each binding names its provider and that
provider's settings:

```toml
[[pipelines]]
provider = "buildkite"
id = "01900000-0000-7000-8000-000000000010"
crab_repository = "01900000-0000-7000-8000-000000000001"
organization = "example"
pipeline = "crab-ci"
pipeline_id = "01900000-0000-7000-8000-000000000020"
branch = "main"
commit = "013daa72080c3ab4c97781608257c9055ebf78f19"
token_file = "/run/secrets/crab-buildkite-token"
```

Replace the IDs and pinned commit with the real binding, pipeline, and control
repository values. Changing the pipeline identity or control revision requires
reconnecting it before new results can satisfy policy. When using it as a
required check, update the branch rule to select the new connection.

In **Settings → Integrations**, select the pipeline, name the check, and
optionally choose an **Advisory review**. Save the displayed checkout token as
`CRAB_CI_READ_TOKEN` in the trusted checkout environment. Configure
`CRAB_ORIGIN` there as the canonical Crab HTTPS origin. Every build receives:

| Variable | Value |
| --- | --- |
| `CRAB_HEAD_SHA` | The PR head or merge-queue candidate to test |
| `CRAB_BASE_SHA` | The PR comparison base. Empty for a candidate |
| `CRAB_HEAD_URL` | Git URL scoped to the commit under test |
| `CRAB_BASE_URL` | Git URL scoped to the comparison base. Serves PR heads only |
| `CRAB_REVIEW_URL` | Review report URL. Empty without a reviewer and for candidates |

The URLs are under `https://git.example.com/ci/runs/` and accept only the
connection's tokens. Copy [`crab_ci.py`](../examples/ci/crab_ci.py) into your
trusted control repository. Its checkout command initializes a new directory
and verifies the fetched SHA. A passed result counts only after the trusted
step reports the tested SHA to the provider, as shown for each provider below.
Configure failing tests to stop the step before it reports the SHA. Keep
provider agent credentials and all checkout and review secrets out of the
isolated process that executes PR code. For projects that require LFS or Crab
file hydration, provide separate, read-only payload access. The scoped checkout
serves Git objects.

### Buildkite

Use a private Buildkite pipeline whose control repository and pipeline
configuration can be edited only by trusted maintainers. Give the server a
Buildkite API token for the organization with `read_builds` and `write_builds`
scopes, and store it in a private file mounted on each replica. Crab records the
dispatch ID in the build's `crab-dispatch` meta-data and accepts only API builds
of the pinned pipeline, branch, and commit that carry it. Use the following in
the trusted test step:

```sh
python3 crab_ci.py checkout crab-source
unset CRAB_CI_READ_TOKEN
# Execute your tests against crab-source in the pipeline's isolated test environment.
# After the tests pass, the trusted wrapper records the SHA:
buildkite-agent meta-data set crab-tested-sha "$(git -C crab-source rev-parse HEAD)"
```

[Buildkite Builds API](https://buildkite.com/docs/apis/rest-api/builds)

### Add an advisory CodeRabbit review

Select CodeRabbit under **Advisory review** to receive a separate reporting
token. Save it as `CRAB_REVIEW_TOKEN` and an Agentic API key as
`CODERABBIT_API_KEY` in a separate trusted review step. Install a CodeRabbit
CLI release with agent mode line ranges (0.9.0 or later). Set
`CODERABBIT_REGION=eu` for an EU account. Run `python3 crab_ci.py review` in
the control repository. The helper fetches the comparison, runs the CLI, and
posts a bounded summary and file annotations. Set the review step to soft fail
so an unavailable review does not change the required pipeline result. The
review runs on PR heads. The candidate build receives an empty review URL.
Enabling the review sends the selected source changes to CodeRabbit.
[CodeRabbit headless CLI](https://docs.coderabbit.ai/cli/headless-cli-integration)

### Require a pipeline result

To require CI, select the connection under **Required CI connections** in the
branch rule. A passed result needs the expected pipeline, control revision,
dispatch ID, and tested SHA. The review result is advisory. Crab polls active
builds through the provider API. Crab does not rely on an idempotent create:
after a lost create reply it looks up the dispatch ID and never starts a second
build. If the build cannot be recovered, the check requires attention and links
its dispatch ID in the check details. Use **Rerun check** from **Recent runs**
for a completed PR head that still matches its comparison. Rotating the
connection credentials revokes older checkout and reporting access and starts
fresh checks on the current targets.

## Evaluate required checks

For each named Crab context, the latest commit status and latest Crab check run must
both pass when both exist. A single existing report can satisfy the rule. The
merge panel shows both reports, their source, reporter and outcome. The panel
identifies the exact PR head or merge candidate that must pass, including while
results are missing. On fork PRs the head link opens the fork's commit. A
required CI connection needs a completed successful result from that active
connection for the exact same head. Neutral, skipped, pending, disconnected,
and missing connection results block merge.

| Latest result | Required-check state |
| --- | --- |
| Status `pending`, or run `queued` or `in_progress` | Pending and blocks merge |
| Status `success` | Success |
| Named Crab check run conclusion `success`, `neutral`, or `skipped` | Success |
| Required provider connection conclusion `success` | Success |
| Missing, `failure`, `error`, or any other completed run conclusion | Unsuccessful and blocks merge |

Each `merge_requirements.checks` entry retains the required name's summary fields
and tested `head_sha`. When a name has both report types, the top-level fields
describe the strongest blocker and `additional_report` contains the other
report. A missing named result accepts a Crab commit status or check run.
Candidate requirements use the same report shape.

The server reads the named statuses, check runs, and provider-bound results for
the head and any tested candidate in one Repository Cell transaction. A new head
starts with missing checks. Publication refreshes required checks immediately
before attempting the ref edit. A recorded receipt proves a previous publication
even if policy or check results have since changed.

Update the repository Cell peers and bundled UI together for the check snapshot
read. Rules containing only named Crab contexts retain their existing storage
representation.
