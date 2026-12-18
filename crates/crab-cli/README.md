# Crab CLI

The `crab-cli` package builds `crab` and its Git remote helper, `git-remote-crab`.
Use `crab auth`, `crab repo` and `crab api` to access [Crab Server](../crab-server/README.md)
over HTTPS. Use `crab storage auth` for independent serverless Git remotes
that read and write object storage directly.

## Sign in to Crab Server

Run the following commands with your server host. Sign in to Crab in the
browser, enter the code from your own terminal, review the host and account,
then approve. The code expires after ten minutes.

```sh
crab auth login --hostname git.example.com --web
crab auth status --json
crab api user
```

Interactive login defaults to `--web`. Use `--headless` to print the URL and
code without launching a browser. The server issues a one-day personal
access token with `repo` and `read:org`. If approval is interrupted, check
Settings for an unused **Crab CLI** token and revoke it before retrying.

For automation, narrower scopes or servers without browser approval, create a
personal access token in Settings. Run
`crab auth login --hostname git.example.com --with-token` and type the token
at the hidden prompt or pipe it from a secret manager. Repeat login
with a replacement token to rotate it. Signing in as a different user keeps
the previous account encrypted and selects the new one. Switch back with
`crab auth switch --hostname git.example.com --user alice`. A switch checks
the saved identity online before changing the active API and Git login.
If you use several hosts, pass `--hostname HOST[:PORT]` to select one.
`crab auth logout` removes **all local accounts on that host**. Revoke tokens in Settings
to invalidate them everywhere. See the [authentication and API reference](https://crab.build/docs/cli/reference/crab-auth).

## Work with hosted repositories

After login, create a private repository in your personal namespace. Replace
`models` with `TEAM/models` to create it in an organization where you have
permission. Specify either `--private` or `--public` in automation.

```sh
crab auth setup-git
crab repo create models --private --description "Model experiments" --clone
crab repo list --limit 30 --json
cd models || exit
crab repo view
printf 'Model experiments\n' > README.md
git add README.md
git commit -m "Initialize repository"
git push -u origin HEAD
```

- `crab repo list [OWNER]` lists repositories owned by the selected account
  or organization. The default limit is 30. Filter by `--visibility public`
  or `--visibility private`, `--fork` or `--source`, and `--archived` or
  `--no-archived`. For example, `crab repo list team --source --no-archived`
  lists active repositories owned by the team, excluding forks.
  While `data.hasMore` is true, repeat the same query with `--after` and
  the opaque `data.next` value from `--json`. A bounded scan can return
  an empty page with a continuation.
- `crab repo view [HOST/]OWNER/NAME` shows the web and HTTPS clone URLs,
  visibility and default branch. Without a name it finds a unique HTTPS
  remote on a signed-in server. Direct `crab://` remotes are ignored.
- `crab repo clone [HOST/]OWNER/NAME [DIR]` supplies credentials for this
  clone only. Run `crab auth setup-git` once for subsequent stock Git
  operations. It installs a host-specific helper in your global Git config.
  Logout removes the helper if the entries still match.
- If creation succeeded but cloning failed, retry only `crab repo clone`.
  After a lost response the CLI checks the creation request ID with read-only
  requests for up to 30 seconds. If you requested a README, license or
  gitignore, recovery also verifies the exact initial commit. If the
  outcome is uncertain, inspect the repository with `crab repo view`
  before attempting another write.

## Clone, fetch and pull through the selected Git remote

After `crab auth login`, copy the HTTPS clone URL from Crab Server. Both
`https://HOST/OWNER/NAME.git` and `https://HOST/git/OWNER/NAME.git` use
the login for that host. Git and Git LFS receive a temporary credential
helper for the operation. You do not need `crab auth setup-git` or bucket
credentials for these commands.

```sh
crab clone https://git.example.com/git/team/models.git --branch main
cd models || exit
crab fetch
crab fetch upstream --dry-run
crab fetch --remote origin --include '*.bin'
crab pull
crab pull --remote upstream --branch main
```

With no explicit remote, fetch and pull follow the current branch's upstream, then
`origin`. The last example assumes a configured remote named `upstream`.
Push defaults and separate push URLs do not change the fetch destination.
On a signed-in HTTPS remote, plain `crab fetch` updates remote-tracking
refs and leaves HEAD and the checkout alone. With `--include` or
`--exclude`, it only fills the Git LFS cache for matching files at HEAD.
The hosted JSON result uses `server.fetch` and reports `operation` as
`refs` or `lfs`. Use `git fetch` for other HTTPS hosts.

Crab Server can [delegate large Git LFS transfers](../crab-server/docs/git.md#delegate-large-lfs-transfers-to-s3)
to HTTPS storage. The CLI follows the server's decision automatically.
Git negotiation, permission checks and ref updates stay on Crab Server.

For pull, use `--branch` to override the tracked branch. The JSON and JSONL results
report the selected remote, changed path count and native hydration count.

- For HTTPS, install Git LFS for large files. Use `crab clone --lazy` or
  `crab pull --no-hydrate` to leave newly checked-out LFS files as pointers
  for that operation. `--eager` requests LFS downloads during clone.
  These flags do not change future checkout settings.
- For `crab://`, the native filter setup, lazy checkout and automatic
  hydration policy apply. Pull hydrates changed pointers from the selected
  fetch remote even if `crab.toml` lists a different bucket. Use
  `--no-hydrate` to skip that step. Selective hydration and chunk-index
  sync are direct storage features.
- Use `crab repo clone team/models` for server shorthand. A relative path
  in `crab clone team/models` remains local. URLs without a matching
  Crab Server login use ordinary Git authentication. A rejected saved
  login stops the command without trying a different remote.

## Publish through the selected Git remote

`crab push` and `crab ship` use Git over HTTPS for a signed-in Crab Server
remote and the native storage pipeline for `crab://`. The CLI checks an
explicit target first, then `branch.<name>.pushRemote`, `remote.pushDefault`,
`branch.<name>.remote` and `origin`. With none of these, the direct storage
selector looks for a remote named `crab` or a single storage remote.

**Mixed checkouts** previously preferred a storage remote over an HTTPS
upstream. Choose the destination explicitly to publish to storage in such
a checkout. A rejected hosted push never retries against the bucket.

```sh
crab push origin main
crab push crab main
```

To publish the current committed branch of an existing Git worktree, run
this from its root. Omit `--push` to attach the remote without uploading.
The default remote name is `origin`. An existing name stops creation.

```sh
crab repo create team/models --private --source . --remote hosted --push
crab push hosted
```

An initial push failure can leave the server repository and remote in
place. Inspect both before retrying the push. Creation never replaces a
remote or imports uncommitted files.

For large hosted files, install Git LFS and set tracking before committing.
Run these commands in a hosted clone with a file named `model.bin`.

```sh
git lfs install
git lfs track "*.bin"
crab ship .gitattributes model.bin -m "Publish model"
```

On a supporting server, Crab negotiates Xet chunk transfers for eligible
LFS uploads. An edit can reuse matching chunks from the last uploaded
object. Git LFS still handles checkout. During a retry, Crab can reuse
verified batches while the server session is live. Local transfer receipts
in `.git/crab/xet` are scoped to the hosted repository and login.
A completed transfer does not confirm that the branch was updated.

Hosted ship uses Git's index and commits staged changes. Review the index
before shipping. A failed push leaves the local commit available for retry.
Use `crab push` after resolving the failure. Use `crab auth setup-git` for
ordinary Git outside the CLI. Direct Crab/Xet pointers depend on their own
store. Copying a pointer alone cannot migrate a dataset to Crab Server.

## Browse hosted files

Use a hosted checkout or pass `-R [HOST/]OWNER/NAME`. A directory page
identifies the exact commit Crab Server read. Reuse it for later pages and
file downloads so a branch update cannot change the result.

```sh
crab repo read-dir -R team/tools --ref main --json > tree.json
commit=$(jq -r .data.commit tree.json)
crab repo read-dir src -R team/tools --ref "$commit"
crab repo read-file src/lib.rs -R team/tools --ref "$commit" > lib.rs
```

Omit the path to list the root. For names that cannot be represented as
UTF-8, pass the entry's `path_hex` to `--path-hex` instead of a path.
`read-file` streams raw bytes to stdout, up to the server's 256 MiB limit.
It rejects `--json`. Check the exit code before using a redirected file.
An interrupted download can leave a partial file.

## Search and check personal work

Use `crab status` to see issues assigned to you, incoming review requests
and your open pull requests across repositories you can access. Use
`--relation` for one feed. Use `crab storage status` for local hydration.

```sh
crab status
crab status --relation authored --kind issue --state all --json
crab status --relation review-requested
crab search repos atlas
crab search issues --workspace --owner team "setup"
crab search prs --workspace "guide"
crab search code "parse_config" --kind symbol
crab search code -R team/tools --directory src --ref main "timeout"
```

Issue and PR searches use the selected or inferred repository unless
you request `--workspace`. Code search defaults to the workspace and
accepts `-R` for a single repository. Each file match carries its repository,
commit and path. Use those values with `repo read-file` to inspect it.

These discovery commands return one server page. Use `--json` and repeat
the same filters with `--cursor` set to `data.next` while `data.hasMore`
is true. For the status overview, take the cursor from a section and
select that relation for the next page. Restart from the first page if
the server rejects a changed cursor. Directory pages allow 200 entries,
catalog and work pages 50, and repository code search 40. Workspace code
search examines up to four repositories per page and returns up to 20
files. A page may have no matches and still have a continuation.

The server can scan a pinned revision when its code index is unavailable.
Workspace code results include counts of indexed, scanning and limited
repositories. Check `skipped` for files the server could not search.
An HTTP 202 indicates indexing is pending. Retry the read later.

## Administer hosted repositories

Choose initial files from the server's template catalog. A license preview
uses “Contributors” as an example. Creation substitutes the actual owner.

```sh
crab repo gitignore list
crab repo gitignore view Rust
crab repo license list
crab repo license view MIT
crab repo create team/demo --private --add-readme --gitignore Rust --license MIT
crab repo edit team/demo --description "Storage experiments"
crab repo edit team/demo --add-topic rust,storage
crab repo edit team/demo --homepage https://example.com --template
crab repo rename experiments -R team/demo --yes
crab repo archive team/experiments --yes
crab repo unarchive team/experiments --yes
```

Each edit changes one independently versioned group. Combine homepage and
template flags or add and remove topics in one call. Use `--template=false`
to clear the template flag. Edits, renames and archive changes read the
current version before writing. Pass `--expected-version N` to require a
particular version. Rename preserves the repository UUID. Update existing
Git remotes to the new clone URL.

```sh
crab repo fork team/experiments --preview
crab repo fork team/experiments --default-branch-only
crab repo sync alice/experiments --branch main --preview
crab repo sync alice/experiments --branch main
```

Fork into your account by default or use `--org TEAM` and `--fork-name NAME`.
The server checks the upstream default branch and commit when it captures
the fork. Check the server's import history if the job is still pending
after five minutes. Sync updates the hosted fork. It never force-pushes or
changes your checkout. Pull locally after a successful sync.

### Delete an organization repository

Use `auth login --with-token` with a Settings token scoped for `repo` and
`delete_repo`. Browser login omits deletion rights. An explicit repository
name and the current organization's deletion permission are required.

```sh
crab repo delete team/experiments --preview
crab repo delete team/experiments --confirm "$CONFIRMATION"
```

The first command prints eligibility, private forks to remove, public forks
to detach and the exact confirmation for the second command. With `--json`,
read `data.confirmation`. Without `--confirm`, deletion always stops after
preview. Review the impact before explicitly adding `--include-private-forks`.
A rename, name reuse or even an unrelated catalog change can invalidate
the confirmation. Preview again and review the new result. Restore through
**Deleted repositories** in the organization settings.

## Collaborate on Crab Server

Use a token with `repo` for private repositories and `read:org` for
`crab org list`. The following commands run inside a hosted clone with
an initial commit on `main`. Outside a clone, supply `-R [HOST/]OWNER/NAME`
to select a repository.

```sh
crab label create triage --color 0052cc
crab issue create --title "Add a guide" --body "Document setup" --label triage
crab issue list --label triage
crab search issues "guide"
git switch -c guide
printf 'Install Crab.\n' > GUIDE.md
git add GUIDE.md
git commit -m "Add guide"
git push -u origin guide
crab pr create --base main --head guide --title "Add guide" --draft
crab pr ready
```

From a teammate's clean checkout, substitute the PR number for `1`. Checkout
fetches the source branch and detaches at its verified commit. Keep the
inspected commit ID for review and merge. A newer push invalidates it.

```sh
crab pr checkout 1
head_oid=$(git rev-parse HEAD)
crab pr diff 1
crab pr checks 1 --watch
crab pr review 1 --approve --match-head-commit "$head_oid" --body "Verified setup"
crab pr merge 1 --merge --match-head-commit "$head_oid" --delete-branch
```

To propose a change from an existing fork, push the branch there, then use
`crab pr create -R team/tools -B main -H alice/fork:guide -t "Add guide"`.
You need upstream membership and write access to the fork. A reviewer in
the upstream checkout can use `crab pr checkout 1` without a fork remote.
With several remotes, select the upstream explicitly with `-R team/tools`.

Checks need a configured publisher and a server that confirms complete
check rollups. The watcher stops after five minutes.
Missing, incomplete or unsuccessful checks return a nonzero exit code.
A direct merge submits the reviewed head and a unique request ID. If the
response is lost, the CLI checks the receipt on that PR for up to 30 seconds.
It never automatically resubmits the merge. For an unknown outcome, compare
the reported request ID with `data.crabMergeRequestId` in
`crab pr view NUMBER --json` and verify the merged state and commit before
taking further action. Only the submitting writer can read the receipt.

Branch cleanup is optional and requires a same-repository PR and server
support. If the merge succeeds but cleanup fails, inspect the returned
merge ID. Rerunning the command with the original head on a merged PR
attempts only cleanup. Handle stacked branches in the web application.

Use `--json` for versioned output, except for `pr diff`, which writes
unified diff bytes. Organization, issue, PR and label lists and repository-scoped
issue and PR searches support `--limit` and `--after`. Read `data.items` and
resume with `data.next` while `data.hasMore` is true. Label cloning refuses collisions unless
you specify `--force`. It reads at most 100 source labels and 1,000
destination labels before writing.

### Manage issue discussions

Use a hosted checkout or add `-R OWNER/REPO`. For issue 12, create a linked
branch on the server, check its link and fetch it locally.

```sh
crab issue develop 12 --name guide --base main
crab issue develop 12 --list
git fetch origin
git switch --track origin/guide
crab issue pin 12
crab issue unpin 12
crab issue lock 12 --reason off-topic --duration day
crab issue unlock 12
```

Pin changes preserve the other issues in their current order. Both
`issue lock` and `pr lock` support `hour`, `day` and `week`. Omit
`--duration` for an indefinite lock. Use `pr unlock` to reopen replies.

Preview a move with `crab issue transfer 12 team/docs`. The destination
must be eligible and belong to the same owner. Repeat with `--yes` to
request the move. Acceptance starts a server job. Run
`crab issue transfer 12` in the original repository to check progress
and find the new issue number.

### Update and review pull requests

Change one base or reviewer request per edit. Use an account handle or
`team:NAME`. The JSON reviewer list includes candidate IDs and assigned
request IDs. Use a request ID to cancel after an account loses access.

```sh
crab pr edit 7 --base main
crab pr edit 7 --add-reviewer bob
crab pr reviewers 7 --json
crab pr edit 7 --remove-reviewer bob
crab pr update-branch 7 --preview
crab pr update-branch 7 --match-head-commit "$head_oid"
```

An update merges the base into the head branch. Add `--rebase` to replay
commits, or use `--upstream` from a fork for its upstream PR. Fetch the
updated branch before continuing locally.

After checkout, inspect the diff at the current head. Omit `--pending`
to publish a comment immediately. Use `--side old` for removed lines and
`--start-line` for a range on the same side.

```sh
crab pr checkout 7
head_oid=$(git rev-parse HEAD)
crab pr diff 7
crab pr inline 7 --path GUIDE.md --line 2 --match-head-commit "$head_oid" \
  --pending -b "Please show the install command."
crab pr pending-review 7
crab pr pending-review 7 --submit comment --version "$draft_version" \
  --match-head-commit "$head_oid" -b "One setup question"
```

Set `draft_version` to the UUID you inspected in `pending-review`. Only
the author sees pending comments. Each edit advances the draft version.
Use that version with `--remove COMMENT_ID`, `--discard` or `--submit`
(`comment`, `approve` or `request-changes`). To revise one comment,
repeat `pr inline --pending` with `--replace COMMENT_ID --version UUID`.
If the comparison changes, inspect the new diff before drafting again.

### Schedule a merge

```sh
crab pr merge 7 --auto --merge --match-head-commit "$head_oid"
crab pr auto-merge 7
crab pr merge 7 --disable-auto
```

Add `--queue` where required and choose the repository's queue method.
Add `--when-ready` to wait for eligibility before entering the queue.
`--match-head-commit` checks the head **when scheduling**. The server
can track later pushes and rechecks permissions and policy before merging.
The request persists after logout. Inspect or cancel it explicitly.
If the worker is busy, cancellation retries HTTP 429 up to four times for
the same request ID. A replacement request needs a separate cancellation.
Automatic branch deletion is available only with an immediate merge.

## Plan work with projects

Use a login with `repo` scope and select the signed-in Git remote or
`-R [HOST/]OWNER/NAME`. Project, item and custom field IDs are UUIDs. The
`project` in a write receipt identifies the board. The receipt's `version`
is the board version. Read the individual item's version before editing it.

```sh
crab project template-list
crab project create --title "Release planning" --template board --json
crab project list
crab project view "$PROJECT"
crab project edit "$PROJECT" --version "$VERSION" --description "Next milestone"
crab project field-list "$PROJECT"
crab project field-create "$PROJECT" --version "$VERSION" --name Risk \
  --data-type single-select --single-select-options Low,High
crab project item-create "$PROJECT" --title "Publish release notes"
crab project item-add "$PROJECT" --issue 42
crab project item-list "$PROJECT" --json
crab project item-edit "$PROJECT" --id "$ITEM" --version "$ITEM_VERSION" \
  --status "In progress" --field-id "$FIELD" --value High
```

Refresh `VERSION` from `project view` before each definition change.
Use `item-list PROJECT --id ITEM` for the current row. A stale edit fails
without replacing someone else's work. Inspect the board before retrying
an interrupted write. `item-add` accepts either `--issue NUMBER` or
`--pr NUMBER`. Edit linked titles and descriptions at their source.
`item-delete PROJECT --id ITEM --version ITEM_VERSION` removes the placement
and keeps the source. Use `--clear` instead of `--value` to clear a field.
Custom field types are `text`, `date`, `number` and `single-select`.

| Project command | Effect and scope |
| --- | --- |
| `close PROJECT --version N [--undo]` | Archive or reopen. Use `list --closed` to see archived boards. |
| `field-delete PROJECT --id FIELD --version N` | Remove a custom field subject to native constraints. Repository boards must have no items. |
| `copy PROJECT --title NAME --version N` | Copy a repository definition without the items. |
| `mark-template PROJECT --version N [--undo]` | Add or remove a reusable repository template. Use `list --templates` and `copy` to reuse it. |
| `link PROJECT --repository UUID --version N`, `unlink` | Manage repository links on an organization board. Remove placements before unlinking. |

For shared projects, supply `--org ORGANIZATION_UUID` instead of `-R`.
The organization Projects URL contains the UUID. The token also needs
`read:org`. Obtain the repository UUID from `project list -R OWNER/NAME --json`
under `data.repository_id`. Include `--repository UUID` when attaching an
issue or pull request to a shared project. Each reader needs separate
access to linked work. A restricted row cannot be edited as a draft.

Lists return one server page. Continue with `--cursor NEXT` and the same
filters. For organization projects and either scope's item list, pass
`--revision REVISION` from the same response. Restart if the collection changes.

## Inspect rulesets

```sh
crab ruleset list -R team/models
crab ruleset view "$RULE" --inherited
crab ruleset check main
crab ruleset check v1.0 --tag --json
```

Use `--inherited` for an organization rule, even if a repository rule has
the same UUID. `check` accepts a short branch name, a tag with `--tag`, or
a full branch or tag ref. The server returns active matches, each rule's
direct-update restriction for this account, and a classic protection indicator.
A successful check means the policy was read. Git still evaluates the actual
change, including force pushes, commit ancestry and current permissions.

## Publish a Git release

Use `crab release` with a Crab Server login and a token with the `repo`
scope. Run inside a hosted checkout or add `-R OWNER/NAME`. Dataset manifests
stay under `crab data release`.

```sh
crab release list --limit 10 --json
crab release create v1.0 --target main --draft --title "First release" --notes "Initial build"
crab release view v1.0 --json
crab release upload v1.0 dist/build.zip --version 1 --request-id "$(uuidgen)"
crab release edit v1.0 --version 2 --publish
crab release download v1.0 build.zip --dir downloads
```

The example assumes an existing `downloads` directory and no intervening
changes. Read `data.version` from the last response before each change.
`list` returns one page. Pass `--cursor` with `data.next` and keep the same
`--query` filter. Use `view 42 --number` to select release number 42.
Without `--number`, even a numeric argument selects a tag.

Creation resolves the default branch or `--target` (branch, tag or full
commit ID) once. Only writers see drafts. Publishing creates the tag at the
recorded commit or checks that the existing tag resolves to it. Edit notes
with `--notes`, change the title with `--title` or clear the prerelease flag
with `--prerelease=false`.

For recoverable automation, save a UUID before `create` or `upload` and
pass it as `--request-id`. Pin the full commit for create retries. After
an interruption, inspect `release view TAG --json`. Retry the same upload
with the original request ID, version, filename, content type and bytes.
To abandon a pending reservation, use `release delete-asset TAG --pending UUID
--version N --yes`.

Uploads accept one regular file up to 512 MiB. Use `--name` and
`--content-type` to override the basename and `application/octet-stream`.
Downloads take an exact asset name. The CLI verifies size and SHA-256 before
publishing the file and refuses overwrites. Supply `--sha256 HEX` to require
an independently obtained checksum.

```sh
crab release delete-asset v1.0 build.zip --version 3 --yes
crab release delete v1.0 --version 4 --yes
```

Deleting a release keeps its Git tag.

## Upgrade serverless commands

The command paths from `v1.2.4` and `v2.0.0-alpha.1` have changed. Update scripts and shell completions together with the binary. Existing `crab://bucket/prefix` remotes, Git filters and data formats stay in place.

| Previous command | Current command |
| --- | --- |
| `crab status` | `crab storage status` |
| `crab cache …` | `crab storage cache …` |
| `crab login --provider NAME`, `crab logout` | `crab storage auth login --provider NAME`, `crab storage auth logout` |
| `crab auth status`, `crab auth refresh` | `crab storage auth status`, `crab storage auth refresh` |
| `crab run …`, `crab release …` | `crab data run …`, `crab data release …` |
| `crab workflow …` | `crab data workflow …` |
| `crab status --workflow` | `crab data workflow status` |

Use `--recursive` for recursive workflow status. `crab data status` still inspects data sources. Reinstall the supplied Git aliases with `crab install --global --aliases` to update `git crab-status`. Custom aliases are preserved.

The former service login and administration commands have been removed. The CLI rejects `crab.build` and authorities bound to saved service profiles as direct storage destinations. Use `crab repo clone OWNER/NAME` or `crab clone` with the Crab Server HTTPS URL for hosted repositories.

## Install the CLI

Install the latest release on macOS or Linux with Homebrew:

```bash
brew install crabbuild/tap/crab
```

You can also use the checksum-verifying installer on macOS or Linux:

```bash
curl -fsSL https://crab.build/install.sh | bash
```

On Windows, run the PowerShell installer:

```powershell
irm https://crab.build/install.ps1 | iex
```

Verify that Crab and its Git remote helper are available:

```bash
crab version
crab --help
```

The release includes `crab`, `git-remote-crab`, and the available mount helpers. The shell installer supports `CRAB_VERSION` for release pinning and `CRAB_INSTALL_DIR` for a custom destination. See the [installation guide](https://crab.build/docs/cli/getting-started/installation) for platform details.

If you work with several Crab repositories, register the Git drivers once with `crab install --global`. `crab configure` and `crab clone` configure the current repository automatically.

## Create and ship a repository

Start with a directory, a cloud bucket, and credentials that can write to it:

```bash
mkdir my-project
cd my-project

crab configure s3://my-bucket/my-project
crab ship . -m "Initial commit"
```

`crab configure` selects the storage provider, discovers credentials, initializes Git, installs the filter driver, and detects large files. `crab ship` stages, commits, and pushes in one command.

Use the same flow with Google Cloud Storage or Azure Blob Storage:

```bash
crab configure gs://my-bucket/my-project
crab configure azure://my-container/my-project
```

Pass explicit tracking rules when you do not want automatic detection:

```bash
crab configure s3://my-bucket/my-project --no-auto-track
crab track '*.safetensors'
crab track 'datasets/**'
crab ship . -m "Track model and dataset files"
```

For separate Git steps, use Crab for large-file staging, then push through Crab's concurrent pipeline:

```bash
crab add .
git commit -m "Add project data"
crab push
```

A normal `git push` also works because Git invokes `git-remote-crab` for a `crab://` remote.

Preview a large operation with `crab ship . --dry-run -m "Preview"`.

## Why use the CLI

- **Own your storage:** Keep repository data in a bucket governed by your organization
- **Keep Git:** Clone, branch, commit, merge, push, fetch, and review with familiar commands
- **Upload changed chunks:** Content-defined chunking and content-addressed deduplication reuse content across file versions
- **Download on demand:** Lazy clones keep pointer files until you hydrate the files your workspace needs
- **Recover disk space:** Dehydrate clean files back to pointers without deleting their remote content
- **Automate with stable output:** Long-running commands support JSON, JSON Lines (JSONL), error codes, progress events, and cancellation

## How the CLI works

Crab integrates with Git at two boundaries:

1. The filter driver converts files selected by `.gitattributes` into small pointer blobs and stages their content locally.
2. The `git-remote-crab` helper transfers Git objects, refs, and Crab-managed content for `crab://` remotes.

```text
working tree ── clean/smudge filter ── pointer blobs ── Git history
                       │
                       └── deduplicated chunks ── object storage
```

When you push, Crab uploads immutable chunks and reconstruction metadata before it publishes mutable ref state. When you hydrate, Crab verifies the chunks and reconstructs the original bytes.

## Supported storage backends

Crab accepts provider-prefixed URLs during setup, then records a canonical `crab://` Git remote:

| Backend | Configure with | Common credential sources |
| --- | --- | --- |
| Amazon S3 | `crab configure s3://bucket/repository` | AWS shared profiles/SSO, web identity, ECS or EC2 role, access-key environment variables |
| S3-compatible storage | `crab configure crab://bucket/repository --provider s3` | Access-key environment variables and `AWS_ENDPOINT_URL` |
| Google Cloud Storage | `crab configure gs://bucket/repository` | Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS` |
| Azure Blob Storage | `crab configure azure://container/repository` | Workload or managed identity, connection string, account key, Shared Access Signature (SAS) credentials |

Never commit cloud credentials or place secret values in `crab.toml`. Read the [authentication guide](https://crab.build/docs/cli/authentication/configuration) for provider-specific setup.

## Build from source

Clone the workspace and use its supported installer:

```bash
git clone https://github.com/crabbuild/crab.git
cd crab/crab
make install
```

This builds the CLI, Git remote helper, and platform mount helpers. Filesystem in Userspace (FUSE) and Network File System (NFS) builds may require operating-system development packages.

## Clone and hydrate

### Lazy clone

By default, Crab clones Git history and checks out pointer files without
downloading every large payload:

~~~bash
crab clone crab://my-bucket/my-project
cd my-project

# Inspect pointer/hydration state.
crab storage status

# Materialize only what this workspace needs.
crab hydrate '*.safetensors'
crab hydrate 'datasets/validation/**'
~~~

Hydrate everything when the job needs a complete working tree:

~~~bash
crab hydrate --all
~~~

Hydration can also use a newline-delimited manifest, a manifest stored in a
Git ref, or a named profile in `crab.toml`:

~~~bash
crab hydrate --manifest .crab/manifests/ci.txt
git ls-files '*.rs' | crab hydrate --manifest -
crab hydrate --profile=ci
~~~

### Reclaim disk space

`crab dehydrate` replaces clean, verified full files with their pointer
blobs. It never replaces a dirty file with a stale pointer:

~~~bash
crab dehydrate '*.safetensors'
crab dehydrate --all

# Explicitly include protected profile files when reclaiming all space.
crab dehydrate --all --ignore-profiles
~~~

On direct storage, use `crab fetch` to pre-warm the local cache without changing the working
tree:

~~~bash
crab fetch --include '*.safetensors'
crab storage cache stats
crab storage cache clean
~~~

Lazy checkout is a Crab pointer-materialization feature, not Git partial
clone. The wrapper does not request `--filter=blob:none`; ordinary Git may use
the proof-gated protocol-v2 profile described in Current limitations.

## Daily workflow

| Task | Command |
| --- | --- |
| Check hydration and tracking state | `crab storage status` |
| Explain one file's state | `crab why path/to/file` |
| List tracked files and hashes | `crab ls-files` |
| Add files through the parallel Crab path | `crab add <patterns>` |
| Commit and push in one step | `crab ship -m "message"` |
| Push an existing commit | `crab push` |
| Pull from the fetch remote and apply its checkout policy | `crab pull` |
| Fetch hosted refs or prewarm direct storage | `crab fetch` |
| Cache selected content at HEAD without checkout changes | `crab fetch --include '*.bin'` |
| Materialize content | `crab hydrate <patterns>` |
| Free local disk | `crab dehydrate --all` |
| Compare files at two Git refs | `crab diff REF1 REF2` |
| Acquire advisory file locks | `crab lock path/to/file` |
| Diagnose local setup | `crab doctor` |

Crab also supports standard Git remotes alongside a Crab remote. For a
GitHub/GitLab code-review workflow, use [mirror mode](../../crab/docs/guides/mirror-mode.md)
so code and pointer blobs go to the normal Git remote while large-file content
is uploaded to Crab storage first.

## Migrating an existing repository

There are two migration strategies:

### Adopt the current working tree

`crab adopt` converts selected files in the current tree into pointers and
stages their original content. This is the safer default because it does not
rewrite existing commits:

~~~bash
crab init --storage-provider s3 crab://my-bucket/my-project
crab adopt --dry-run
crab adopt --pattern '*.bin' --pattern '*.safetensors'
git diff --cached
crab ship -m "Adopt large files into Crab"
~~~

### Rewrite history

`crab migrate import` can convert large files in history, while
`crab migrate export` can convert pointers back to full blobs. History
rewriting changes every affected commit and requires coordination, a backup,
and a force push. Use `--dry-run` first and read
[the migration guide](../../crab/docs/guides/migrate.md) before proceeding.

## Project configuration

`crab.toml` is the repository-committed project configuration. It tells
collaborators which Crab remote and storage provider to use and can declare
tracking and hydration policy:

~~~toml
[remote]
url = "crab://my-bucket/my-project"

[auth]
storage_provider = "s3"

[track]
patterns = ["*.safetensors", "*.bin", "datasets/**"]

[hydrate]
default = "lazy"
auto_patterns = ["README*", "*.toml", "src/**/*.rs"]
~~~

The local `.crab/local.toml` stores machine-specific settings such as an AWS
profile selector, cache paths, and operational tuning. It should not be
committed. Staging, caches, journals, and locks live elsewhere under `.crab/`;
staging may contain unpublished data and is not a disposable cache.

Useful configuration commands:

~~~bash
crab config get auth.storage_provider
crab config set auth.storage_provider gcs
crab config set auth.aws_profile ml-team
crab config set checkout.lazy true
crab config set hydrate.include '*.safetensors'
~~~

For teams that want named hydration sets, add them to `crab.toml`:

~~~toml
version = 1

[prefetch.profiles.always]
paths = ["README.md", "*.toml", "src/**/*.rs"]

[prefetch.profiles.ci]
paths = ["tests/fixtures/**", "scripts/**"]
~~~

See [Project Configuration](../../crab/docs/guides/project-config.md) for the full
schema and precedence rules.

## Advanced capabilities

The core Git/file workflow is the recommended starting point. The same CLI
also includes:

- **Selective download:** `crab download` (also available as `crab get`)
  retrieves selected paths without cloning a full working tree.
- **Object-store maintenance:** `crab gc`, `crab fsck`, `crab compact`,
  `crab repack`, `crab prune`, `crab optimize`, `crab tier`, and
  `crab metadb` inspect and maintain remote data, indexes, caches, and
  lifecycle policies. Use destructive maintenance commands only with an
  explicitly scoped repository and a reviewed dry run where available.
- **Workflow execution:** `crab data run`, `crab repro`, `crab stage`,
  `crab exp`, `crab queue`, `crab params`, `crab metrics`, and
  `crab plots` provide content-addressed stages, experiments, metrics,
  parameters, plots, and queues. Fresh configurations enable the workflow
  layer; set `[workflow] enabled = false` for an explicit opt-out.
- **Git LFS interoperability:** `crab lfs` provides compatibility and
  conversion commands for repositories that already use Git LFS.
- **Virtual filesystems:** `crab mount` and `crab unmount` expose a
  repository through on-demand reads, using the available NFS or FUSE backend.
  Mount support is platform-dependent and requires its operating-system
  prerequisites.
- **Recovery and release metadata:** `crab recover`, `crab data release`, and
  `crab audit` support verified repair plans, dataset release manifests, and
  local audit records.

Detailed command documentation is available in the
[CLI reference](https://crab.build/docs/cli/reference) and in
`crab/docs/guides/`.

## Automation and structured output

Human-readable output is the default. Automation can opt into:

~~~bash
crab storage status --json
crab hydrate --jsonl
crab push --json
crab doctor --json
~~~

`--json` emits one result envelope. `--jsonl` emits newline-delimited
progress events followed by a terminal result event. Successful envelopes
contain `schema`, `version`, `timestamp`, and `data`; failures contain
an `error` object with a stable `CRAB-E####` code, category, retryability,
and source chain.

Useful diagnostics for CI and bug reports:

~~~bash
crab env --json
crab doctor --json
crab errors
crab logs list
~~~

Do not include credential values or token-cache contents in bug reports.

## Reliability and storage safety

Crab's storage pipeline is designed around a few important boundaries:

- **Content verification:** file and chunk identities are hash-checked during
  staging, upload, cache reads, and reconstruction.
- **Immutable before mutable:** xorbs, shards, indexes, and Git packs are
  prepared before the manifest/ref commit is attempted.
- **Compare-and-swap refs:** concurrent writers are serialized through
  conditional updates rather than last-writer-wins mutation.
- **Local staging lifecycle:** staged chunks bridge `git add` and push;
  successful pushes retire staging entries and warm the local xorb cache.
- **Explicit maintenance:** `fsck`, `doctor`, `stat`, `du`, and
  `crab errors <code>` expose health and failure information instead of
  hiding it behind generic messages.

Garbage collection and cleanup can remove unreferenced remote data. Always
verify the repository scope and retention window before running them, especially
when a bucket contains more than one logical repository.

## Current limitations

The following behaviors are intentional and should be considered when
designing integrations:

- The current development-line helper implements proof-gated Git wire
  protocol v2 fetch, including `blob:none` partial clone, when the remote has
  current locator and visibility coverage. RustFS qualification is green;
  provider and released-artifact qualification remain before this becomes a
  released support claim. Git owns promisor configuration and pack sidecars;
  missing proof fails closed rather than silently fetching a full filtered
  clone.
- Stateful `connect` and receive-pack takeover are unsupported. The helper's
  terminal `stateless-connect git-upload-pack` profile is the local fetch path.
- Depth-based shallow operations are supported, but date-based and
  ref-exclusion shallow selectors are rejected explicitly.
- The `crab clone` wrapper's lazy checkout fetches Git history and packs; it
  only defers Crab-managed file payloads. Direct Git `--filter=blob:none` is
  the separate Git partial-clone path.
- FUSE and NFS mounting depend on the target operating system and build
  features. The regular CLI and direct object-storage workflow do not require a
  mount.
- Advanced replication, cache-service, and lifecycle commands
  require additional service or cloud infrastructure beyond a direct bucket.

The [Git integration architecture guide](../../crab/docs/architecture/git-integration.md)
contains the detailed capability matrix and evidence boundaries.

## Development

### Prerequisites

- Rust stable with Rust 2024 edition support
- Git
- Python 3 for repository checks and selected integration scripts
- Docker and a local S3-compatible service for the RustFS end-to-end workflow
- Platform mount dependencies only when working on FUSE/NFS support

### Build and verify

From the repository root, run `cargo check -p crab-cli --locked` for the CLI.
For the HTTP server, follow the [server build instructions](../crab-server/README.md#from-source)
to build the embedded UI first. The CLI Makefile remains in `crab/`.

~~~bash
cd crab

# Fast compile check
make check

# CLI test suite
make test

# Strict linting
make clippy

# Format the CLI package
make fmt
~~~

For a local release-style binary and Git helper:

~~~bash
cd crab
make install
crab version
command -v git-remote-crab
~~~

Use a separate `CARGO_TARGET_DIR` when building multiple checkouts or when
working on a disk-constrained machine. Do not commit generated build artifacts,
local credentials, cache contents, staging databases, or cloud test output.
Maintainers should follow [RELEASING.md](../../RELEASING.md) for versioning, tagging,
and GitHub release verification.

### Local end-to-end testing

The repository includes a RustFS-based local object-storage workflow that
exercises initialization, pointer conversion, push, fetch, hydration, and
conditional manifest/ref updates:

[Local RustFS development guide](../../crab/docs/guides/local-dev-rustfs.md)

The test suite also contains in-memory and no-cloud integration coverage for
the shared crates. Provider-specific credentials and live tests should be run
only in an isolated test bucket or environment.

### Documentation

When changing a user-visible command, configuration key, serialized format,
storage layout, or error contract, update the matching guide and architecture
note. The local documentation indexes are:

- [Guides](../../crab/docs/guides/README.md)
- [Architecture](../../crab/docs/architecture/README.md)
- [Design notes](../../crab/docs/design/overview.md)
- [Published CLI docs](https://crab.build/docs/cli)

## Troubleshooting

Start with the environment and health checks:

~~~bash
crab env
crab doctor
crab storage status
~~~

Common problems:

- **No credentials found:** configure the provider's standard credential chain
  and rerun `crab doctor`.
- **Git invokes the wrong helper:** confirm the Crab installation directory is
  on `PATH`, then run `crab install --global` and check
  `git config --global filter.crab.process`.
- **Files remain pointers:** run `crab storage status`, confirm the file pattern is
  in `.gitattributes`, and use `crab hydrate <pattern>`.
- **Push reports a conflict:** fetch or pull the remote branch, inspect
  `crab push --json`, and resolve the Git ref update before retrying.
- **Local cache is too large:** inspect `crab storage cache stats`, then use
  `crab prune` for selective eviction or `crab storage cache clean` to clear the
  complete local cache.
- **Storage corruption is suspected:** stop destructive maintenance, preserve
  logs, run `crab fsck`, and collect `crab env --json` without secrets.

For detailed command-specific troubleshooting, see
[the guide index](../../crab/docs/guides/README.md) or the
[online CLI documentation](https://crab.build/docs/cli).
