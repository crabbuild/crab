# Commit statuses and required checks

CI systems can report compact commit statuses or detailed check runs. The
direct reporting API requires a reachable commit and repository write access.
Crab can also start a connected pipeline and record its result, as described in
[Connect a CI pipeline](#connect-a-ci-pipeline).

| CI task | API |
| --- | --- |
| Report a single result for a commit | [Commit status](#report-a-commit-status) |
| Track a run as it progresses | [Check run](#create-and-update-a-check-run) |
| Publish code scanning results | [SARIF findings](#publish-sarif-findings) |
| Explain a blocked merge | [Required checks](#evaluate-required-checks) |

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

```mermaid
sequenceDiagram
    participant CI as CI worker
    participant C as Crab Server
    CI->>C: Report ci/test pending, request A
    CI->>C: Report ci/test success, request B
    CI->>C: Retry request A unchanged
    C-->>CI: Original pending record
    CI->>C: Read latest status
    C-->>CI: ci/test is still successful
```

State is `pending`, `success`, `failure`, or `error`. Context matching is case-insensitive. The newest report replaces the visible result for that context; replaying an older request returns its original record without replacing newer state.

`GET /api/repos/{owner}/{name}/commits/{sha}/status` returns the latest context results and combined state.
For a completed pull request, pass `?pull={number}` to read the exact recorded
source head or the published tested SHA. The same read scope applies to the
check run list and detail. Repository access and commit admission for reporting
still apply to writes.

Status limits include 1,000 submissions per commit, 128 retained contexts, 140 description characters, a 2 KiB target URL, and an 8 KiB request body. Target URLs require HTTPS, except loopback HTTP during local development.

## Require a dataset quality check

1. Open **Datasets → Profile → Quality report** at a trusted commit.
   Use a complete, non-empty profile with explicit JSONL or Parquet paths.
   For uniqueness, run **Check duplicates** first and resolve duplicates.
2. Expand **Require a quality check**. Choose daily or Monday runs at
   05:30 UTC and an allowed increase in missing values in percentage
   points. Choose the maximum percentage decrease in rows (default 0%).
   Inspect the approved files in order. Download the workflow and review it before committing it to
   `.github/workflows/dataset-quality.yml` on the default branch.
3. Use an approved Linux runner with Python 3, SQLite, `datasets==5.2.0`
   and PyArrow. Use a clean checkout with materialized files and no symlinks. Preview the [pull request](#pull-request-openings)
   and [schedule](#scheduled-runs) plans. Sign the PR plan with updates
   enabled and approve the selected cron line. Only trusted same-repository
   branches can run the PR check.
4. Require the approved workflow by UUID in branch protection. Open a PR
   that removes a field. Check that merging is blocked. Restore the field
   and check that the new comparison passes. Open **Actions → Schedule**
   after the next run to inspect drift at the latest approved branch tip.

The inline contract pins the baseline commit, observed types, missing
counts, class names, row decrease limit, optional uniqueness rule and file
order. The runner resolves the checked-out split from a version 1 Crab
manifest without builder options, README configs or inferred local paths.
A changed definition, path list, class mapping, unsupported option or
unreadable pointer fails the job. Review and reapprove changes to membership
or labels. The default check compares top-level types and class names.

For nested or class-labeled data, **Scan for detailed checks** reads
a pinned split locally through 10,000 rows (100 pages and 16 MiB).
For 10,001 to 250,000 rows Crab Server scans up to 512 pages and 256 MiB
of serialized rows within 25 seconds. It returns class counts and nested field signatures
without row values. A failed scan blocks detailed workflow downloads.
Clear the scan to retry or use top-level checks alone.

The workflow compares
the set of observed nested paths and types across the split, with array
positions grouped together. It also restricts the absolute change in each
declared class ID’s share of all rows, in percentage points. Review nested
field names before sharing. Candidate class IDs must be integers in range.
The scan allows 16 levels and 256 nested signatures. Contracts must fit
6,000 bytes before encoding and 16 KiB with the check script.
Scheduled runs report drift in Actions.
Only the PR run supplies required merge evidence.

## Compare pinned retrieval results

Run the [retrieval checker](../examples/ci/retrieval_checks.py) in a trusted
control checkout with Python and `requests`. The default job returns a
JSON report and an exit code. Use `--confirm` only in a trusted pipeline
that requires retrieval evidence. Keep the script, judgments and runner settings outside
the candidate's control. Never execute candidate code in this job.

1. Have a writer [prepare exact search](repository-apis.md#exact-vector-search)
   at the base and candidate commits. Include a stable unique key in the
   stored columns. Record both 40-character Git IDs and both 64-character
   `spec` values from those completed builds. Use lowercase hex.
2. Save a reviewed policy in the control checkout. Each query has one
   slice, a list of relevant keys and a vector for each model. All keys
   must share one type, signed integers or nonempty text. Match the model,
   revision and dimension on each side. Start with the
   [example policy](../examples/ci/retrieval_policy.json) for two
   `survey` builds with two-dimensional vectors. The example judges key 4
   as relevant to `[5, 1]`. Replace it with approved judgments for your split.
3. Give the job a repository Git read token in `CRAB_READ_TOKEN`. Use the
   trusted HTTPS origin, repository and pins from step 1. From the control
   checkout root, run the command below with the policy saved as
   `queries/survey.json`. Plain HTTP is limited to numeric loopback for tests.

```sh
python3 crates/crab-server/examples/ci/retrieval_checks.py \
  --server "$CRAB_ORIGIN" --repository team/private \
  --base "$CRAB_BASE_SHA" --candidate "$CRAB_HEAD_SHA" \
  --base-spec "$BASE_SPEC" --candidate-spec "$CANDIDATE_SPEC" \
  queries/survey.json
```

The checker uses binary normalized discounted cumulative gain (nDCG).
Each relevant hit receives `1 / log2(rank + 1)` at one-based rank. Divide
the sum by the best possible sum for up to `k` relevant hits. Mean scores
must meet the positive candidate floor and stay within the allowed drop
from base, both overall and in **every** slice. Both thresholds use a
zero-to-one scale. Store the report privately. It includes model identities,
pins, policy digest, slice scores and regressing query labels.

| Exit | Meaning |
| --- | --- |
| 0 | All comparisons passed. |
| 2 | A quality threshold failed. Inspect the JSON report. Invalid command-line syntax also exits 2 without a report. |
| 1 | Policy, authorization, transport or response validation failed. No score is certified. |

Treat every nonzero exit or missing report as a failed job. Limit the
policy to 4 MiB, 1–32 queries and `k` of 1–100. Each judgment requires
two sequential exhaustive reads. The runner performs no retries, follows
no redirects and uses a 35-second request timeout. Set a job deadline.
Use the [private fixture](../../../crab/docs/architecture/lancedb-enterprise-plan.md#reproduce-the-first-changes)
to verify a known regression and repair.

### Require retrieval evidence

Prepared search defaults to exact ranking. For fixed IVF routing add
`"nprobes": 1` through `15` to the policy and regenerate the pin. The runner
checks key uniqueness exhaustively before scoring the routed results.
A pinned release requires the evaluated k and probe count on both query
APIs. Exact accepts an omitted count or 16. Filters, row seeds and nonzero
offsets require separate evaluation and return conflict. Releases without
a recorded k fail closed. Promote new evidence before switching traffic.


1. Use a dedicated [trusted pipeline](#require-policy-results-from-a-trusted-job).
   Set `configuration.policies` to `["retrieval"]`. Generate a pin from a
   trusted checkout with `python3 crates/crab-server/examples/ci/retrieval_checks.py --print-pin policy.json`.
   Paste it into **Retrieval policy pin** in the repository integration
   form or send it as top-level `retrieval` alongside `configuration`
   on the repository's configure request. Require the connection ID on
   the destination branch. Restrict the job to a control checkout. Keep
   the read token separate from the pipeline confirmation token. For
   prepared search, prepare both commits before dispatch.
2. Pin `CRAB_ORIGIN` and `CRAB_RETRIEVAL_POLICY_SHA256` in the control job.
   The latter is the lowercase SHA-256 of the exact policy file bytes.
   The server checks the runner and policy digests and the ordered query
   IDs, slices, split and k. The runner digest covers `retrieval_checks.py`
   followed by `lance_release.py`. The server recomputes the overall and
   per-slice verdicts from integer millionths of nDCG. Use at most six decimal places for
   thresholds. Scores and judgments still depend on the trusted runner.
   Rotate the connection and required ID when changing a pin. Shared
   organization connections cannot carry this repository-local policy.
3. Use the dispatch's `CRAB_RUN_URL`, `CRAB_HEAD_SHA` and `CRAB_BASE_SHA`
   with `CRAB_CI_TOKEN`. For a synthetic merge candidate the base input
   is empty. Set `CRAB_RETRIEVAL_QUEUE_BASE` independently to the prospective
   parent and pass that SHA to `--base`. Add `--confirm` to the command above.
   Same-repository comparisons only. A fork cannot supply the second pin.
4. Check **Retrieval quality** on the PR. A failing query shows the two
   scores and the first relevant hit on each side, when present. The links
   reopen the exact source row under current repository permissions.
   Use opaque query and slice labels. Every repository reader can see them.
   Keep the full report private.

The confirmation requires distinct base and candidate commits and preparation IDs.
It includes digests of the policy,
runner and report. It shares the 4096-byte confirmation limit. Shorten
labels or reduce the number of judgments if it does not fit. Missing or
invalid evidence cannot satisfy the connection. A failed score confirms
a failure and exits 2. Replaying a different verdict on that run fails.
Re-evaluate after either revision changes.

### Evaluate a version-controlled native suite

Use the [native suite example](../examples/ci/native_retrieval.json) for one
Git-backed Lance split with a local [IVF_FLAT index](repository-apis.md#native-indexed-vector-retrieval).
Commit it as the regular file `.crab/retrieval.json` on the protected default
branch before enabling the requirement. Give reviewers access only to suitable
test vectors and labels. Anyone with repository read access can read this file.
Keep private judgments in a separate trusted evaluation job.

| Input | Version 1 contract |
| --- | --- |
| `config`, `split`, `field`, `key`, `metric` | Same split and unique key on both revisions. Metric must match both indexes. Use signed integer or text judgments. |
| `model`, `revision` | Reviewed embedding identity. The native index cannot independently prove the model that produced the vectors. |
| `queries` | 1–32 unique query IDs, each with a slice, one vector for both sides and distinct relevant keys. |
| `k`, `min_score`, `max_drop` | Same binary nDCG gates as prepared search. Each slice and the overall mean must pass. |
| Git inputs | Full SHA-1 commit IDs. The runner reads the base blob, checks the candidate has the identical entry, and checks the operator-pinned digest before confirmation. |

Run the trusted scripts from this checkout. Set `OBJECTS` to an
operator-managed Git repository containing the base and candidate objects,
including their trees and suite blob. A bare mirror works. Fetch with trusted
credentials before evaluation. Never check out a PR or execute candidate
code in the control job. Use the repository read token, trusted origin and
run variables from [required retrieval evidence](#require-retrieval-evidence).

```sh
python3 crates/crab-server/examples/ci/retrieval_checks.py \
  --native-git "$OBJECTS" --server "$CRAB_ORIGIN" --repository team/private \
  --base "$CRAB_BASE_SHA" --candidate "$CRAB_HEAD_SHA" --confirm
```

Use `retrieval` for ordinary PRs. Generate the [connection pin](#require-retrieval-evidence)
with `python3 crates/crab-server/examples/ci/retrieval_checks.py --print-pin .crab/retrieval.json`
from the trusted checkout. No prepared specifications are needed.
The two specification digests identify the native Git commit, split, table
version, key, field and metric. Each query sends one POST with two bounded
scans. A missing index, partial top-k, duplicate key, changed metric or
incomplete response cannot confirm success. Budget up to 64 worker scans
and 1 GiB of worker input for 32 queries. Start small and set a job deadline.
The 4 KiB confirmation limit also applies. For a suite change, review and
install a new baseline under separate administrator control, rotate the
trusted job revision and policy digest, and rerun affected checks. A PR
cannot relax the suite used to judge itself.

### Promote and roll back a protected Lance release

This pilot uses the protected default branch of a dedicated repository as
the active release. **Promotion replaces the entire Git tree**, including
code, models and other tables. Only the suite's declared split receives
a retrieval check. Require separate review for the rest of the tree.
Do not use a repository with independent changes on its release branch.

1. Configure a dedicated repository pipeline with
   `"policies":["retrieval_release"]` and the native suite pin above.
   Use a separate connection for ordinary retrieval checks.
   Require the release connection ID on
   the default branch and require review of the proposed tree. Enable
   **fast-forward only**. Use direct PR merges without a merge queue.
   Run the native command above with **`--release --confirm`**. Ordinary
   retrieval evidence cannot satisfy this policy.
2. Fetch the active and source commits into a trusted local clone.
   Set `BASE` to the current default tip and `SOURCE` to the full SHA of
   the reviewed development snapshot. Retain the development ref in
   the remote and the runner mirror until the release is complete.
   Run one of the following from the Crab checkout, with Git author
   identity configured in the target clone.

```sh
python3 crates/crab-server/examples/ci/lance_release.py \
  --repo "$CLONE" --base "$BASE" --promote "$SOURCE"
```

For rollback, refresh `BASE` to the current release. This restores its
first parent's tree in a new commit and leaves existing history intact.
The predecessor must still have the same approved suite and readable data.

```sh
python3 crates/crab-server/examples/ci/lance_release.py \
  --repo "$CLONE" --base "$BASE" --rollback
```

3. Push only the returned `crab-release/<candidate>` branch to the target
   repository. Open a PR against the protected default branch. The
   [proposal tool](../examples/ci/lance_release.py) never moves the active
   ref. The runner verifies the sole parent, action, source tree and suite.
   Review **Checks → Retrieval release** for the action, source, tree,
   suite digest and ranked results. If the base moved, regenerate the
   proposal and collect fresh evidence.
4. Merge the checked commit by fast-forward. Crab rechecks the comparison
   and required connection before publishing one ref edit. Verify the
   default tip equals the returned candidate SHA. After a lost reply,
   reconcile that SHA with the branch and the PR receipt before retrying.
   Read the release SHA once and use it for all split reads in one request.

Atomicity covers one Git ref. It does not switch external services or
replica caches. No index build runs during activation. The source tree and
LFS content must already be durable and retained. A rollback also needs a
fresh passing check. It cannot override a policy or repair missing objects.

See the [private qualification](../../../crab/scripts/e2e/qualify_lance_release.py)
for an indexed regression, protected promotion and forward rollback.

## Require a Crab Tables quality check

For scheduled checks and in-app alerts, use [native table monitoring](browser.md#monitor-a-table).
For a required commit status, use the CI workflow below.

Run the [quality checker](../examples/ci/table_checks.py) in a trusted CI job.
Use a separate required context for each table and restrict who can report
it. A named check can be satisfied by another writer using that name.
Keep the checker and reviewed rules on a protected control branch. Never
run candidate code in the credentialed job.

1. In [Tables](browser.md#iceberg-sql-workbench), commit rules from **Compare**
   and review the file. Supply the approved rules to the job independently
   of the candidate. Use Python 3.14, `requests` and `pyiceberg[pyarrow,rest-sigv4]`.
2. Give the job read-only Crab S3 credentials through the standard AWS
   environment. For status reporting, give it a repository-scoped Git
   write token in `CRAB_STATUS_TOKEN`. Use a reachable full commit ID
   from the trusted CI event. Run from the control checkout root.
3. Require the context on the target branch. Test failure and success on
   separate PR revisions. For a merge queue, run against the exact candidate
   and verify its catalog is readable before enabling the requirement.

```sh
python3 crates/crab-server/examples/ci/table_checks.py \
  --server "$CRAB_ORIGIN" --s3 "$CRAB_S3" --repository team/private \
  --commit "$CRAB_HEAD_SHA" --report tables/analytics.events \
  queries/analytics.events.checks.json
```

The job reports pending, then success, failure or error. Missing reports
cannot satisfy a required context. Omit `--report` for an exit-code-only job.
The checker projects one column, materializes up to 1,000,001 rows and
refuses to certify more than one million. Enforce memory and time limits
in CI. Use [Spark checks](../../../crab/docs/architecture/iceberg-tables.md#operator-quality-checks)
for larger inputs. An interactive browser check cannot publish a status.

### Schedule a table monitor

1. In **Tables → Compare → Quality checks**, set the thresholds and choose
   **Schedule checks**. Copy the rules into the indicated file in a trusted
   control checkout. Review the rules before installing the schedule.
2. On the runner, configure the Python dependencies above, read-only S3
   credentials and noninteractive Git read access to Crab. Set `CRAB_CONTROL`
   to the absolute control checkout path, `CRAB_ORIGIN` to the HTTPS origin,
   `CRAB_S3` to the S3 endpoint, `CRAB_REPOSITORY` to `owner/name` and
   `CRAB_BRANCH` to a branch name such as `main`.
3. Run the command without its five cron fields first. The checker resolves
   the branch once with `git ls-remote` and scans that commit. Exit 0 is a
   pass, 2 is a failed rule and 1 indicates a check error. Verify an
   intentional failure using a copy of the rules.
4. Configure `MAILTO` on a mail-enabled cron host and install the copied
   entry in the runner's crontab. Check its time zone. With
   `--quiet-on-success`, only failures and errors produce alert output.

Each invocation reads one column even if the branch has not moved. Choose
a frequency that fits the scan budget and job duration. The monitor does
not publish a required PR status. Use `--commit` with the candidate SHA
and `--report` in the trusted merge check above.

## Create and update a check run

| Method and route | Purpose |
| --- | --- |
| `POST /api/repos/{owner}/{name}/check-runs` | Create a run for a reachable commit |
| `GET /api/repos/{owner}/{name}/commits/{sha}/check-runs` | List runs |
| `GET /api/repos/{owner}/{name}/commits/{sha}/check-runs/{id}` | Read one run |
| `PATCH /api/repos/{owner}/{name}/commits/{sha}/check-runs/{id}` | Update a run created by the same identity |

Runs progress from `queued` to `in_progress` to `completed`. Completed runs require one of `success`, `neutral`, `skipped`, `failure`, `cancelled`, `timed_out`, or `action_required`. The reporting API cannot reopen completed runs or update server-owned [Actions checks](#native-push-checks).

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
base commit in the repository.

Crab uses the latest SARIF upload for that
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
more commits exist.

A page can have zero reports and still have older commits.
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
cancels outstanding deliveries for that subscription.

Deleting a managed webhook
stops new deliveries and removes it from the repository's webhook list. Removing
an operator endpoint from `server.toml` stops delivery to it as peers take up
the new configuration.

The settings read (`GET /api/repos/{owner}/{name}/settings/webhooks`) lists
configured destinations with opaque IDs (`managed: true` for repository-managed
webhooks, `managed: false` for operator receivers) and includes the selected
destination's subscription, `event_types` (the canonical IDs, labels, descriptions
and supported operations used by the UI), `failed_deliveries` dead-letter count, optional
`circuit_cooldown_seconds`, and recent deliveries.

Use `?destination=<id>` with
reads, updates, deletes, configures, disables, and redeliveries. `POST` accepts
`kind` of `create`, `update`, `delete`, `configure`, `disable`, `redeliver`, or
`redeliver_failed` (with optional `since_hours` in `1..=168`).

Each event type keeps its machine-readable `operations` ID list and also includes
`operation_details`, with an `id`, readable `label`, and short `description` for
each operation. The UI uses these labels and explanations in the change picker,
saved selections, and delivery history.

For example, `demilestoned` appears as
**Removed from milestone**, and `synchronize` as **Commits updated**. Choose
**Choose specific changes** to show the checklist; **All changes** accepts every
supported operation for that event type. Subscriptions and deliveries still use
the original operation IDs.

Use the family's ID as its boolean subscription field. `push` and `pull_request`
are required fields; other event flags default to `false`. An omitted family in
`operations` accepts all its supported operations. An explicit entry must be a
nonempty subset for an enabled family.

Unknown families, unknown operations,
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
metadata operations use the discussion's `version`.

Read the current discussion
and, when present, its activity through the authorized API to obtain affected
labels, assignees, related issues, reviewers, or projects. Bodies, private draft
text, and provider account identifiers are excluded from these event payloads.
No-op label, milestone, and release edits emit no event. Retried committed
creation/submission requests and rejected mutations enqueue no duplicates.

Upgrade all server replicas before enabling a newly supported event or operation.

A branch update emits one synchronization event per subscribed receiver for
each open PR already tracking that repository and branch when publication
reserves delivery. A private fork's update uses the upstream PR repository's subscriptions
even when the fork has no webhook.

The worker skips a PR closed, reopened,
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

## Inspect native workflow sources

Signed-in readers can request
`GET /api/repos/{owner}/{name}/actions/workflows`. Crab reads direct
`.yml` and `.yaml` children of `.github/workflows/` from a single default
branch snapshot. The response identifies the commit and lists each path,
Git object ID (`oid`) and source diagnostic. An empty repository has a null
commit. Repeating the request after a push reflects additions and removals.

The listing reports `not_regular_file`, `workflow_too_large` (over 64 KiB)
or `not_git_text` for individual files. A non-UTF-8 workflow path, more than
32 paths or over 1 MiB of combined source produces a top-level diagnostic
and an empty list. Check that diagnostic before interpreting an empty list.
No links are followed and no large-file pointers are hydrated.

For writers, `dispatch_forms` maps each manual workflow path to its
`inputs` declarations at that commit. Numeric defaults appear as decimal
strings for exact display. Submit edited numbers as JSON numbers and omit
unchanged defaults. An empty input map means the workflow needs no
arguments. Invalid declarations or YAML return an `invalid` reason
for that path. Workflows without a manual
trigger have no form. Read-only callers receive an empty map.

This preview reports `execution_enabled: false`. A null source diagnostic
does not certify workflow syntax or compatibility. Discovery starts no jobs,
contacts no external workflow service and creates no required checks.

### Preview a push or pull request

POST to `/api/repos/{owner}/{name}/actions/workflows/{filename}/plan` with
the usual browser mutation headers. The preview reads the default-branch
definition. Add `?ref=refs%2Fheads%2Fnext` to read the one on the branch `next`,
for example to approve a new version before you merge it. Supplied event facts
have no authority to enqueue a run or set a
check. For example, a pull request preview can send

```json
{"event":"pull_request","base":"main","activity":"opened","changed_paths":["src/lib.rs"]}
```

For a push use `"event":"push"` and `"branch":"main"` in place of the
pull request event, base and activity. Supply the complete changed-path
list when the workflow filters paths. The preview accepts up to 300 paths.
Each branch or path filter accepts up to 256 patterns, including up to
64 with wildcards. Use literal names, `*`, `**`, `?`, `+`, sets such as `[0-9]`
and ordered `!` exclusions. They [select the same names as on GitHub](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#filter-pattern-cheat-sheet).
Each pattern is limited to 256 bytes after removing the exclusion prefix.
A push workflow that filters only by `tags` starts no run for a branch.
To preview a [tag push](#pushed-tags), send `{"event":"tag","tag":"v1.0.0"}`.
Branch-only filters exclude tags. Path filters do not apply to tags.
To review a manual dispatch on the default branch, send
`{"event":"workflow_dispatch","inputs":{"lane":"blue"}}`. Omit `inputs`
when the workflow needs none. This uses the same input validation,
defaults and plan digest as manual dispatch. No run, queue slot or
source refs are created.

The response includes `repository`, `owner_epoch`, the definition
`commit`, `matched`, the planned `jobs` and `plan_digest`. A supported
event with no match returns an empty job list and a null digest.
`shared_actions` lists each [action of another repository](#actions-of-other-repositories)
with the ID of its `repository`, its `commit` and whether it is `private`.
`runner_labels` lists the [runner labels](#runner-labels) that an approval must name.
`unset` names each secret, variable and token that the workflow reads but that
Crab does not have. They are [empty in a run](#values-of-a-run).
Preview always reports `execution_enabled: false`. Review the source
and the [signed approval scope](../CELLAR.md) before enabling execution.
Unsupported patterns or a missing comparison return 422.

For an invalid action input, preview and manual dispatch return 422
with the workflow path, input line and a suggested correction. For
example, `ref: main` for a checkout points to the `ref` line. A missing
Node version points to `with` or, when absent, `uses`. No run is queued
on rejection.

### Supported actions

Crab runs these actions itself. It never downloads one from GitHub, and it
looks for [all others](#actions-of-other-repositories) on this server.

| Action | Tags | Inputs |
| --- | --- | --- |
| `actions/checkout` | `v4` to `v7` | `path`, `persist-credentials`, [`fetch-depth` and `ref`](#checkout-and-history) |
| `actions/setup-node` | `v4` to `v7` | [Those of `v4`](#nodejs-versions) |
| `actions/cache`, `actions/cache/restore`, `actions/cache/save` | `v4` to `v6` | See [dependency caches](#dependency-caches) |
| `actions/upload-artifact` | `v4` to `v7` | See [workflow artifacts](#workflow-artifacts) |
| `actions/download-artifact` | `v4` to `v8` | See [workflow artifacts](#workflow-artifacts) |

All tags of an action behave alike. The releases since `v4` changed the
JavaScript runtime and inputs that Crab refuses or does not need. An exact
release such as `v4.2.2` returns 422. A full commit SHA works only for the
checkout and setup-node revisions in the
[qualification inventory](../tests/actions/inputs.sha256).

The qualified job image has Bash, Git, Python 3, Perl, `curl`, `jq`, `tar`
and `unzip`, but no compiler and no `make`. Unlike on GitHub, `node` and
`npm` exist only after `actions/setup-node`.

### Node.js versions

`actions/setup-node` runs the original program of release `v4.4.0`, which the
job image contains. Set `node-version` or `node-version-file`.

| Request | Result |
| --- | --- |
| Node.js 22, or a range that includes it such as `>=20` | Version 22 from the image, without a network |
| Another version | A download from `nodejs.org`, or from the server in `mirror`. The jobs need an [approval for this server](#network-access) and about 400 MB of [disk](../CELLAR.md#disk-space-for-jobs) |
| An alias such as `lts/*` | A failure, because only GitHub's API can resolve it |
| `cache` | A warning in the log. Use [`actions/cache`](#dependency-caches) instead |

Newer releases also cache packages without being asked. Crab never does.

### Runner labels

All jobs run in the Linux image of the server. A job for `ubuntu-latest` or
`ubuntu-24.04` needs nothing else. For any other label, such as `ubuntu-22.04`
or `[self-hosted, big]`, the
[signed approval must name it](../CELLAR.md#runner-labels).

Labels for Windows and macOS return 422, and so do runner groups. Crab then
runs no job of this workflow, because the missing ones would go unnoticed.

### Checkout and history

`actions/checkout` brings the commit under test. Set `fetch-depth` if a job
needs more, for example to compare a pull request with its base:

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0
- run: git diff --stat "origin/$GITHUB_BASE_REF...HEAD"
```

| `fetch-depth` | What the job gets |
| --- | --- |
| Not set, or `1` | The commit, without its history |
| A larger number | That many commits, counted from the commit under test |
| `0` | The whole history, all branches as `origin/<branch>` and all tags |

A push run checks out its branch. A pull request run checks out its test merge,
without a branch. The remote `origin` names the address of the repository if
Crab knows its public address. A job has no credentials for it, and it reaches
the server only as an [approved server](#network-access).

A job always gets the commit of its run, even if the branch has moved since. The
input `ref` can only repeat that, as `${{ github.ref }}` or `${{ github.sha }}`.
The latter checks out the commit without a branch.

### Local actions

A step can use an action of the same repository, either a composite or a
[JavaScript action](#javascript-actions). Its path starts with `./`, and
`actions/checkout` must be the first step of the job:

```yaml
steps:
  - uses: actions/checkout@v7
  - id: setup
    uses: ./.github/actions/setup
    with:
      lane: blue
  - run: echo "${{ steps.setup.outputs.version }}"
```

Crab reads `action.yml`, or else `action.yaml`, from this folder of the commit.
These rules apply to the steps of a composite action:

| Topic | Rule |
| --- | --- |
| Log and limits | Each step of an action has its own place in the log, such as `setup / Install`. It counts toward the 48 steps of the job |
| `run` | Needs its own `shell`, `bash` or `sh`. The `defaults.run` of the workflow do not apply |
| `uses` | The [supported actions](#supported-actions) other than checkout, and more actions. Workflows and actions can use each other up to ten levels deep |
| Expressions | `inputs`, `steps` and `success()` or `failure()` belong to the action. `job.status` stays that of the job. `needs` is not available |
| Files | `${{ github.action_path }}` and `GITHUB_ACTION_PATH` name the folder of the action |

The signed approval covers the `action.yml` of local actions like the workflow
file. A pull request that changes one starts no run. An action does not start if
an earlier step changed this file in the workspace.

Docker actions return 422, and so does `timeout-minutes` on a step that uses a
composite action.

### Actions of other repositories

A step can also use an action of another repository on the same server. Name the
repository, the folder of the action and a revision:

```yaml
steps:
  - uses: team/tools/lint@v1
    with:
      level: strict
```

Leave out the folder if the action is at the root. For an action from GitHub,
first [import or mirror](repository-apis.md#start-an-import) its repository
under the same name.

| Topic | Rule |
| --- | --- |
| Revision | A tag, else a branch, or the full SHA of a commit on one of them |
| Access | Each job can use public repositories and its own. The [signed approval](../CELLAR.md#actions-of-private-repositories) must name a private one |
| Files | The whole repository at that commit, outside the workspace. The job needs no checkout |
| `uses` in the action | Supported actions other than checkout, and more actions of other repositories. A path such as `./setup` returns 422 |
| Other rules | As for [local actions](#local-actions), with the same limits |

Crab looks up the revision when it plans a run, and a rerun keeps that commit.
If a tag or branch moves, new runs use its new commit, so their plan needs a new
approval. Keep old commits of a shared action on a branch or tag. A job fails if
its action no longer exists.

### JavaScript actions

Crab runs the `main` program of a JavaScript action in its step, and the `post`
program at the end of the job. With one you can set up another language, for
example with `actions/setup-python` or `actions/setup-go` after you
[mirror their repositories](#actions-of-other-repositories).

| Topic | Rule |
| --- | --- |
| Programs | Built files that the repository contains, such as `dist/index.js`. A `pre` program returns 422 |
| Node.js | `node24` runs with version 24. `node20` and older ones run with version 20 |
| `post` | Runs if `main` started, also after a failure unless `post-if` excludes it, but not in a cancelled run. The last action cleans up first. It counts toward the 48 steps |
| Downloads | Without a network, an action only finds tools that the [runner image](../CELLAR.md#tools-for-jobs) has in `RUNNER_TOOL_CACHE`. Else its servers need an [approval](#network-access) |
| GitHub | There is no token, API or cache service. An input default of `${{ github.token }}` or `${{ github.server_url }}` is empty |
| Results | Only from the [step command files](#step-command-files). An old action that prints `::set-output` or `::save-state` sets nothing |

The approval covers the commit of an action from another repository, and so its
programs. For a local action it covers only `action.yml`. A pull request can
change the programs, as it can change a script.

### Planning conditions

The Rust planner reads one YAML document from the captured commit. It
rejects duplicate keys, YAML tags, merge keys (`<<`), more than 16,384 YAML
events and nesting beyond 32 levels. An alias counts like a copy of the value
that it repeats. Text inside a shell script stays literal YAML. The planner
validates expressions in that text without executing commands or reading a
workspace.

The planner checks every job and step `if` before admitting any
matrix leg. Supported operations include `!`, `&&`, `||`, parentheses,
`==` and `!=`. Numbers also support `<`, `<=`, `>` and `>=`. Use single quotes for
strings. Equality ignores string case and applies Actions numeric
coercion across primitive types, so `'22' == 22` is true. `contains`, `startsWith`
and `endsWith` ignore case too. They accept strings, integers and booleans, and
treat an empty property as an empty string.
Expressions are limited to 16 KiB, 256 evaluation nodes per template and 24 levels of nesting.
Unsupported functions and unknown names return 422.

Use `fromJSON` to parse a single value, or a list or mapping of up to 256
values, from at most 16 KiB. A mapping can contain lists. Use ASCII strings in
a list. A name or an index selects one part, as in
`fromJSON('{"arm": "ubuntu-24.04"}')[matrix.target]`. A missing part is empty.

`contains(fromJSON('["push","pull_request"]'), github.event_name)` compares
whole strings, ignoring case. Arrays evaluate as true, including empty arrays.
`join(fromJSON('["a","b"]'), '-')` yields `a-b`. The separator defaults to a
comma. A single string passes through unchanged. Use ASCII strings and
separators, with a 16 KiB result limit.

A single expression preserves its type. Interpolation converts primitive
values to text. Only `toJSON` can use `inputs`, `matrix`, `strategy` or `needs`
as a whole. Use `format('ubuntu-{0}', matrix.os)`, `toJSON(inputs.build)`,
`case(inputs.test, 'ci', 'dev')` or a literal index such as
`matrix['node-version']`. Validate every branch, including unused operands.
Runtime outputs remain unknown until their producer settles.

- The planner checks run names, environments, working directories, bash
  and sh defaults, job outputs and direct reusable workflow output links.
  The stored job records its effective `contents_read` and `continue_on_error`.
- The `permissions` of a job replace those of its workflow. Use `read` or `none`
  for any scope, or `read-all`. Only `contents` makes a difference, because jobs
  have no token. `write` returns 422, and so does a called workflow that asks
  for `contents: read` if its caller has none.
- The `with` values of a local reusable workflow can use job outputs and the
  values of the run. The called jobs wait for them. The run ends as an
  invalid workflow if such a value does not have the declared type. Use
  `fromJSON` to turn an output into a number or a boolean.
- After expansion, use `strategy.job-index`, `job-total`, `max-parallel`
  and `fail-fast` under the `strategy` context. Step expressions can refer
  to `env` entries, runner properties, `job.status` and `hashFiles`.
  Only the isolated Linux profile supplies `runner.temp`. Runtime values
  cannot select a runner. The internal results path evaluates job outputs using signed
  observations. It accepts up to 32 `hashFiles` patterns and reads only the
  files that they can match. The public API accepts no result submissions.
- Private step preparation uses the captured workflow, matrix leg, settled
  dependency outputs and observations for preceding named steps. It
  resolves environment entries in workflow, job, prior environment file
  and step order. After failure, steps without an explicit status check
  are skipped. Preparing a step grants no launch authority.

- Conditions, concurrency groups, environment values, steps and job outputs
  can use [the values of their run](#values-of-a-run), such as its commit or
  pull request number. Planning checks their names and types. The `strategy`
  of a job, its `runs-on` and step timeouts need values that planning already
  knows, such as `${{ fromJSON(inputs.versions) }}` for a list in a matrix.
- `runner.temp` and `RUNNER_TEMP` point to a fresh directory shared by
  steps in one job. Checkout and `hashFiles` use the workspace.
- Job conditions can use typed inputs and direct dependencies.
  `!contains(needs.*.result, 'failure')` checks those dependencies as a
  group. A root job has an empty result list. A fully skipped matrix or
  local workflow contributes one `skipped` result. Results that depend on
  running a job stay unknown. Matrix values become available after the
  job condition. A property that only other matrix legs declare is empty.
  The planner checks step references against earlier step IDs.
- A skipped prerequisite skips its dependents by default, even with
  `if: true`. An explicit status call overrides the implicit `success()`.
  `success()` and `failure()` cover every job before this one, not only those
  in `needs`, so a failure or a skip reaches the end of a chain of jobs.
  For example, `always() && needs.build.result == 'skipped'` queues a
  report when its only prerequisite was skipped. A pending dependency
  still blocks the report. When a replacement cancels the last remaining
  leg, its group contributes `cancelled`. The same rules apply again to
  all downstream jobs, including cleanup with `always()`.
- Step timeouts and `continue-on-error` can use expressions over known
  values. Every leg must resolve to a supported value.
- For the `persist-credentials` input of `actions/checkout` use a boolean
  or the string `true` or `false`. It defaults to `true`. For `path` use a
  relative Linux workspace path such as `packages/web`. Planning rejects
  parent traversal, empty path components, `.git`, backslashes, colons,
  control characters and surrounding whitespace. One invalid matrix value
  rejects the workflow.
  Another `repository`, `token` or [`ref`](#checkout-and-history) remains
  unsupported.

#### Values of a run

| Event | Properties of `github` |
| --- | --- |
| All | `event_name`, `ref`, `ref_name`, `ref_type`, `repository`, `repository_owner`, `run_attempt`, `run_id`, `sha`, `workflow`, `workspace`, and `full_name`, `name` and `owner.login` of `event.repository` |
| Push | `event.ref`, `event.after`, and `event.before`, which is all zeros for a new branch |
| Schedule | `event.schedule`, the exact UTC cron line that started this run |
| Manual run | `event.ref`, and each input as text in `event.inputs` |
| Pull request | `base_ref`, `head_ref`, `event.action`, `event.number`, and `number`, `base.ref`, `base.sha`, `base.repo.full_name`, `head.ref`, `head.sha`, `head.repo.full_name` and `head.repo.fork` of `event.pull_request` |
| Merge group | `event.action`, and `base_ref`, `base_sha`, `head_ref` and `head_sha` of `event.merge_group` |

A property of another event is empty, as on GitHub, and so is an input that only
another trigger of the workflow declares. Any other name returns 422, for example
`github.actor` or `github.run_number`.

Jobs have no secrets, configuration variables or token yet. `secrets.NAME`,
`vars.NAME` and `github.token` are empty, like a name that nobody has set on
GitHub. Check `unset` in the [preview](#preview-a-push-or-pull-request) to see
which ones a workflow reads. It can pass `secrets: inherit` to a called
workflow, or secrets that are empty.

`github.sha` is the tested merge for a pull request and the candidate for a
merge group. A rerun keeps the original commit and repository name, even if
the branch moved or the repository was renamed. Attempts start at `1`. Keep
the decimal run ID as text to preserve every digit. Use the UUID for HTTP
routes.

Every command starts with the variables of the runner image, such as `PATH`,
and also receives these. A step cannot replace one that starts with `GITHUB_`
or `RUNNER_`.

| Variables | Value |
| --- | --- |
| `CI` | `true`, unless the workflow sets another value |
| `GITHUB_ACTIONS` | `true` |
| `GITHUB_JOB` | The job ID in the workflow file |
| `GITHUB_BASE_REF`, `GITHUB_HEAD_REF` | The branch names of a pull request. Empty for other events. |
| `GITHUB_EVENT_NAME`, `GITHUB_REF`, `GITHUB_REF_NAME`, `GITHUB_REF_TYPE`, `GITHUB_REPOSITORY`, `GITHUB_REPOSITORY_OWNER`, `GITHUB_RUN_ATTEMPT`, `GITHUB_RUN_ID`, `GITHUB_SHA`, `GITHUB_WORKFLOW`, `GITHUB_WORKSPACE` | The `github` property of the same name |
| `RUNNER_ARCH`, `RUNNER_ENVIRONMENT`, `RUNNER_OS`, `RUNNER_TEMP`, `RUNNER_TOOL_CACHE` | The runner |
| `GITHUB_ENV`, `GITHUB_OUTPUT`, `GITHUB_PATH`, `GITHUB_STATE`, `GITHUB_STEP_SUMMARY` | [Step command files](#step-command-files) |

### Run directories

The enrolled Linux runner can check out a repository under a subdirectory.
Set `defaults.run.working-directory` at workflow or job level. Job settings
override workflow settings. A step can override either, including with
`.` to run at the workspace root.

```yaml
on: workflow_dispatch
permissions: {contents: read}
defaults:
  run:
    working-directory: project
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: {path: project, persist-credentials: false}
      - run: test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
      - run: test -d project
        working-directory: ${{ github.workspace }}
```

The checkout must come first. Only checkout creates its destination.
Shell steps require an existing directory. Use a relative path or
prefix it with `${{ github.workspace }}` in a job default or step.
The relative part allows up to 16 components of at most 255 bytes
each, with 512 bytes total. A link must lead to a directory inside the
workspace. Avoid the reserved components listed above. A step can use an
earlier step output for its directory. Crab validates the expanded value
before launching the command. An unusable directory fails the step.

The default shell runs Bash with `-e`. Explicit `shell: bash` also
enables `pipefail` and skips startup profiles. Explicit `shell: sh` uses
`sh -e`. Another shell such as `pwsh` returns 422, unless a condition such as
`if: runner.os == 'Windows'` can skip the step. The step fails if it does start.
Changing directories leaves `GITHUB_WORKSPACE` unchanged.
Artifact paths and `hashFiles` patterns still start at that root.

### Scheduled runs

Use five cron fields in UTC. This workflow runs at 05:30 Monday to Friday.

```yaml
on:
  schedule:
    - cron: '30 5 * * 1-5'
jobs:
  report:
    runs-on: ubuntu-latest
    steps:
      - run: echo "${{ github.event.schedule }}"
```

1. Push the file to `.github/workflows/`. Choose **Schedule preview** under
   **Workflow event**, then **Preview jobs**. The plan endpoint accepts
   `{"event":"schedule"}` and returns the cron lines in `times`.
2. Have an operator [sign the selected lines and plan](../CELLAR.md#actions-executor-enrollment).
   Each line must match the file exactly. Weekdays run from Sunday (0) to
   Saturday (6). Month and weekday names such as `JAN` and `MON` also work.
3. At the next selected minute, open **Actions** and filter by **Schedule**.
   Check the branch, commit and cron line in the run. A scheduled run uses
   the tip of the approved branch and shares the cache of pushes under the
   same approval. It publishes no commit check.

Crab starts at most one event per line in five minutes. After downtime,
one event covers missed times for that line. The repository alarm retries
a pending event every 30 seconds for up to an hour, then logs a warning.
See [skipped events](#find-out-why-no-run-started) for a rejected plan.

### Trusted branch pushes

A [signed executor approval](../CELLAR.md#actions-executor-enrollment)
with `trusted_branch.on_push` set to `true` opts one repository, branch
and workflow into automatic execution. Only use a branch where every
writer is trusted to run arbitrary code. The workflow must be present
on the default branch and match the signed push plan. No external
webhook subscription or GitHub access is required.

With approvals for several workflows of the branch, a push starts one run
for each that it matches. Every run takes a place in the Actions queue.

Every update of that branch through the server counts as a push, except an
import or a mirror sync.

| Update | If the Actions queue is full |
| --- | --- |
| Git push, browser file edit, S3, Hugging Face or table write | Crab refuses it. Retry after some runs finish |
| Merged pull request, also by auto-merge or the merge queue | It completes without a run |
| Committed review suggestion, pull request branch update or fork sync | It completes without a run |
| Restored branch or branch created from an issue | It completes without a run |

A merge runs the merged code, even if the pull request came from a fork.

An existing repository needs its
[Actions state prepared](#queue-a-manual-run-for-planning) first. Until then,
updates complete without a run and the server logs a warning.

Crab plans from the pushed commit even if another push has moved the
branch. If a force push or a deletion removes commits that a run still
needs, Crab keeps them under a private ref until the last of these runs
expires.

If the definition has changed, the plan cannot be approved or the event
does not match, Crab starts no job. Look
for admitted runs under **Actions**. For other pushes,
[read the recorded reason](#find-out-why-no-run-started). Use the push
preview above to compare a changed digest.

For `paths` and `paths-ignore`, Crab compares the two published trees.
An edit reverted in the same push does not count. Moving a file counts
both names. For a new branch, Crab compares against the parent of the
oldest newly introduced commit, or an empty tree for a new root history.
The preview's `changed_paths` list never supplies evidence for execution.

Crab skips a filtered run if the new history has no proven boundary
(for example, a merge or a branch pointing at an existing commit), the
comparison exceeds its read budget, a path is not UTF-8 or more than
300 file names changed. It never runs against a truncated list.
Workflows without path filters do not require a comparison.

Automatic push capture excludes imports and ref deletion.
Direct object-store writes bypass the server.

### Pushed tags

1. Define the workflow on the default branch and the release commit.
   To select version tags, use `on: {push: {tags: ['v*']}}`.
2. In **Actions**, choose **Tag push preview** and enter the short tag
   name. Have the operator [sign the tag approval](../CELLAR.md#actions-executor-enrollment).
3. Push the lightweight or annotated tag with Git. Open **Actions** and
   verify the push run shows `refs/tags/<name>` and the tagged commit.

Crab checks out the commit with a detached HEAD. The job sees
`github.ref_type` set to `tag`, the short `github.ref_name` and a commit
SHA even for annotated tags. Tags pointing to trees or blobs start no run.
Like [GitHub](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push),
a push of more than three tags starts no tag runs.

### Public repositories

The same signed scopes apply to private and public repositories.
Making a repository public grants no authority to start a job.
Trust every same-repository writer whose commits the approval selects.
Pull requests from forks never start jobs. A merge into a trusted branch
can start its own push run. Jobs receive no credentials or write token.

### Pull request openings

A [signed approval](../CELLAR.md#actions-executor-enrollment)
with `trusted_branch.on_pull_request` enables the `opened` activity,
including draft PRs. Use only in repositories where **all branch writers
are trusted to run code**. The base must be the approved default branch.
Forks are excluded.

To run the same workflow on pushes and PRs, sign both event plans in
one approval. Set both event flags and put the push preview digest in
`trusted_branch.push_plan_digest`. The PR preview digest stays in
`plan_digest`. A push check reports on the pushed commit. A PR check
reports on the proposed head and identifies the tested merge. Only
the matching PR comparison can satisfy a required PR workflow.

The default approval covers openings only. To also run on updates,
sign the policy with `trusted_branch.include_updates` set to `true`.
The workflow's existing branch, activity and path filters still apply.

- Reopening uses `reopened` with the current branch tips.
- A new head commit or switching the head branch uses `synchronize`.
- Crab also uses `synchronize` when retargeting onto the approved branch
  or when that branch advances. This extension tests the new merge even
  if the proposal itself is unchanged. Target-only edits do not count
  toward the workflow's path filter.
- A [new or changed approval](../CELLAR.md#change-approvals) tests every open
  pull request again, also with `synchronize`. Results of the former approval
  no longer count for a required workflow.

Crab records both tips for each comparison. A worker
builds a private two-parent merge and checks the current PR and branch
tips before admission. Conflicts, stale comparisons and a changed
workflow or called workflow cannot start a job. A full Actions queue
skips admission without blocking PR creation. A run requires a matching
signed plan. Path filters use the common ancestor and proposed head with
the same 300-path limit as push filters. Title, label and review edits
do not cancel a waiting run. If no run appears,
[read the recorded reason](#find-out-why-no-run-started).

If a branch moves while Crab prepares the test merge, the newest event
tests the new tips. An approval for openings follows a moved base, but
not commits pushed later. A pull request that misses an update during a
pending merge is tested again if that merge is abandoned.

The checkout and `github.sha` use the tested merge commit. `github.ref` is
`refs/pull/<number>/merge`. It is only a workflow context value. Git clients
cannot fetch a public branch with that name. See
[all values of a pull request run](#values-of-a-run).

Open the PR’s **Checks** tab to follow the run on the proposed head.
The check summary names the tested merge and both parents. The run links
back to the PR. A later base change can make this comparison stale.
For the same proposed head, the new run updates the existing check.
Compare both parents before relying on a result. A result is advisory
until a repository administrator [requires its workflow](#require-a-crab-actions-workflow).

### Native push checks

An approved automatic push reserves a check for the exact commit before
any jobs start. On a pull request with that head commit, open **Checks**
and choose **View workflow run** to see the corresponding attempt.
The check API identifies these reports with `provider: "crab_actions"`
and `actions_run_id`. The name and author are display labels. Manual
dispatch, filtered-out pushes and unapproved definitions create no check.

The first executor claim marks the check in progress. The final check
waits for the Repository to confirm sandbox retirement, so job details
can finish first. A cancelled run, expired approval or replaced workflow
identity cannot publish success. Republishing the same commit on the
same branch under the same workflow identity, plan and approval uses the
same check number. The Actions tab retains the separate attempts.

If all 100 check slots for a commit are occupied and a new slot is
needed, the Actions tab shows `check_limit`. No job starts and existing
checks stay intact. The Git push has already completed.

Push checks are advisory. They cover the pushed branch tip only.
Neither push nor PR runs satisfy a required check.

### Browse native runs

Try the [Crab Actions smoke test](../examples/actions/README.md) to verify
checkout, job dependencies and artifact downloads on an enrolled runner.

Open **Actions**, select a workflow and open **Run workflow**. Writers
can use **Manual dispatch** when the workflow declares `workflow_dispatch`.
Choose a branch under **Use workflow from**. Changing branches reloads
the input definitions and clears edits. Review the displayed commit and
defaults before submitting. Crab supports strings, numbers, booleans and
choices. A manual
input without a type is a string. Select **Preview jobs** to check the
dependencies and plan digest, then **Run workflow** to submit.

API clients can select the branch with `?ref=refs%2Fheads%2Frelease`
on both `GET /api/repos/{owner}/{name}/actions/workflows` and
`POST /api/repos/{owner}/{name}/actions/workflows/{filename}/plan`.
Omitting the query uses the default branch. Dispatch still verifies the
selected branch tip and requires the path on the default branch.

Use **Workflow event** to preview a push, pull request or merge queue
candidate without submitting a run. Enter the pushed branch or the base
branch. For pull requests select the activity. For path filters list
changed paths relative to the repository root, one per line. Changing
any field clears the previous preview.

If preview flags a `uses` line, check the action name and revision
separately. A missing action needs support in Crab Server. A missing
revision means Crab recognizes the action but cannot run that exact tag
or commit. Crab never fetches missing actions from GitHub. Ask the server
administrator to verify support before retrying.

Only writers can dispatch. Keep secrets out of workflow inputs. This tab
saves the submitted JSON, commit, workflow path and submission ID in
session storage. It also saves the submission ID under a hash of the
account and repository in local storage. The workflow path, commit and
inputs stay in the tab. Both saves must succeed before dispatch.

After a lost reply, return to **Actions** in the same tab and account.
Choose the **Unconfirmed** workflow and review the saved branch and JSON.
Use **Retry submission**
to send the original request. Reloading never starts a run. Even if the
file disappeared, Crab can return a run it already accepted. A confirmed
run opens its detail page and clears the saved request.

If you closed the tab, open **Actions** in the same browser profile with
the original account. Choose **Check submission** to find an accepted
run. This reads a receipt without resending inputs or starting another run.
If the receipt is missing, the original request may still finish. Check
again before starting another run.

**Forget submission** clears the saved request and ID. **Forget ID**
clears only the cross-tab reminder. Neither cancels a run. If you clear
all browser storage, check run history before submitting again.

API clients can look up a dispatch or rerun with
`GET /api/repos/{owner}/{name}/actions/submissions/{submission_id}`.
HTTP 200 returns `submission_id` and the original `key` with `repository`,
`run` and `attempt`. The original writer needs current write access.
A missing receipt, another actor or a previous ownership epoch returns
404. A 404 does not prove rejection.

Open a run and select a job. Follow **Needs** to inspect a prerequisite
or **Needed by** to see which jobs depend on it. Each selection opens the
job in the displayed attempt.
Writers can page through [the output](#execution-logs) and request
cancellation.
A queued run without approval cannot start. Dispatch does not enable
automatic push or pull request execution or publish a required check.

`GET /api/repos/{owner}/{name}/actions/runs` returns `runs` in descending
run UUID order and `next`. Pass the last page's non-null `next` as
`before` to continue. The optional `limit` accepts 1–20 and defaults to 20.
Select a workflow or **All workflows**. Filter by event, status or branch
and search for a title, workflow path or commit prefix. The URL keeps the filters
when you choose **Older runs**. The API accepts `workflow` (full path),
`event`, `status`, `branch` (short name or full ref) and `q` (search).
Open **Actor and date filters** to match the recorded account by its
current handle (`actor`, case-insensitive, optional `@`). The filter
excludes runs with unavailable profiles. The `from` and `to` dates use
`YYYY-MM-DD` and include both UTC days by attempt queue time.
Filters apply to a single index page. Follow `next` even on an empty page.

The response excludes prior ownership epochs. Each summary includes
the trigger (`push`, `pull_request`, `merge_group` or `workflow_dispatch`),
workflow path, ref, exact commit, admission time, finish time when available,
attempt, status and execution eligibility. New runs include the commit
title and Git author name. For signed-in viewers, Crab looks up the account
recorded at admission. A pull request can show the pull author. The public
handle and photo are independent of the unverified Git author. When a
profile is unavailable, Crab shows the author’s initials.

Under **Public profile**, choose **Edit Actions photo** to upload, preview
or remove a picture. The browser converts a PNG, JPEG or WebP of at most
5 MiB to a 40 × 40 square. Only the RGB pixels are saved. Changes appear
on prior runs after refresh. Without a photo, Crab uses the profile avatar.

`executing` means the executor holds a claim.
A terminal outcome appears in history after the Repository accepts the
retirement receipt, which can follow the job detail update.

### Find out why no run started

Crab records a reason when a push, pull request or schedule covered by the signed
approval starts no run. **Actions** shows recent ones above the run list to
everyone who can read the repository. If the workflow is required, the pull
request's merge panel also shows the reason.

Scripts read them from `GET /api/repos/{owner}/{name}/actions/skipped`.

Each entry in `events` has an `id`, `trigger`, workflow `path`, `reference`,
`commit`, `pull` number or null, `skipped_ms`, `code`, `reason` and
`remediation`. The newest comes first. If an event skipped several workflows,
each has an entry with the same `id`. Match on `code` in scripts, because
the text can change.

| `code` | Cause | Next step |
| --- | --- | --- |
| `filtered` | The event, branch, activity or path filters do not match | Check the filters under `on` |
| `unsupported` | Crab cannot run part of the workflow. `source` has its `path` and `line` | Follow `remediation` |
| `executor` | A job has steps that the executor cannot run | Use at most 48 steps, with those of composite actions and `post` programs. Put `actions/checkout` first and allow `contents: read` |
| `unapproved` | No current signed approval covers the plan and its [runner labels](#runner-labels) | Ask the administrator to sign it again |
| `definition` | The pull request changes the workflow, or a workflow or local action that it uses | Merge that change first |
| `conflict` | The pull request conflicts with its base | Resolve the conflict and push |
| `comparison` | The changed paths have no proven base or exceed the limits | Change fewer files at once or remove the path filters |
| `merge_limit` | The test merge exceeds the read limits | Update the head branch from its base, or split the pull request |
| `missing` | The selected revision has no workflow at the approved path | Restore the file |
| `queue_full` | The repository queue was full | Cancel or wait for queued runs, then update the branch or pull request |
| `archived` | The repository is archived | Unarchive it, then push or reopen the pull request |

Once the administrator adds a new approval, Crab tests the open pull
requests again if it [includes updates](#pull-request-openings). It also runs
the last push that it skipped as `unapproved` or for an action that its jobs
could not read, unless the branch has moved since. A push that replaced commits
of the branch is not repeated. Push again to start its run.

Crab keeps the last 50 pushes and the latest reason for up to 50 pull
requests. For schedules it keeps the latest refusal per workflow until the
next capture. The list leaves out events that a newer one replaced, forks, and
events without a signed approval. It also leaves out a push or file edit
that Crab refused because the queue was full.

### Queue a manual run for planning

Writers can submit a workflow that declares `workflow_dispatch` to
`POST /api/repos/{owner}/{name}/actions/workflows/{filename}/dispatch`.
Use the direct filename including its extension. Supply the standard browser
mutation headers and a JSON body of at most 16 KiB.

```json
{
  "submission_id": "781afcb0-1432-4b16-8c1c-7243f813b777",
  "expected_commit": "09a64d917fb1f534c3250fcf4e8f5105bd6a67e3",
  "ref": "refs/heads/main",
  "inputs": {}
}
```

Use a new submission UUID and the full current commit of the selected branch.
Omit `ref` for the default branch. The path must also exist on the default
branch. A moved branch or a changed request under the same submission ID
returns 409. A new dispatch holds a temporary read claim while it plans.
Before accepting, Crab locks the selected and default branches and checks
both tips, the default branch name and the writer's current access again.
A change during planning returns 409 even if the selected branch stayed
at the requested commit but the default branch moved. Retry an uncertain
submission with the original body to recover the captured attempt.
If publication returns 503 with `actions_source_pending`, reuse that
submission ID. Its reservation counts toward quota but cannot start jobs
or displace another run before Git confirms the capture.
A planning rejection returns 422 with `path`, `reason`, `remediation` and
`line` when available. A full queue returns 429.

Crab also settles an interrupted request that is never retried. The first
check comes after one minute. Each later one waits as long as the request
already has, up to one hour. The leases of a crashed server last up to five
minutes, so the check after eight minutes usually settles its requests.

| Capture | Result |
| --- | --- |
| Published | The run keeps the request time and its queue deadline. It ends instead of replacing a run that was requested later in the same [concurrency group](#concurrency). |
| Published, but the requester lost write access or the repository was transferred | The run never starts and ends as `timed_out` after its queue deadline. Access that comes only from a sign-in group cannot be confirmed without the requester, so it counts as lost. |
| Never published | The reservation is released, and the submission ID can be used again. |

HTTP 202 records the intent. Read `run.key.run` from the response and poll
`GET /api/repos/{owner}/{name}/actions/runs/{run}`. During durable delivery
the status is `pending`. A run that waits for its
[concurrency group](#concurrency) is `pending` too. Once stored, the run
shows queued, blocked and skipped jobs with their dependencies. If conditions
skip every job, the run ends as `skipped` at once. It joins no concurrency
group and cannot satisfy a [required workflow](#require-a-crab-actions-workflow).

The run detail lists expanded job IDs in `reserved_jobs` when job rows
are available. Enrolled jobs run one at a time by default. Two can overlap
with [two signed executor slots](../CELLAR.md#concurrent-jobs). With an
enrolled executor, planning-only jobs get no reservation. Without one, up
to two of them hold one.
When a slot returns, waiting attempts take turns, one job at a time.
Reservations survive a restart. `permits_pending` is true while a queued
run has reservations that its ActionRun has yet to record. A confirmed
permit still leaves the job `queued`. It grants no credentials or permission
to start a sandbox. `executor_jobs` lists jobs with outstanding executor
claims. These remain charged during cleanup, even after cancellation.

On a temporary 503, the server can [repeat a run metadata read](../CELLAR.md#receipts-and-retries)
once. The run detail handler rechecks the authorized repository and
owner epoch after each read. If polling still returns 503, keep the
original run ID and poll again after backoff. Do not resubmit the workflow.

Crab records the selected commit under a hidden Git ref. The workflow and
its local workflow calls come from the same revision. The default branch
determines eligibility. HTTP 202 includes `run.event` and
`run.source_transaction`. The ref outlives the temporary read claim, branch
movement and cancellation. Retaining Git objects alone cannot guarantee a
checkout of Xet or LFS data.

A run keeps its commit until `run.source_expires_ms` (30 days after admission)
or until it has ended, if that is later. Its detail then changes `source` from
`"retained"` to `"expired"`, and it cannot be rerun. The submission receipt
stays. Once every run of an event has expired, a worker verifies and removes
the event's ref. A failed removal is due again after an hour. Cleanup never
scans idle repositories. Git GC still applies its normal grace period.

**Execution is off by default.** A run ends as `timed_out` if no job
starts within an hour, or six hours after admission once one has started.
The signed approval's expiry ends it earlier. No merge check is issued.
[Executor enrollment](../CELLAR.md#actions-executor-enrollment) lets an
operator authorize a specific commit and expanded plan for up to 48
steps per job. An authorized submission returns `execution_enabled: true`.
Each job starts with an empty workspace. A first `actions/checkout`
step can populate it from Crab, with [history](#checkout-and-history) on
request. The commit can have 100,000 files and folders, 64 MiB per file and
256 MiB compressed. A longer history can have 400,000 Git objects. Git data and
files must fit on the [disk of the job](#step-results-and-time-limits).
Symbolic links stay links. Submodules are left out. See the
[evidence limits](../CELLAR.md#step-execution) for `hashFiles`.
`actions/setup-node` selects [Node.js](#nodejs-versions).
Steps share files, environment updates and outputs. Jobs receive no Git
credentials and reach only [approved servers](#network-access). The enrolled
executor can renew a running
job beyond its initial minute within the approved deadlines. On loss of
renewal the collector stops every process of the job. At lease expiry
the live worker independently signals the bound container through Docker. A manual submission
outside the signed approval stays in the planning queue. Replacing the
approval cancels the unfinished runs of the previous one. A branch approval
can cover later commits under the same signed plan and ownership epoch. Discovery and
preview always return `execution_enabled: false`.

Preview and manual admission resolve `actions/checkout` and `actions/setup-node`
at `v4` or the corresponding full commit SHA in the
[qualification inventory](../tests/actions/inputs.sha256). For other tags
and actions the plan records the digest of Crab's implementation. A new reservation
checks the inventory digest, revision and archive SHA-256 before charging
quota. Replaying the same submission keeps its original pins. Execution also requires
an independent release signature binding that inventory to the server
source, platform, runner and fence images, plus a deployment approval.

#### Step results and time limits

A failed step fails its job unless it sets `continue-on-error: true`.
Later steps run only if their condition allows it, for example
`if: always()`.

| In a step | Result |
| --- | --- |
| The command returns a nonzero status or a signal ends it | The step fails with that status |
| An explicit `timeout-minutes` passes before the job deadline | Its processes stop and the step fails |
| An expression, command file or working directory is unusable | The step fails and its log gives the reason |
| The command leaves a server in the background | Later steps can use the server, which ends with the job |

All steps of a job share these limits.

| When a job | Result |
| --- | --- |
| Runs for 30 minutes, or for its own `timeout-minutes` | The job ends as `cancelled` |
| Writes more files than its [disk](../CELLAR.md#disk-space-for-jobs) holds, including the checkout | Commands fail with a full disk. Later steps can delete files. |
| Has 400 processes | Commands and steps that need another process fail |
| Uses more than 20 GiB of memory | The job fails |
| Gets no sandbox within a minute, or loses it | The job fails |

Use a whole number from 1 to 150 for job and step `timeout-minutes`.
Preview reports each job's `timeout_minutes` and rejects invalid limits at
their source line. A step without a timeout can use the remaining job time.
The job, run, approval and renewable execution lease all bound every step.
A job that ends early runs no further step, not even with `if: always()`.
The last line of its log gives the reason.

#### Network access

A job reaches no server unless the operator
[approved it for the workflow](../CELLAR.md#network-access-for-jobs). If there
are any, each step finds an HTTPS proxy for them in `HTTPS_PROXY`. Curl, Git,
npm and Python use it without changes. For `fetch` and `https` in Node 22, set
`NODE_USE_ENV_PROXY: 1`.

The proxy refuses other servers with status 403. Plain HTTP and tools that
ignore the proxy fail as on a computer without a network.

#### Step command files

A shell step can update later steps in its job. Append one absolute
Linux directory per line to `GITHUB_PATH`. The last entry takes
precedence. Repeating a directory moves it to the front. Empty lines
are ignored. Relative paths, colons and control characters are rejected.

Write `NAME=value` to `GITHUB_ENV` for a later environment variable
or to `GITHUB_OUTPUT` for a named step output. For multiline values,
choose a delimiter that does not occur on a line by itself in the data.
Use only non-secret values. Each file is limited to 16 KiB of UTF-8.
All steps of a job share another 16 KiB for environment values, outputs
and results. Its [job outputs](../CELLAR.md#step-execution) can take 2 KiB.
They can read `env` values of the workflow, the job and `GITHUB_ENV`, but
not those of a single step. A malformed entry or an exceeded limit fails
the step.

Steps can also write to `GITHUB_STEP_SUMMARY` and `GITHUB_STATE`. Crab
discards the summary, so the run page shows none. Only the `post` program of
the same [JavaScript action](#javascript-actions) gets the state.

```yaml
steps:
  - id: prepare
    run: |
      echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      printf 'targets<<END\nlinux\narm64\nEND\n' >> "$GITHUB_OUTPUT"
  - env:
      TARGETS: ${{ steps.prepare.outputs.targets }}
    run: printf '%s\n' "$TARGETS"
```

#### Rerun or cancel a workflow

1. In **Actions**, open a completed run and choose **Re-run jobs**.
   Write access and retained source are required. A run with execution
   disabled stays disabled.
2. Check that the attempt number increased and the commit stayed the same.
   Use **Previous attempt** and **Latest attempt** to compare job results.
   Both attempts share the original source expiration date.

For a failed run, **Re-run failed jobs** retries the failed jobs
and their dependents, including downstream cleanup steps. Other successful
jobs keep their evaluated outputs and link to the original logs. Their
sealed artifacts retain the original expiry. Choose **Re-run jobs** if
you need to refresh expired artifacts or repeat independent cancelled jobs.

If the response is lost, reload the same tab. If the old attempt is still
current, choose the same rerun option again. Crab reuses the saved submission ID
for that account, repository, run, attempt and rerun option. Closing the tab or clearing
session storage discards the ID. Check the latest attempt before retrying.

For an API rerun, send a fresh UUID and the displayed attempt number to
`POST /api/repos/{owner}/{name}/actions/runs/{run}/rerun`.

```json
{"submission_id":"f33b6a2b-64a8-4883-9e01-0169cc993129","expected_attempt":1}
```

Add `"failed_only": true` for **Re-run failed jobs**, or `"job": "test[1]"`
for **Re-run job** on a completed successful or failed run.
Use the exact expanded job ID. Crab reruns the selected job and its
dependents, preserving independent failures, outputs and original logs.
A skipped job or a job blocked by matrix fail-fast cannot run independently.
Omit both fields for the whole workflow. Changing scope or job requires a
fresh submission ID.

HTTP 202 returns the same `run.key.run` and a new `run.key.attempt`.
Retry an uncertain submission with the same body and account. A competing
submission for the same attempt returns 409. Refresh the run before trying
again. HTTP 429 means the repository queue is full.

Crab reuses the captured inputs, workflow, action pins and commit even if
the branch moved. It refuses a new attempt while cleanup is outstanding,
after source expiry or if workflow identity, catalog or required executor
approval changed.

A new attempt of a push, pull request or merge group run reports through the
original check. Crab returns 409 once the run no longer owns that check, so an
old result cannot replace a newer one.

| Run | A rerun is refused after |
| --- | --- |
| Push | Another run of the same plan starts for that branch and commit |
| Pull request | The pull request closes, a merge starts, its branches change or a newer event replaces the run |
| Merge group | The candidate leaves the queue or is rebuilt |

Title, review and draft edits do not matter. A run that ended with
`check_limit` never owned a check and cannot be rerun.

A failed candidate at the front of the merge queue leaves the queue at once.
Queue the pull request again. A failed candidate further back can be rerun
while it waits. The queue's check timeout still counts from the first attempt.

Add `?attempt=N` to a run or artifact URL to read a specific attempt.
Omit it for the latest. Send `attempt=N` on **every** log page and cancellation
request. Omitting it on these two routes selects attempt 1, so an old cursor
or delayed cancellation cannot affect a newer attempt.

Writers can cancel an active run with
`POST /api/repos/{owner}/{name}/actions/runs/{run}/cancel?attempt=N`
(no body). A superseded attempt number returns 409.
HTTP 202 means cancellation is pending. Poll the same run until it leaves
`cancelling`. Cancellation includes blocked jobs. A timeout that already
committed still wins. Repeating the request after the terminal receipt
returns 204. Unknown runs and runs from a previous ownership epoch return
404. A writer cancellation leaves the run's `superseded_by` empty.

#### Runs after a repository transfer

A transfer starts a new ownership epoch. Runs of the former owner are no
longer listed and cannot start another job.

| Work of the former owner | Result |
| --- | --- |
| Running job | Loses its lease and stops within about a minute |
| Queued run | Ends as `cancelled` once the running jobs have stopped. A planning-only run ends at its queue deadline. |
| Push or pull request without a run | Starts no run |
| Source, cache, log or artifact | Is removed on its usual schedule. A cache counts toward the repository limits until then. |

An executor approval names one ownership epoch. Sign a new one before the new
owner's workflows can run.

#### Runs of a deleted repository

[Deleting a repository](repository-apis.md#delete-and-restore-an-organization-repository)
stops its Actions work.

| Work of the deleted repository | Result |
| --- | --- |
| Running job | Loses its lease and stops within about a minute |
| Queued run | Starts no job and ends at its queue deadline or earlier |
| Push, pull request or manual request without a run | Waits for a restore, then starts no run |
| Private source refs | Stay until a restore, then are removed on their usual schedule |
| Cache, log or artifact | Is removed on its usual schedule |

A deletion starts a new ownership epoch, as a transfer does. A restore keeps
that epoch. Runs from before the deletion are no longer listed, and executor
approvals need a new signature.

#### Workflow artifacts

Open **Actions → Artifacts** to browse each run's latest attempt, five runs
per page. Filter the page by archive name, title, workflow path or commit.
Sort by size or expiration, copy a SHA-256 digest, or download a ZIP.
Open an individual run to browse earlier attempts. Archives expire on their
original schedule.
Check the ZIP against the displayed SHA-256. Repository readers can fetch
the same bytes with
`GET /api/repos/{owner}/{name}/actions/runs/{run}/artifacts/{artifact}?attempt=N`.
The server-relative `artifact-url` output includes the producing attempt.
Keep the query string when sharing a link. After a rerun, an unqualified
request searches only the latest attempt. A mismatched artifact ID and
attempt return 404 even if the new upload has the same name.

Access is checked again after reading the object. Expired uploads disappear
from the run. Artifacts contain the original files without log redaction.
Keep credentials and other private data out of the upload path.

The [two-job example](../tests/actions/artifacts.yml) uploads `dist` and
restores its contents under `out` in a dependent job. Both steps run
locally on an approved executor.

| Action | Supported inputs | Outputs |
| --- | --- | --- |
| `actions/upload-artifact` | One or more file, directory or pattern lines in `path`, optional `name` (default `artifact`) | `artifact-id`, server-relative `artifact-url`, `artifact-digest` |
| `actions/download-artifact` | One `name` from this attempt, optional destination `path` (default workspace) | `download-path` |

Use relative paths or paths under `${{ github.workspace }}` or `${{ runner.temp }}`.
The [temporary directory example](../tests/actions/artifact-context.yml)
names the upload with its run ID and attempt and passes that name to
the next job through a job output. Crab checks names and paths again
after expanding expressions.

An upload accepts up to 64 pattern lines and 4 KiB of input under one
root. Use `*` within a path component, `**` as a complete component and
`!` to exclude a match. Later matches take precedence. For example,
`dist/**` followed by `!dist/private/**` keeps the paths relative to
`dist`. Only inclusion lines determine the common directory.
Downloads take one destination directory.

Uploads skip hidden files unless `include-hidden-files` is true. An empty
selection defaults to `if-no-files-found: warn`. Use `error` to fail or
`ignore` to skip the warning. `retention-days` sets how long the server keeps
an artifact. More than 30 count as 30, and so does 0 or no value. A step
expression may supply the number
as an integer or decimal digits. Crab rejects invalid literals during planning
and fails an invalid expanded value before reading files.

The [rerun example](../tests/actions/artifact-rerun.yml) sets
`retention-days` to `${{ github.run_attempt }}`. The first upload expires
after one day and the second after two. Each deadline starts at upload.
An expired ZIP returns 404 even while deletion is pending. Job logs and
other attempts keep their own deadlines.

Names are immutable within an attempt and limited to 128 bytes. Each
upload accepts up to 1,024 regular files, 16 KiB of selected path names
and 16 MiB of content. Keep the search root narrow. The runner visits at
most 2,048 entries and returns up to 64 KiB of encoded inventory.
Each attempt allows 64 reservations and 1 GiB of ZIPs. Restoring can replace regular
files in the destination. Character classes, `?`, links, `.git`, SHA-pinned
artifact actions and cross-run downloads are outside this profile.

#### Dependency caches

The [two-job workflow](../tests/actions/cache.yml) uses three local cache
actions without contacting GitHub.

| Action | When it reads or saves |
| --- | --- |
| `actions/cache` | Restore now and save on job success after a miss or prefix match |
| `actions/cache/restore` | Restore or look up a key without scheduling a save |
| `actions/cache/save` | Snapshot the files at this step, before later steps can change them |

All three require `path` and `key`. Choose paths under one root, either the
workspace, `runner.temp` or the private job home. Use `~/` for paths
such as `~/.npm`. This root stays fixed even if a step changes `HOME`.
Use a nonempty key of up to 512 bytes. Keys cannot contain commas or control
characters. For restores, list up to nine prefixes under `restore-keys`,
one per line. The key itself is the first prefix, as on GitHub. The last
column applies only to the combined action.

| Match | `cache-hit` | After a successful job |
| --- | --- | --- |
| Exact key | `true` | Keep the original entry |
| Newest entry under the first matching prefix | `false` | Try to save under the requested key |
| Miss | Unset | Try to save under the requested key |

Set `lookup-only: true` to skip the download. Set `fail-on-cache-miss: true`
to fail the step on a miss. A required miss never schedules a save.
The standalone restore exposes the requested `cache-primary-key` even
on a miss. On a hit it also exposes `cache-matched-key`. Pass the primary
key to the save step and skip saving on an exact hit.

Crab publishes both kinds of save only after the executor signs a successful
job result. An explicit save followed by a failed or cancelled job cannot
populate a future cache. Saves accept only `key` and `path`.
Plan for a cold cache on every run. Concurrent saves keep the first
published entry. An exhausted quota skips the save. So does a selection
that is empty or holds links, special files, more than 1,024 files or more
than 16 MiB. The step then succeeds with a warning in its log.

The event and branch of a run decide which entries it can use:

| Run | Saves | Restores |
| --- | --- | --- |
| Push | For its branch | Those of its branch |
| Pull request, merge group | Nothing | Those that pushes to its base branch saved |
| Manual run | For manual runs of its branch | Those of manual runs of its branch |

So an earlier commit of a pull request cannot influence a required check. Entries
also belong to one workflow, signed approval, runner architecture and path input.
A renewed approval keeps its entries. Any other change of it causes a miss, and
so does a transfer of the repository.

Cache only disposable regular files. Hidden files are included. Never
cache credentials. The artifact path patterns, file limits and attempt
quota above apply. Caches preserve regular files' read, write and execute
permissions, including executable tools. Special mode bits, links and
cross-OS archives are unsupported. Public artifact transfers always use
`0644`. Caches stay out of artifact lists and downloads.

Entries expire seven days after reservation. A hit updates recency without
extending expiry. Each repository can reserve 512 entries or 5 GiB of ZIPs,
whichever comes first. Crab starts evicting least recently used entries when
fewer than 16 slots or 16 maximum-size ZIPs remain available.

Cleanup waits for the producing attempt to retire and for current restore
holds to end. Abandoned saves and losing writers become eligible immediately
after retirement. Deletion closes the entry to new readers. Quota remains
charged through retries until storage deletion and billing cleanup succeed.
If no entry is safe to evict, a new save may be skipped at the hard limit.

Writers can see and remove saved entries under **Caches** in **Actions**, or
list them with
`GET /api/repos/{owner}/{name}/actions/caches`. Each entry in `caches` has an
`id`, `key`, ZIP `bytes`, `last_used_ms`, `expires_ms` and the `run` that saved
it, or null if that run is gone. `usage` counts every reservation toward the
limits, including unfinished saves and pending deletes. Entries are newest
first. Pass a non-null `next` as `before` to continue. The optional `limit`
accepts 1–20 and defaults to 20. Readers get 403, because a key can contain
step output that logs redact.

To save a key again before it expires, remove its entry with
`DELETE /api/repos/{owner}/{name}/actions/caches/{id}`. HTTP 204 means later
jobs miss and can save the key. Restores that already selected the entry
finish normally. Repeating the request returns 404.

#### Execution logs

Open a run in **Actions** to see its summary, job graph and artifacts.
Use the plus and minus buttons to zoom and the percentage to reset.
Job durations measure the time from executor claim through release.
**Annotations** links each failed job to its workflow definition at the
run commit when the source position is available. Choose **View logs** to
inspect a job. The log of a running step gains its new lines within seconds.
Choose **Follow output** to stay at its end. For repository writers, visible
error commands such as
`::error file=src/lib.rs,line=12,col=4::Unexpected value` link to the
reported source line in the same revision. Only a repository-relative
path and a positive line number produce a link. A reported location is
a claim by the workflow. Crab does not fetch the file until you open it.

The [signed executor approval](../CELLAR.md#actions-executor-enrollment)
decides what logs show. Without either option every line reads
`[redacted]`.

| Approval | Text in the log |
| --- | --- |
| `log_text` | All output, as a terminal would show it |
| `log_lines` | Up to 16 exact lines. All others read `[redacted]`. |

With `log_text`, Crab removes terminal control characters and keeps the last
state of a line that redraws itself, such as a progress bar. It cuts a line
after 4,096 characters and marks it with `[cut]`.

To hide a value, print an `add-mask` command before the value appears. Logs
then show `***` in its place for the rest of the job.

```sh
echo "::add-mask::$value"
```

A mask covers logs only. Step outputs, caches and artifacts keep the value.

Expand a step to inspect its output. **Jump to failure** opens a page
with a nonzero exit code. UTC timestamps mark when the runner received
each complete line, including redacted lines. **Search job** and **Download job log**
read all pages of a sealed job in order, up to 64 pages. Searches count
all matching lines and display 100 links at a time. Downloads include UTC times
where recorded. A rejected or incomplete read discards the entire result.
The in-step search and **Download page** cover the displayed page only. Select another step to jump to
its first page. Writers can choose **Follow
output** once the first page arrives. The viewer keeps the last page
visible until the next one arrives. Use **Pause** to read at your own pace
or **Previous** to review earlier output. If collection ends early, the
viewer marks the log incomplete.

Repository writers can read one page at a time with
`GET /api/repos/{owner}/{name}/actions/runs/{run}/jobs/{job}/logs?cursor=0`.
URL-encode the expanded ID from `jobs[].id` as one path segment.
For example, `build[0]` becomes `build%5B0%5D`. Continue with the returned
`next` cursor. A page contains `job`, `cursor`, `next`, `step`, `open`,
`complete`, `eof`, `expires_ms` and the job log's current `sha256`. The
`steps` list contains pairs of zero-based step index and first page cursor.
`labels` provides static step names, action references or step IDs when
available. `failures` maps a step index to the page cursor and exit code.
Each stream’s `times_ms` contains one Unix millisecond timestamp per line.
`step.recorded_ms` is the separate page time.
The `annotations` map records the first page cursor for each of up to 50
visible error commands of at most 512 bytes. Redaction applies before indexing.

A step can span multiple pages. Group them by the zero-based `step.index`
and append each stream in `step.part` order. A page is full at 256 lines on
either stream or about 31 KiB of text. A full page has `partial: true`, even
if the command is still running. The final page of the step has
`partial: false` and includes the exit code, or null for a skipped step.
Byte counts are per page and stream. Each stream accepts 4 MiB per step.
The two streams share 16 MiB across the job, including redacted bytes.
Exceeding either limit fails the step.

A job has at most 64 pages, and every later step keeps one of them. A step
can fill half of the other free pages, and the last step all of them. Without
`log_text` it can fill at most eight. The last page of a longer step keeps the
approved lines and the newest others. Crab adds two kinds of lines of its own.

| Line | Meaning |
| --- | --- |
| `[N lines not recorded]` first in a stream | The stream had more lines than the pages hold |
| `Error: …` or `Warning: …` last in `stderr` | Why Crab failed the step or skipped a cache or artifact |

Each page becomes visible after Crab verifies its contents in
repository storage. If a page is missing or fails verification, the
request fails. Retry the same cursor. A failed read cannot establish EOF.

Unknown jobs, missing logs and positions past the current end return 404.
At the current end, `step` is null. Visible lines of a page that is not
complete appear in `open` within about three seconds. This grows to 36
seconds in a job that has run for an hour. `open` has the fields of `step`
and the step's `label`. Read the same cursor again until `step` replaces it.
The complete page repeats these lines. The last page that a step can fill
has no live view.

A drained terminal stream seals the
log (`complete`). The final page then has `eof: true`. Cancellation or
collection failure can leave an incomplete log. Its last lines stay in
`open`. If the job reached its time limit or lost its runner, `open` ends
with that reason, even without other output. Check the run state before
polling again.

After retirement and terminal delivery, ActionRun sets `expires_ms` to
30 days after acknowledgement, independently of source expiry. At that
deadline reads return `expired: true`, the digest, completeness and page
count. The cleanup alarm deletes the stored pages and frame checkpoints.
A `purged: true` receipt confirms deletion of the job's published pages
and any outstanding upload, including storage accounting release. The run
result stays available.

#### Concurrency

Workflow and ordinary job `concurrency` accept a string or a mapping such as

```yaml
concurrency:
  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
```

Here a new commit cancels the older run of the same pull request, while
pushes to a branch run one after another.

A group can use inputs and [the values of its run](#values-of-a-run). It needs
up to 1,024 bytes without control characters. An empty group returns 422, for
example `${{ github.head_ref }}` on a push. Add a fallback, such as
`${{ github.head_ref || github.run_id }}`.

Group names are case-insensitive across workflows in the same repository
and ownership epoch. Include the workflow name to keep distinct workflows
in separate groups.

With the default `queue: single`, one run or job holds a group and at most
one other waits for it. The newer run's `cancel-in-progress` decides what
happens to an older one.

| The older run or job | `false` (default) | `true` |
| --- | --- | --- |
| Holds the group | Finishes first | Is cancelled |
| Waits for the group | Is replaced | Is replaced |

In every case the next run starts only after the holder's sandbox is gone,
so two deployments in the same group never overlap.

Runs compete in the order Crab received their events, even if planning
finishes in another order. An older run that joins late is cancelled instead
of replacing a newer one. As on GitHub, a job with `needs` joins its group
when it is ready, so a slow older run can still deploy after a newer one.
Put the whole workflow in a group to prevent that.

Work that the enrolled executor cannot start, such as a planning-only run,
never replaces work it can start. As a holder with nothing running, it
always gives way.

A waiting run is `pending` and names the holder in `waiting_for`. For job
groups, `waiting_jobs` maps each waiting job to the run that holds its
group. A run that waits for its workflow group claims no job group yet.
Waiting does not extend the [queue deadline](#queue-a-manual-run-for-planning).
A run that has waited for an hour ends as `timed_out`, so use
`cancel-in-progress: true` for runs that take most of an hour.

Poll a replaced run for `superseded_by` and `cancelling`, then `cancelled`
once its slot is released. A timeout that committed first remains
`timed_out`. Retrying a submission does not claim the group again. The
planner freezes a boolean or boolean expression for `cancel-in-progress`.

Job groups also accept matrix values, for example
`concurrency: build-${{ matrix.variant }}`. Only queued jobs take a slot.
A replacement cancels the displaced leg and records the replacing run in
that job's `superseded_by`. In an otherwise ready matrix of ordinary
jobs, the next blocked leg can now enter the `max-parallel` window.
Only then does it claim its concurrency group. When all
prerequisites have been cancelled or skipped, jobs that require implicit
success are skipped, including dependent local workflow calls. If no work
remains, the run concludes as `cancelled`. Explicit status checks such as
`always()` are evaluated again once prerequisites settle. If several ready
legs share a group, the first runs, the last one in expansion order waits
and those between are cancelled. With `cancel-in-progress: true`, or
without an approved executor, only the last one stays queued.
Use different groups for a workflow and its jobs. A collision within that
run, concurrency on a reusable workflow call or called workflow root, and
`queue: max` are rejected.

After the first reservation the Git publication fence tracks default-branch
workflow names. Removing and later restoring a file assigns a new workflow
ID. A failed or incomplete publication listing also retires prior IDs.
This tracking does not enqueue push events.

New repositories start prepared. For an existing repository use the
management listener's `GET /internal/repositories/{owner}/{name}/actions-state`.
If outdated, POST `{"version":0}` there before dispatch. Ordinary requests
never install missing repository state. Preparing an existing Actions
ledger adds the open PR indexes without resetting the queue or workflow
identities. Use fresh development Cells if you ran the unreleased
PR-opening prototype. It stored PR events without the activity field.
Upgrade all serving peers together before enabling updates.

## Connect a CI pipeline

Crab can start a configured CI pipeline for each ready pull request,
including open PRs when a connection is first enabled. It also tests a merge
candidate when the target branch requires the connection, both in the merge
queue and when a writer prepares the candidate.

Crab starts a build of a pinned
control revision, and the trusted steps fetch the exact Crab SHA over Git HTTP. A
private PR or a PR from a private organization fork needs no copy on another
Git host.

For fork PRs, connect the pipeline to the upstream repository. Each
result can link to its provider build on the PR **Checks** tab. **Settings →
Integrations → Recent runs** shows dispatch IDs and results.

Crab supports Buildkite, GitHub Actions, GitLab CI/CD, Azure Pipelines, and [external CI connectors](#external-ci-connectors)
for pipelines. CodeRabbit, Clippy and reviewdog publish advisory reviews.
[Read-only connections](#import-existing-check-results) can also bring in existing
security, deployment and coverage results, including [deployment checks](#check-deployments-and-previews). Each repository can have up to
16 connections across both kinds.

CI platforms that already schedule their own jobs can subscribe to signed
[`pull_request` webhooks](#send-repository-webhooks), fetch the reported head
through ordinary Git with repository-scoped read credentials, and use the
[status](#report-a-commit-status) or [check run](#create-and-update-a-check-run)
API to report the exact SHA.

Configure a required check by name for this path.
Use a connected pipeline for **Required CI connections** and automatic
testing of merge candidates. To report a fork head, pass `?pull={number}` and
use the current fork-head SHA.

On a server with sign-in and a shared `auth.state_key_file`, open **Settings →
Integrations → Add integration** as a repository administrator. Choose a provider,
name the check, and enter the trusted job and its credential.

| Provider | Job settings | Credential |
| --- | --- | --- |
| GitHub Actions | Control repository name and ID, workflow ID, branch, commit SHA, App ID and installation ID | GitHub App private key (PEM) |
| Buildkite | Organization and pipeline slugs, pipeline UUID, branch and commit SHA | Buildkite API token |
| GitLab CI/CD | GitLab.com project ID, branch and commit SHA | Project access token with `api` scope |
| Azure Pipelines | Azure DevOps organization, project slug or ID, YAML pipeline ID, branch and commit SHA | Personal access token with Build (Read & execute) |
| External CI | Connector label, existing public HTTPS endpoint, job and revision | Connector Bearer token |

Choose **Save integration**, then copy the issued Crab CI token into the trusted
provider job as `CRAB_CI_TOKEN`. Set `CRAB_ORIGIN` to Crab's canonical HTTPS
origin. The Repository Cell stores the job and its credential in separate encrypted
documents. Each uses a different key derived from the shared state key.
Repository credentials belong to a single job.

Use an organization provider
account to share access. All serving replicas read the same connection. The running worker picks
it up without a server configuration change or restart. Disconnecting removes
the active configuration and revokes the job's access to Crab. To replace a
provider credential or pinned job, add the replacement, update any required
branch rules, then disconnect the old connection.

Operators can also preconfigure pipelines for a repository. Add the same
`[[pipelines]]` entries to every serving replica and configure the same shared
`auth.state_key_file` used for the other integrations. Each entry names its
`provider`, a unique `id`, the `crab_repository`, and the provider settings
shown below.

Buildkite and GitHub Actions pin a control `branch` and `commit`.
External connectors pin a `job` and `revision`. Changing the pipeline
identity or control revision requires reconnecting it before new results can
satisfy policy. When using it as a required check, update the branch rule to
select the new connection.

If you used the earlier `[github_actions]` configuration, replace it with a
`[[pipelines]]` entry, reconnect it in **Settings → Integrations**, and select
the new connection in each branch rule that required the old check.

For an operator-configured pipeline, select it in **Settings → Integrations**, name the check, and
optionally choose an **Advisory review**. Save the displayed CI token as
`CRAB_CI_TOKEN` for the pipeline's trusted steps, and set `CRAB_ORIGIN` there to
the canonical Crab HTTPS origin. Every provider passes each build the same
variables:

| Variable | Value |
| --- | --- |
| `CRAB_RUN_URL` | The build's Crab run under `https://git.example.com/ci/runs/` |
| `CRAB_HEAD_SHA` | The PR head or merge candidate to test |
| `CRAB_BASE_SHA` | The PR's base branch tip. Empty for a candidate |
| `CRAB_REVIEW` | `1` for CodeRabbit, `clippy` for Clippy, or `reviewdog` for reviewdog. Empty for merge candidates and jobs without a reviewer |

The run accepts only the connection's current tokens, for 24 hours after Crab
creates it. Checkout also requires that the PR head and base, or the
candidate, are still current:

| Endpoint | Purpose |
| --- | --- |
| `{CRAB_RUN_URL}/head.git` | Git fetch of `CRAB_HEAD_SHA` with Basic user `crab-ci` and password `CRAB_CI_TOKEN` |
| `{CRAB_RUN_URL}/base.git` | Git fetch of `CRAB_BASE_SHA` for a PR head, with the same credentials |
| `POST {CRAB_RUN_URL}/confirm` | `{"sha":"<CRAB_HEAD_SHA>"}` with Bearer `CRAB_CI_TOKEN` after the tests pass. Include [policy decisions](#require-policy-results-from-a-trusted-job) when configured. |
| `POST {CRAB_RUN_URL}/review` | The advisory review report with Bearer `CRAB_REVIEW_TOKEN` |

A passed build counts only after its run is confirmed. A build that passes
without a confirmation requires attention. Crab answers a confirmation with
`204`, or with `409` when the SHA differs or the run's result was already
decided. Copy [`crab_ci.py`](../examples/ci/crab_ci.py) into your trusted
control repository. It sends tokens only to a run URL under `CRAB_ORIGIN`:

- `python3 crab_ci.py checkout DIR` fetches `CRAB_HEAD_SHA` into the new
  directory `DIR` and verifies it.
- `python3 crab_ci.py confirm` confirms `CRAB_HEAD_SHA` for a job without policy requirements.
- `python3 crab_ci.py review` runs CodeRabbit when `CRAB_REVIEW` is `1`.
  For Clippy or reviewdog use [a report artifact](#import-advisory-review-reports).
  With an empty `CRAB_REVIEW` the review step exits without posting.

Make failing tests stop the build before it confirms. Run PR code in an
isolated environment that cannot read `CRAB_CI_TOKEN`, the review secrets, or
the provider's agent credentials. The checkout serves Git objects. For projects
that require LFS or Crab file hydration, provide separate, read-only payload
access.

### Share a job across an organization

1. An organization owner opens **Organization settings → Integrations → Available**, searches
   the catalog and chooses a provider. For GitHub, use
   [guided setup](#connect-through-github). For GitLab, Azure Pipelines, Buildkite,
   Vercel, Cloudflare Pages and Render, [choose resources by name](#choose-resources-by-name).
   Select **Set up manually** to enter a known target directly.
   For manual setup, enter a unique connection name, the trusted job
   settings above and a credential scoped to the control project.
   For manual GitLab CI/CD setup, choose **Find GitLab projects**. For Azure,
   enter the organization, project and token, then **Find Azure pipelines**.
   These optional lookups return up to 50 resources. Enter an ID directly if
   the desired job is outside that list.
2. Optionally choose **Advisory review** or add **Required policy results**.
   These are independent. Only required results affect the pipeline decision.
   Choose **Save integration**.
   If enabled, keep the separate `CRAB_REVIEW_TOKEN` in the reporting step.
   Install the displayed `CRAB_CI_TOKEN` once in
   the trusted job and set `CRAB_ORIGIN`. Each shared connection has a separate
   token. Use isolated control jobs so one connection cannot overwrite another
   connection's secret. Saving validates the configuration locally. Verify
   permissions and the control revision with a real PR before requiring it.
3. In each repository, an admin selects **Settings → Integrations → Available
   from your organization → Use connection**. Crab starts testing ready PRs
   with the selected job. Check **Recent runs**, then require that connection
   in branch rules if desired. The reviewer applies to every attached repository.
4. Disconnecting in the repository affects only that repository. Removing
   the shared job in organization settings revokes it everywhere. Repositories
   show the pipeline as unavailable and previous successes no longer count.
   To change the target, revision, reviewer or policies, create a replacement,
   attach it, update the rules and remove the old connection.

All repository admins in the organization can opt in to any shared job.
Grant only the permissions needed for CI. Treat the control job and its
maintainers as trusted for every attached repository. The shared token
can fetch and confirm current runs for that connection across those repositories.

Keep it in a trusted step separate from PR code. Repository admins receive
the job name, provider and label. Provider credentials stay encrypted in the
Organization Cell. A transfer invalidates the attachment, even after transfer
back. The limits are 32 shared jobs per organization and 16 connections of
all kinds per repository.

### Choose resources by name

In **Organization settings → Integrations → Available**, choose a provider.
Select a saved **Provider account**, or choose **Use a new credential**
and follow the provider link to create a scoped token. Choose **Continue**.

For Azure, also enter the organization
name from `dev.azure.com/{organization}`. Crab discovers resources using read-only
requests. Complete each selection within ten minutes. **Change credential**
clears all choices. Changing a project, branch or pipeline clears its dependent
selections.

| Provider | Access | Choose |
| --- | --- | --- |
| [CircleCI](https://circleci.com/docs/guides/toolkit/managing-api-tokens/) | Personal API token with Read access | A recent pipeline from a followed project, then the workflow. Crab saves the project slug and workflow name. |
| [Bitrise](https://docs.bitrise.io/en/bitrise-ci/api/authenticating-with-the-bitrise-api) | Workspace or personal token that can read apps and builds | An app and workflow. Crab saves the app slug and workflow name. |
| [GitLab CI/CD](https://docs.gitlab.com/user/project/settings/project_access_tokens/) | `api` and permission to run the control pipeline | Private project and [protected branch](https://docs.gitlab.com/api/branches/). Crab pins its current commit. Update the connection if the branch moves. |
| [GitLab commit status](https://docs.gitlab.com/api/commits/#list-commit-statuses) | `read_api` on the mirror | Project, sample branch and published status. Crab saves the status name and author ID. Each check reads the corresponding pull request or merge commit. |
| [Azure Pipelines](https://learn.microsoft.com/en-us/azure/devops/organizations/accounts/use-personal-access-tokens-to-authenticate) | Project and Team (Read) and Build (Read & execute) | Project, trusted YAML pipeline and [successful branch build](https://learn.microsoft.com/en-us/rest/api/azure/devops/build/builds/list?view=azure-devops-rest-7.1). Crab pins the project ID, pipeline ID, branch and commit. |
| [Buildkite](https://buildkite.com/docs/apis/managing-api-tokens) | `read_organizations`, `read_pipelines`, `read_builds` and `write_builds` for dispatch | Organization, control pipeline and a trusted passed build. Crab pins the pipeline UUID, branch and exact commit. |
| [Vercel](https://vercel.com/account/tokens) | Access to the team's projects and deployments, plus team listing | Team, project and Preview or Production |
| [Cloudflare Pages](https://developers.cloudflare.com/api/resources/accounts/methods/list/) | Account Settings Read and Pages Read on the intended account | Account, Pages project and Preview or Production |
| [Render](https://render.com/docs/api) | API key with service and deploy access | A Git-backed service |

Review the suggested name before saving. Deployment checks read results for the
exact Git commit. For [GitLab CI/CD](#gitlab-cicd), [Azure Pipelines](#azure-pipelines)
and [Buildkite](#buildkite), configure a trusted job with the Crab credentials
displayed after saving. Confirm a real run under
**Recent runs** before requiring a check.

The picker reads the first page of up to 50 resources, 10 for Pages projects.
Buildkite offers up to 20 passed builds from the default branch, excluding
blocked builds and unresolved Git references. Use manual setup for a different
trusted revision, a resource outside that page or a credential without account
listing permission.

### Connect through GitHub

Organization owners can use **Continue with GitHub** for GitHub Actions,
GitHub Checks and policy integrations with GitHub Checks as the result source.
If you already have a saved installation with the required permissions, choose
it and select **Use GitHub App**. Otherwise register a private
[GitHub App from a manifest](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest).

For an App you already manage, use **Set up manually** and supply its PEM.
Crab checks the App installation before saving. To use a GitHub token for
Checks, select manual setup and choose a saved token or enter a new one.

1. For repositories owned by a GitHub organization, expand **Register under a
   GitHub organization** and enter its handle. Leave this blank for a personal
   account. A private App can only be installed on its owning account.
2. If the same installation should support both workflows and checks,
   opt in to the additional permission. Otherwise keep the default.
   Select **Continue with GitHub** and keep the Crab tab open. Review and
   create the App in the GitHub tab. GitHub returns a temporary code to Crab.
   The server exchanges the code and keeps the private key encrypted.
3. Select **Install on GitHub**. Approve access only to the intended
   repositories. Return to Crab and choose **Load repositories**. This saves
   the installation for all owners even if you cancel the integration. Select
   a repository, then a workflow or a published check. The picker uses the
   first 50 repositories and up to 50 workflows or check runs.
4. Review the suggested name and target, then **Save integration**. Finish
   each selection within ten minutes. Canceling or disconnecting in Crab
   leaves the App on GitHub. Remove unused Apps from GitHub settings.

Both flows request Contents read access to resolve the default branch tip.
Actions also requests Actions write access. Select a private control
repository and an active workflow that accepts the [Crab inputs](#github-actions).
Crab pins the branch and commit. Configure the runner credentials as described
above before using the job.

Checks requests Checks read access. Crab starts with the default branch.
Use **Sample branch** to find a check that ran on a feature branch. Crab offers
the default branch and branches from the [first page of up to 50 branches](https://docs.github.com/en/rest/branches/branches#list-branches)
in that repository. Changing branches clears the selected check. Use manual
setup with a sample commit SHA for checks outside this list.

Crab saves the publishing App ID and check name. Each run checks the pull head
or merge candidate independently of the sample. The reader App is separate from
the publisher. Use the reader App ID shown under **Provider accounts** for rotation.

### Manage provider accounts

Open **Organization settings → Integrations → Provider accounts**. Owners see
each account, its credential version and the integrations that use it. The
organization can save up to 32 accounts and 32 jobs. See the
[credential vault design and cutover](provider-connections.md#hard-cutover).

- To add a token account, choose a connector under **Available**. Saving its
  first integration creates an account named after that integration. To keep
  two credentials separate, choose **Use a new credential**. Entering the
  same token again creates an independent account. Public GitHub Checks,
  Codecov and SonarQube results with a blank token create no account.
- Choose **Add integration** on the account to reuse it. A GitLab CI/CD
  account can also **Add status**. A status account cannot dispatch jobs.
  External CI and SonarQube accounts are bound to the exact saved endpoint.
- **Rotate token** changes access for all listed jobs. Crab checks the token
  format. Test the affected jobs before revoking the old token upstream.
  Netlify also supports reauthorization through its OAuth ticket flow.
- **Disconnect account** removes the credential and its dependent jobs.
  Attached repositories show the pipelines as unavailable. Required rules
  continue to block merges. Remove the access separately at the provider.

### Manage GitHub Apps

Choose **Add workflow** or **Add check** on a saved App. The installation
must grant the corresponding capability. Crab expects a single active
installation and lists the first 50 repositories. **Rotate key** verifies
a replacement PEM against the same installation. **Disconnect App** removes
the saved key and dependent jobs. Uninstall the App separately on GitHub.

### Manage shared connections

Owners can search **Connected** by name, provider or target. **Edit** renames
a job. Removing one job keeps its account available. Rotating an account
invalidates unfinished selections and preserves existing pins, attachments,
required checks and Crab runner credentials.

Choose **Test connection** to check read access without starting a job.

- GitHub Actions lists workflows in the control repository. Buildkite and
  Azure list pipelines. GitLab CI/CD lists projects. Deployment providers
  list projects, sites or services. Filter the returned page by name or ID.
  A missing target might be outside the first page.
- For a security or quality result, enter a commit SHA where the provider
  already published the configured result. A failed check can still prove
  read access.
- External CI has no standard read-only probe. Check **Recent runs** in an
  attached repository.

Verification reflects the latest manual test in the open view. It does
not guarantee dispatch permissions or affect merge checks.

### Require policy results from a trusted job

Choose **Policy results** in the organization catalog. For GitHub or GitLab,
select an [existing check](#import-existing-check-results) when the provider
already publishes a decision for each commit. For other tools, select a
trusted CI job as **Result source**. Repository admins can also start with
**Add integration**, choose a CI job and expand **Required policy results**.
One job can report many decisions under one required check.

The catalog lists policy names and their stable IDs in the `policies` array
of the organization and repository settings responses. These are results
from your CI job or a published status. Selecting a policy does not install
the vendor, start a scan, or authorize access to its API.

| Policy area | IDs for trusted job reports |
| --- | --- |
| Code and secrets | `github_code_security`, `github_secret_protection`, `semgrep`, `snyk`, `gitguardian` |
| Review and quality | `sonarqube`, `codacy`, `coderabbit`, `qodo`, `deepsource`, `codefactor` |
| CI, coverage and visual testing | `travis_ci`, `codecov_checks`, `chromatic` |
| Package previews and merge protection | `pkg_pr_new`, `mergify` |
| Dependencies | `socket`, `dependabot`, `renovate`, `rustsec`, `cargo_deny`, `black_duck`, `dependency_track` |
| Containers and infrastructure | `trivy`, `docker_scout`, `grype`, `checkov`, `kics` |
| Artifact integrity and provenance | `sigstore`, `cosign`, `slsa` |
| Application and release policy | `veracode`, `checkmarx`, `fortify`, `defectdojo` |

For example, a job configured with `configuration.policies` set to
`["cosign","snyk"]` must report both decisions. Generate a JSON file in a
trusted step outside the PR checkout. Bind each existing decision to the
current run and its verified SHA. Never copy a file supplied by PR code or
treat missing evidence as a pass. This example would block a merge.

```json
{
  "sha": "<full CRAB_HEAD_SHA>",
  "results": [
    {"provider":"cosign","state":"success"},
    {"provider":"snyk","state":"failure"}
  ]
}
```

Run `python3 crab_ci.py confirm --results results.json` in place of plain
confirmation. The helper sends only this aggregate document (up to 4096
bytes). A successful command means Crab accepted the decisions. A green
build still requires every decision to be `success`. The other allowed
states are `failure`, `error` and `skipped`.

Each appears as a step in the
check details. Missing, extra or duplicate policies fail confirmation. A
retry may repeat the same set in any order. A different decision requires
a new run. Verify both PR heads and synthetic merge candidates before
requiring the connection. The CI job is the authority for these results.

### Check deployments and previews

Use a deployment connector when a hosting service already builds the same
Git commit. Crab reads the deployment API directly. It does not upload code,
start builds, promote releases or change traffic.

1. Open **Organization settings → Integrations → Deployments and previews**
   to share a connection, or **Repository settings → Integrations → Add integration**
   to use it in one repository.
2. Select a service, name the check and enter its token. Supply the team or
   account ID where required. Choose **Find** to select a resource from up to
   50 results (10 for Cloudflare Pages), or enter its identifier manually.
   Pick the environment or deploy context that should count.
3. Save the connection. For a shared connection, select **Use connection** in
   each repository. No runner credentials or workflow changes are needed.
4. Open a PR with a matching deployment. Check **Recent runs** for its status
   and deployment ID. Verify that the provider also receives synthetic
   merge candidates before making the connection a merge requirement.

| Provider | Connection settings | When the check passes |
| --- | --- | --- |
| [Vercel](https://vercel.com/docs/rest-api/reference/endpoints/deployments/list-deployments) | Team ID, project ID, preview or production and a token with project and deployment access | Git source SHA matches and the deployment is ready. Production also requires promotion. Custom environments are excluded. |
| [Netlify](https://docs.netlify.com/api-and-cli-guides/api-guides/get-started-with-api/) | Site ID, deploy context and a token with site access | A matching Deploy Preview, branch deploy or production deploy is ready and was not skipped. |
| [Cloudflare Pages](https://developers.cloudflare.com/api/resources/pages/subresources/projects/subresources/deployments/methods/list/) | Account ID, project name, preview or production and a token with Pages Read access | The final deploy stage succeeds. A skipped deployment or a checkout marked dirty cannot pass. |
| [Render](https://api-docs.render.com/reference/list-deploys) | Git-backed service ID and an API key with service access | The service reports a live deployment of the Git commit. Image digests alone do not qualify. |

For organization connections, Netlify also supports **Authorize with Netlify**.
Enter the public client ID of a [Netlify OAuth application](https://docs.netlify.com/api-and-cli-guides/api-guides/get-started-with-api/).
Choose **Start authorization**, follow **Approve on Netlify**, review the
application and permissions, then return and choose **Finish authorization**.
Select the site and save within 10 minutes. Use the same flow under **Edit**
to replace a grant. The provider access token stays on the server.

Crab requests up to 50 deployments per lookup (10 for Cloudflare Pages).
It waits when the requested commit is absent from that page. Multiple
matches require attention.

Once a deployment ID is recorded, the same
attempt cannot switch to a new one.
Results are snapshots. A later rollback does not change a completed check.
If the service deploys only after merge, leave the check optional.

For Vercel, check the actual deployment target in the dashboard before
choosing preview or production. Use a Git-backed deployment. A commit SHA
in CLI upload metadata alone cannot satisfy the check.

### Import existing check results

In **Organization settings → Integrations**, choose **Existing CI workflows**
or **Security and quality results**. For a single repository, use
**Repository settings → Integrations → Add integration**.
An organization owner saves the source once. Repository admins attach it with
**Use connection**. Saving a result source issues no checkout or review tokens.

| Source | What to configure | Passing result |
| --- | --- | --- |
| [CircleCI](https://circleci.com/docs/api/v2/index.html#tag/Pipeline) | Project slug (`gh/owner/repo`, `bb/owner/repo` or `circleci/org-id/project-id`), exact workflow name and personal API token | One pipeline with the exact VCS revision and one matching workflow with status `success` |
| [Bitrise](https://docs.bitrise.io/en/bitrise-ci/api/managing-an-app-s-builds) | App slug, exact workflow name and API token | One build for that app, workflow and commit hash with status `1`. Both aborted states are nonpassing. |
| [GitHub Checks](https://docs.github.com/en/rest/checks/runs#list-check-runs-for-a-git-reference) | GitHub.com owner/repository, exact check name and numeric publishing App ID. Use a token with Checks read access for private repositories. | One matching completed check with conclusion `success` |
| [GitLab commit status](https://docs.gitlab.com/api/commits/#list-commit-statuses) | GitLab.com project ID, exact status name, numeric author ID and a token with `read_api` access | One matching status with state `success` |
| [SonarQube Cloud or Server](https://sonarcloud.io/web_api/api/qualitygates/project_status) | Public HTTPS base URL, project key, branch and a token with Browse permission for private projects | Exactly one matching revision among the 100 most recent branch analyses and an `OK` quality gate for that analysis ID |
| [Codecov](https://docs.codecov.com/reference/repos_commits_retrieve) | GitHub owner/repository and minimum whole percentage from 1 to 100. Supply a Codecov API token for private data. | Completed commit report whose total coverage meets the threshold |

For CircleCI, the sample pipeline only supplies workflow choices. For each
check Crab looks at the first page of project pipelines and requires a complete
workflow list for the matching pipeline. Bitrise checks up to 50 recent builds
of the selected workflow.

If the commit falls outside these windows the check
stays pending. Duplicate matches on the returned page require attention.
Use **Test connection** with a known commit SHA to verify the saved target.
Only require workflows whose definition and results you trust.

For manual GitHub or GitLab setup in either settings page, enter a sample commit SHA
and choose **Find published results**. Select the name and publisher together
from the first 50 results. The sample SHA is used only for discovery.

Under **Policy results**, entries marked **GitHub Checks** also require the
listed publisher's App slug on every GitHub result. Use the generic GitHub
Checks connector for a custom workflow published by another App.

| Provider | Choose a check from | What to look for |
| --- | --- | --- |
| Travis CI | [travis-ci](https://github.com/apps/travis-ci) | The required job or build |
| Chromatic | [chromatic-com](https://github.com/apps/chromatic-com) | The visual test or review decision |
| Codecov Checks | [codecov](https://github.com/apps/codecov) | A published patch check such as `codecov/patch`. For a numeric repository coverage threshold use the direct Codecov connector. |
| CodeFactor | [codefactor-io](https://github.com/apps/codefactor-io) | A code quality result with [GitHub Checks enabled](https://docs.codefactor.io/common-tasks/github-checks/) |
| DeepSource | [deepsource-io](https://github.com/apps/deepsource-io) | The required analysis result |
| pkg.pr.new | [pkg-pr-new](https://github.com/apps/pkg-pr-new) | The package preview result |
| Mergify | [mergify](https://github.com/apps/mergify) | A [merge protection](https://docs.mergify.com/merge-protections/setup/) reported as a check run |

These presets read existing check runs. If the service only publishes a
commit status, enable check runs in the service or have a trusted CI job
report the policy. A PR-only result cannot satisfy a merge candidate check
unless the provider also reports on the candidate commit.

The direct SonarQube reader uses `api/project_analyses/search` and
`api/qualitygates/project_status`. A missing revision stays pending. Multiple
matches, a missing gate or an unrecognized gate cannot pass. For PR-only
analyses absent from the branch history, use a published check or CI job.

For example, use the exact name and publisher of an existing security policy
check or a staging deployment status. Verify who can publish under that name.
An App shared by multiple workflows identifies the publisher only.

Restrict who can change the workflow and avoid duplicate check names. Crab imports the
outcome and eligible links. It does not execute the job or import individual
security findings.

Crab compares provider results with the requested commit SHA. It never pushes
source to a mirror. The configured project must already receive the **same Git
commit**. A check on a control repository's workflow commit cannot qualify
the PR's source commit. A shared result source uses one fixed provider
repository for every attachment. Attach it only where that mapping makes sense.

Check **Recent runs** on a PR before requiring a result. Missing results stay
pending until the run expires after 24 hours. A mismatched publisher or
ambiguous result requires attention. Once Crab observes an ID it will not
switch to another result in the same attempt. **Rerun check** on a completed
PR head reads the provider again.

It never starts a new provider job.
A completed result is a snapshot. Require a result in branch protection only
if the provider also receives and reports on the synthetic merge candidate SHA.
Without that mirror, use a dispatched CI job for the merge requirement.

### GitLab CI/CD

Use a private GitLab.com control project and a protected branch. Give the
token's role permission to run the pipeline on that branch and supply
[pipeline variables](https://docs.gitlab.com/ci/variables/#restrict-pipeline-variables).
Keep `CRAB_CI_TOKEN` masked and protected. Restrict pipeline creation to
trusted callers.

Crab checks the branch tip before using the
[GitLab pipelines API](https://docs.gitlab.com/api/pipelines/#create-a-new-pipeline)
and checks the returned project, source, branch, commit and pipeline ID.
GitLab queues by ref, so keep the control branch fixed during dispatch.

In the trusted project, use a runner with Python 3 and Git. Supply your own
`test-in-isolation` that keeps untrusted code away from secrets.

```yaml
crab-check:
  rules:
    - if: '$CI_PIPELINE_SOURCE == "api" && $CRAB_DISPATCH'
  script:
    - python3 crab_ci.py checkout crab-source
    - ./test-in-isolation crab-source
    - python3 crab_ci.py confirm
```

### Azure Pipelines

Use an Azure DevOps Services YAML pipeline. For manual setup, enter a project ID if the name
contains spaces. In the pipeline UI allow [queue-time overrides](https://learn.microsoft.com/en-us/azure/devops/pipelines/process/variables?view=azure-devops#allow-at-queue-time)
for `CRAB_RUN_URL`, `CRAB_HEAD_SHA`, `CRAB_BASE_SHA`, `CRAB_REVIEW` and
`CRAB_DISPATCH`. Keep `CRAB_ORIGIN` fixed and `CRAB_CI_TOKEN` secret.
Crab [queues the pipeline](https://learn.microsoft.com/en-us/rest/api/azure/devops/pipelines/runs/run-pipeline?view=azure-devops-rest-7.1)
with the control branch and commit for the self repository. It verifies the
pipeline, source revision and run number when polling.

```yaml
trigger: none
pr: none
pool:
  vmImage: ubuntu-latest
steps:
  - checkout: self
  - bash: python3 crab_ci.py checkout crab-source
    env:
      CRAB_CI_TOKEN: $(CRAB_CI_TOKEN)
  - bash: ./test-in-isolation crab-source
  - bash: python3 crab_ci.py confirm
    env:
      CRAB_CI_TOKEN: $(CRAB_CI_TOKEN)
```

Both providers receive the four standard variables plus the dispatch ID as
`CRAB_DISPATCH`. Crab follows only the run ID from its own create response.
If that response is lost, inspect the provider by dispatch ID before retrying
from **Recent runs**. Crab never repeats the create automatically.

### Buildkite

Use a private Buildkite pipeline whose control repository and pipeline
configuration can be edited only by trusted maintainers. Give the server a
Buildkite API token for the organization with `read_builds` and `write_builds`
scopes. Enter it in **Add integration**. For operator provisioning, mount the token on each replica and configure the binding in TOML.

```toml
[[pipelines]]
provider = "buildkite"
id = "01900000-0000-7000-8000-000000000010"
crab_repository = "01900000-0000-7000-8000-000000000001"
organization = "example"
pipeline = "crab-ci"
pipeline_id = "01900000-0000-7000-8000-000000000020"
branch = "main"
commit = "0123456789abcdef0123456789abcdef01234567"
token_file = "/run/secrets/crab-buildkite-token"
```

Crab passes the run variables as build environment and records the dispatch ID
in the build's `crab-dispatch` meta-data. It accepts only API builds of the
pinned pipeline, branch, and commit that carry it.

Builds waiting at an approval
step stay pending even when Buildkite reports a passed state. In the trusted
test step, replace `./test-in-isolation` with your runner for project tests.
It must keep the CI token and agent credentials outside the test environment.

```sh
set -eu
python3 crab_ci.py checkout crab-source
./test-in-isolation crab-source
python3 crab_ci.py confirm
```

[Buildkite Builds API](https://buildkite.com/docs/apis/rest-api/builds)

### GitHub Actions

Use a private GitHub.com repository as the control repository, and let only trusted
maintainers push to it. For manual setup, register a private GitHub App with the **Actions: Read
and write** repository permission and no webhook.

Install it only on the control repository. Enter its private key in **Add
integration**. For operator provisioning, mount the key on each replica and
configure the binding in TOML.

```toml
[[pipelines]]
provider = "github_actions"
id = "01900000-0000-7000-8000-000000000011"
crab_repository = "01900000-0000-7000-8000-000000000001"
app_id = 7
private_key_file = "/run/secrets/crab-github-app.pem"
installation = 42
repository = "example/crab-ci"
repository_id = 123
workflow = 456
branch = "main"
commit = "0123456789abcdef0123456789abcdef01234567"
```

The App's settings page shows its ID, and the installation's settings URL ends
with the installation ID. Find the repository and workflow IDs with:

```sh
gh api repos/example/crab-ci --jq .id
gh api repos/example/crab-ci/actions/workflows --jq '.workflows[] | [.id, .path] | @tsv'
```

Crab dispatches the workflow on `branch` with an installation token limited to
Actions in the control repository. It accepts only runs that the App
dispatched from the pinned `commit` with the dispatch ID in the run name.

GitHub runs a dispatched workflow from the branch tip, and only when the
workflow file exists on the default branch. Bind the default branch and keep it
at the pinned commit. To change the workflow, push the new commit, connect the
new pinned revision and update the required connection in branch rules.

Store `CRAB_ORIGIN` as an Actions variable and `CRAB_CI_TOKEN` as an Actions
secret of the control repository. Commit `crab_ci.py` and a workflow like the
following. Keep its `run-name` and declare exactly these inputs, because GitHub
rejects a dispatch with undeclared inputs.

Any step can read every secret its
job receives, so project code runs in a job without Crab secrets. Replace
`make test` with your tests. The example pins each action to a full commit SHA.
Anyone who can read the control repository can download the source artifact
until it expires after one day.

```yaml
name: Crab CI
run-name: Crab ${{ inputs.crab_dispatch }}
on:
  workflow_dispatch:
    inputs:
      crab_dispatch: {type: string, required: true}
      crab_run_url: {type: string, required: true}
      crab_head_sha: {type: string, required: true}
      crab_base_sha: {type: string}
      crab_review: {type: string}
permissions: {}
env:
  CRAB_ORIGIN: ${{ vars.CRAB_ORIGIN }}
  CRAB_RUN_URL: ${{ inputs.crab_run_url }}
  CRAB_HEAD_SHA: ${{ inputs.crab_head_sha }}
  CRAB_BASE_SHA: ${{ inputs.crab_base_sha }}
  CRAB_REVIEW: ${{ inputs.crab_review }}
jobs:
  checkout:
    runs-on: ubuntu-latest
    permissions: {contents: read}
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with: {path: control, persist-credentials: false}
      # The archive keeps Git metadata and file modes for the test job.
      - run: |
          python3 control/crab_ci.py checkout crab-source
          tar -cf crab-source.tar crab-source
        env:
          CRAB_CI_TOKEN: ${{ secrets.CRAB_CI_TOKEN }}
      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with: {name: crab-source, path: crab-source.tar, retention-days: 1}
  test:
    needs: checkout
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with: {name: crab-source}
      - run: tar -xf crab-source.tar
      - run: make test
        working-directory: crab-source
  confirm:
    needs: test
    runs-on: ubuntu-latest
    permissions: {contents: read}
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with: {path: control, persist-credentials: false}
      - run: python3 control/crab_ci.py confirm
        env:
          CRAB_CI_TOKEN: ${{ secrets.CRAB_CI_TOKEN }}
  review:
    if: inputs.crab_review == '1'
    continue-on-error: true
    runs-on: ubuntu-latest
    permissions: {contents: read}
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with: {path: control, persist-credentials: false}
      # Install the CodeRabbit CLI here.
      - run: python3 control/crab_ci.py review
        env:
          CRAB_CI_TOKEN: ${{ secrets.CRAB_CI_TOKEN }}
          CRAB_REVIEW_TOKEN: ${{ secrets.CRAB_REVIEW_TOKEN }}
          CODERABBIT_API_KEY: ${{ secrets.CODERABBIT_API_KEY }}
```

[GitHub workflow dispatch API](https://docs.github.com/en/rest/actions/workflows?apiVersion=2026-03-10#create-a-workflow-dispatch-event)
· [GitHub App installation authentication](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation)
· [GitHub workflow dispatch event](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#workflow_dispatch)

### Import advisory review reports

Select **Clippy** or **reviewdog** under **Advisory review** when configuring
a CI job in organization or repository settings. Set `CRAB_REVIEW_TOKEN` in
the trusted reporting step. Keep the report producer isolated from all Crab
tokens. When `CRAB_REVIEW` is empty, skip report generation.

1. Produce the report from the exact checked-out PR head in an isolated job.
   For Clippy, run `cargo clippy --message-format=json > report.json` from
   the repository root. Keep the full [Cargo JSON stream](https://doc.rust-lang.org/cargo/reference/external-tools.html#json-messages)
   including the successful `build-finished` event. For reviewdog, supply
   [RDJSON](https://github.com/reviewdog/reviewdog/blob/master/proto/rdf/reviewdog.proto)
   with a `diagnostics` array, repository-relative paths, messages and start
   lines. Use an empty array for a clean report.
2. Transfer only the report from this same job attempt to the trusted step.
   Use a fresh artifact path per dispatch. These formats do not authenticate
   the source SHA. Do not reuse reports across runs.
3. With the current run inputs, `CRAB_ORIGIN`, `CRAB_CI_TOKEN` and
   `CRAB_REVIEW_TOKEN`, run `python3 crab_ci.py review --report report.json`
   from the trusted control repository. Use a separate soft-fail step.
   Keep the usual test and confirmation steps for required CI.

The helper checks out the current comparison, reads up to 8 MiB, and posts at
most 30 annotations for changed files. Clippy uses primary warning and error
spans. RDJSON uses the first line of each diagnostic. Missing or incomplete
reports require attention. A completed review is neutral and cannot confirm
a build. Merge candidates skip review.

### Add an advisory CodeRabbit review

Select CodeRabbit under **Advisory review** to receive a separate reporting
token. Save it as `CRAB_REVIEW_TOKEN` and an Agentic API key as
`CODERABBIT_API_KEY` for a separate trusted review step that also has
`CRAB_CI_TOKEN`. Install a CodeRabbit CLI release with agent mode line ranges
(0.9.0 or later).

Set `CODERABBIT_REGION=eu` for an EU account. Run
`python3 crab_ci.py review` in the control repository, as the GitHub Actions
`review` job above does. The helper fetches the comparison, runs the CLI, and
posts a bounded summary and file annotations.

Set the review step to soft fail
so an unavailable review does not change the required pipeline result. The
review runs on PR heads, and candidate builds skip it. Enabling the review
sends the selected source changes to CodeRabbit.
[CodeRabbit headless CLI](https://docs.coderabbit.ai/cli/headless-cli-integration)

### External CI connectors

An external connector is an HTTP service you run alongside your CI platform.
It translates Crab's versioned dispatch and lookup requests into that
platform's jobs.

To connect an existing service, select **External CI** in
**Add integration** and enter its public HTTPS endpoint, job, revision and
Bearer token. Crab applies its public outbound destination policy when it
connects. Operators can also provision a trusted endpoint using TOML.

```toml
[[pipelines]]
provider = "external"
id = "01900000-0000-7000-8000-000000000030"
crab_repository = "01900000-0000-7000-8000-000000000002"
label = "Internal CI"
endpoint = "https://ci.example.com/crab"
job = "repository-checks"
revision = "ci-control-v4"
token_file = "/run/secrets/ci-connector-token"
```

The connector's Bearer token authenticates Crab Server to the connector. The
CI token you get from **Settings → Integrations** authenticates the trusted
job to Crab's checkout and confirmation endpoints. Store those tokens
separately. The endpoint requires HTTPS, with loopback HTTP available for
development. Crab declines redirects and accepts response bodies up to 2 MiB.

- `POST {endpoint}/v1/runs` starts the configured job. The JSON request
  contains `dispatch_id` (UUID), `job`, `revision`, and `inputs` (the four
  `CRAB_*` variables above, using uppercase keys). Verify the requested job and
  revision against an operator-approved definition before you start it. Use
  the dispatch UUID as the idempotency key.
- `GET {endpoint}/v1/runs/{dispatch_id}` returns the current run. Return `404`
  if the connector has no run for that dispatch. Persist the association so
  that lookups still work after a restart or a lost start reply. An ambiguous
  start causes Crab to look up the dispatch without starting another job. An
  explicit refusal uses a `4xx` response. Use `429` or `503` for temporary
  failures.

Both operations return a `2xx` JSON document with the same dispatch, job,
revision, and stable run ID. `run_id` is a string of 1–128 visible ASCII
characters and can be a UUID. `details_url` is optional. `status` is `queued`,
`in_progress`, or `completed`. Only `completed` takes a conclusion. Use
`success`, `failure`, `cancelled`, `timed_out`, `action_required`, `neutral`,
or `skipped`.

```json
{
  "dispatch_id": "01900000-0000-7000-8000-000000000031",
  "job": "repository-checks",
  "revision": "ci-control-v4",
  "run_id": "1940711b-7802-46e1-940d-130378ff6daa",
  "status": "completed",
  "conclusion": "success",
  "details_url": "https://ci.example.com/builds/1940711b-7802-46e1-940d-130378ff6daa"
}
```

The trusted job checks out the requested SHA, runs its tests, and confirms the
SHA before the connector reports success. Changing the endpoint, job, or
revision requires reconnecting the binding and updating its branch rules.

#### Add a provider

A provider in any language can serve the two HTTP routes above. For Python
3.9+, the [reference connector](../examples/ci/external_connector.py) also
handles Bearer authentication, routing and validation of the configured job
and revision. Install your provider module in the connector's Python
environment and start it on the CI host:

```sh
python3 crates/crab-server/examples/ci/external_connector.py \
  --provider-module company_ci.crab_provider \
  --job repository-checks --revision ci-control-v4 \
  --token-file /run/secrets/ci-connector-token
```

The operator selects the module at startup. Implement these two synchronous
functions in the module. The connector can call them concurrently.

| Function | Provider responsibility |
| --- | --- |
| `start(dispatch, job, revision, inputs)` | Start the approved revision using the four input strings. Atomically associate the dispatch UUID string with the provider run. Return its v1 response dictionary. Identical submissions return the same run. Reject conflicting submissions with `connector_http.ProviderError(409)`. |
| `find(dispatch)` | Look up the original dispatch and return its current v1 response dictionary, including the job and revision recorded at submission. Return `None` for an unknown dispatch. |

Keep the dispatch mapping in the scheduler or durable storage shared by the
connector replicas. After an ambiguous submission, Crab uses `find` to
recover the original run. Use `ProviderError(429)` for rate limiting and
`ProviderError(503)` for temporary unavailability. Unexpected exceptions
also return `503`. Keep provider API credentials in the connector environment.

The reference listener binds to `127.0.0.1`. Use a loopback binding for a
co-located server, or put an HTTPS reverse proxy in front of the listener.
Give each connection a recognizable label in repository settings.

#### Qualify the connector

The command provider included with the reference connector runs a single
operator-pinned command and keeps its runs in memory for local qualification.
With Python 3.9+ and Git installed, start it with your trusted job command:

```sh
python3 crates/crab-server/examples/ci/external_connector.py \
  --job repository-checks --revision ci-control-v4 \
  --token-file /run/secrets/ci-connector-token -- /path/to/trusted-ci-command
```

For this local setup use `endpoint = "http://127.0.0.1:8787"` in the binding.
The native qualification uses the built repository UI and Playwright Chromium. Install the UI dependencies, build the UI and install Chromium before running the test from the workspace root.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored only -E 'test(external_runner_tests_and_gates_the_exact_merge_candidate)'
```

The test launches the connector and starts Crab with an empty pipeline list. A browser signs in, connects the job in repository settings and reloads the page. The test then requires the new connection. The job fetches and tests the pull request head
and merge candidate. The test checks that Crab publishes the tested candidate.

### Require a pipeline result

To require CI, select the connection under **Required CI connections** in the
branch rule. For a dispatched job, a pass needs the expected pipeline, control revision,
dispatch ID, and confirmed SHA. A manual or differently scoped check with the
same name cannot stand in for it. The review result is advisory.

Crab polls active builds through the provider API. Crab does not rely on an idempotent
create: after a lost create reply it looks up the dispatch ID and never starts
a second build. If the build cannot be recovered, the check requires attention
and links its dispatch ID in the check details.

Use **Rerun check** from
**Recent runs** for a completed PR head that still matches its comparison.
Rotating the connection credentials revokes older checkout and reporting access
and starts fresh checks on the current targets. Disconnecting stops new runs
and leaves branch rules that require the connection blocked until they are
edited.

### Qualify a provider adapter

Keep dispatch, run lookup, and status translation in the adapter. The server
supplies the same run inputs and owns Git scope, confirmation, and branch
policy. Built-in adapters use positive, JSON-safe integer build IDs and
external connectors use opaque string IDs. Verify these cases before making
the connection required:

- One ready PR starts one build of the pinned control revision. The trusted
  step fetches the reported SHA and confirms after the tests pass.
- A build from the wrong control revision or dispatch cannot satisfy a check.
  A provider-reported pass without confirmation requires attention.
- A lost create reply either recovers a unique build by dispatch ID or
  requires attention. No second build starts automatically.
- A protected merge publishes the exact tested candidate. Repeat with a
  private fork if the repository accepts fork contributions.

The server integration tests cover the Crab side with real Git and provider
API doubles. Run the same flow against the actual provider before enabling it
for a protected branch.

## Require a Crab Actions workflow

This development profile supports up to 16 signed workflows on the
default branch of a repository. Enable [PR updates](#pull-request-openings) only when
every same-repository branch writer is trusted. Forks, other target
branches and manually prepared candidates cannot satisfy this requirement.
For a merge queue, also [enroll the queue plan](#test-a-merge-queue-candidate-with-crab-actions).

1. Run the workflow on a same-repository PR. Confirm that the merge
   and both parents are correct and that the run finished successfully.
2. In **Settings → Branches**, edit the default branch rule. Select
   **Require a Crab Actions workflow**, check the approved path and save.
   Repository branch rulesets provide the same control. Limit the pattern
   to the approved branch.
3. Wait for a fresh result. In the pull request's merge panel, follow
   **Tested merge** to see the exact run. A policy change or a new
   approval can trigger one test merge per open PR on the enrolled branch.

Administrators can read `pull_request_workflows` on
`GET /api/repos/{owner}/{name}/actions/workflows`. The `id`, `path` and
`reference` of each entry identify a registered workflow under an active
signed approval. Supply the UUIDs in `required_workflows` on the complete,
versioned branch protection or repository ruleset replacement. The
server combines requirements by UUID. Removing and restoring a workflow
at the same path assigns a new identity. Review the new definition and
replace the saved UUID before relying on its results.

The required report uses `provider: "crab_actions"` and `workflow_id`.
A selected attempt includes `actions_run_id` and `tested_sha` for the
private two-parent merge. `head_sha` still identifies the proposed head.
A waiting report explains when approval, a matching identity or a current
comparison is missing, or [why no run started](#find-out-why-no-run-started).
Only a completed successful run with confirmed
executor retirement can satisfy the rule. A changed target, head,
approval or workflow requirement invalidates prior evidence. A disabled
worker or a workflow that started no run can leave a requirement waiting
for a new eligible run. A run whose conditions skipped every job tested
nothing and blocks the merge. Give the workflow one job that always runs.

### Test a merge queue candidate with Crab Actions

The workflow must request checks on both events. For example, a workflow
with these triggers can use the same checkout and test steps for each.

```yaml
on:
  pull_request:
  merge_group:
    types: [checks_requested]
```

1. Preview both events for the default branch. Have the operator
   [sign both plan digests](../CELLAR.md#actions-executor-enrollment).
   Verify as a repository administrator that the workflow has `merge_group`
   set to true under `pull_request_workflows` in the workflow list.
2. Require the workflow on the target branch and enable the merge queue.
   Wait for the PR checks to pass, then enqueue the PR.
3. In **Actions**, open the **Merge queue** run. Check the exact candidate
   SHA and the commit it builds on. When the queue builds ahead, that
   commit can be another PR's candidate. The candidate API reports
   `required_checks` with its own `actions_run_id` and `tested_sha`.

The queue requests a run only after verifying the published candidate.
The checkout and `github.sha` use that commit. `github.ref` identifies
`refs/crab/merge-queue/{number}`. A different candidate, order, test
attempt or workflow policy requires fresh evidence. A missing queue
approval leaves the required candidate check waiting. A successful head
check alone cannot authorize publication.

When an administrator moves a PR to the front, Crab requests cancellation
of the previous order's native queue runs, including work pushed outside
the build window. An active job retains its executor slot until the
sandbox retires. The promoted PR needs a new successful check on its
replacement commit. Repeating the same priority request does not cancel
the new run.

## Evaluate required checks

Native Actions checks stay separate from both named contexts and CI
connections. Adding the workflow's display name as a required context
would allow a user-reported check with that name to satisfy the rule.

For each named Crab context, the latest commit status and latest Crab check run must
both pass when both exist. A single existing report can satisfy the rule. The
merge panel shows both reports, their source, reporter and outcome.

The panel identifies the exact PR head or merge candidate that must pass, including while
results are missing. On fork PRs the head link opens the fork's commit. A
required CI connection needs a completed successful result from that active
connection for the exact same head. Neutral, skipped, pending, disconnected,
and missing connection results block merge.

| Latest result | Required-check state |
| --- | --- |
| Status `pending`, or run `queued` or `in_progress` | Pending and blocks merge |
| Status `success` | Success |
| Named Crab check run conclusion `success`, `neutral`, or `skipped` | Success |
| Required native workflow with confirmed success on the current comparison | Success |
| Required provider connection conclusion `success` | Success |
| Missing, `failure`, `error`, or any other completed run conclusion | Unsuccessful and blocks merge |

Each `merge_requirements.checks` entry retains the required name's summary fields
and tested `head_sha`. When a name has both report types, the top-level fields
describe the strongest blocker and `additional_report` contains the other
report. A missing named result accepts a Crab commit status or check run.
Candidate requirements use the same report shape.

The server reads named statuses, check runs, native workflows and provider results for
the head and any tested candidate in one Repository Cell transaction. A new head
starts with missing checks. Publication refreshes required checks immediately
before attempting the ref edit. A recorded receipt proves a previous publication
even if policy or check results have since changed.

Update the repository Cell peers and bundled UI together for the check snapshot
read. Rules containing only named Crab contexts retain their existing storage
representation.
