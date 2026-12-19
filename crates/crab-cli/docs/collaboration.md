# Issues, reviews and releases

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Collaborate on Crab Server

Use a disposable hosted repository for this exercise. It creates an issue
and a branch, then asks a teammate to review and merge the change.

```text
Author    issue → branch → draft PR → ready
                                        │
Reviewer  checkout ←────────────────────┘
             └─ diff → checks → review → merge
```

### Author the change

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

### Review the exact commit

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
You need upstream membership and write access to the fork.

A reviewer in
the upstream checkout can use `crab pr checkout 1` without a fork remote.
With several remotes, select the upstream explicitly with `-R team/tools`.

Checks need a configured publisher and a server that confirms complete
check rollups. The watcher stops after five minutes.
Missing, incomplete or unsuccessful checks return a nonzero exit code.

### Resolve a lost merge reply

A direct merge includes the reviewed head and a unique request ID.
Only the submitting writer can read its receipt.

```mermaid
sequenceDiagram
    participant CLI as Crab CLI
    participant Server as Crab Server
    CLI->>Server: Merge reviewed head with request ID
    Server--xCLI: Reply lost
    loop Up to 30 seconds
        CLI->>Server: Read PR and check receipt
        Server-->>CLI: Current merge state
    end
    Note over CLI: Never resubmit automatically
```

If the outcome remains unknown, run `crab pr view NUMBER --json` with the
pull request number. Compare `data.crabMergeRequestId` with the ID from
the merge attempt. Check the merged state and commit before another write.

### Clean up a merged branch

Branch cleanup is optional and requires a same-repository PR and server
support. If the merge succeeds but cleanup fails, inspect the returned
merge ID. Rerunning the command with the original head on a merged PR
attempts only cleanup. Handle stacked branches in the web application.

### Page through results

Use `--json` for versioned output, except for `pr diff`, which writes
unified diff bytes. Organization, issue, PR and label lists and repository-scoped
issue and PR searches support `--limit` and `--after`. Read `data.items` and
resume with `data.next` while `data.hasMore` is true.

Label cloning refuses collisions unless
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
(`comment`, `approve` or `request-changes`).

To revise one comment,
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
an interrupted write.

`item-add` accepts either `--issue NUMBER` or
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
`read:org`.

Obtain the repository UUID from `project list -R OWNER/NAME --json`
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
the same UUID.

`check` accepts a short branch name, a tag with `--tag`, or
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
pass it as `--request-id`. Pin the full commit for create retries.

After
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
