# Hosted repositories and Git remotes

[Crab CLI](../README.md) · [Installation](../README.md#install-the-cli)

## Sign in to Crab Server

Replace `git.example.com` with your server host. Use the code from your
own terminal within ten minutes. Check the host and account before approving.

```sh
crab auth login --hostname git.example.com --web
crab auth status --json
crab api user
```

The last command should show the account you approved.
[Device login](../src/cmd/hosted/device.rs) uses a browser by default.
With `--headless`, open the printed URL yourself.

```mermaid
sequenceDiagram
    participant CLI as Crab CLI
    participant Server as Crab Server
    participant Web as Browser
    CLI->>Server: Request device code
    Server-->>CLI: Verification URL and user code
    CLI->>Web: Open verification page
    Web->>Server: Sign in, enter code and approve
    CLI->>Server: Poll for authorization
    Server-->>CLI: One-day token
```

The token has `repo` and `read:org` scopes. If approval stops midway,
check Settings for an unused **Crab CLI** token and revoke it before retrying.

### Use a token or switch accounts

For automation, narrower scopes or servers without browser approval, create a
personal access token in Settings. Run
`crab auth login --hostname git.example.com --with-token` and type the token
at the hidden prompt or pipe it from a secret manager.

Repeat login with a replacement token to rotate it. Signing in as a different user keeps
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
- While `data.hasMore` is true, repeat the same query with `--after` and
  the opaque `data.next` value from `--json`. A bounded scan can return
  an empty page with a continuation.
- `crab repo view [HOST/]OWNER/NAME` shows the web and HTTPS clone URLs,
  visibility and default branch. Without a name it finds a unique HTTPS
  remote on a signed-in server. Direct `crab://` remotes are ignored.
- `crab repo clone [HOST/]OWNER/NAME [DIR]` supplies credentials for this
  clone only. Run `crab auth setup-git` once for subsequent stock Git
  operations. It installs a host-specific helper in your global Git config.
  The helper starts Crab only when Git asks for credentials. After upgrading
  from v2.0.0-alpha.2 through alpha.4, rerun `crab auth setup-git` to update
  the old helper. Setup and logout leave other helpers unchanged.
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

Crab Server can [delegate large Git LFS transfers](../../crab-server/docs/git.md#delegate-large-lfs-transfers-to-s3)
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
  sync are direct storage features. On this remote, `git fetch origin`
  updates remote-tracking refs via the Crab helper. `crab fetch` prewarms
  file content for the current checkout.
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

For an older branch on a busy Crab Server remote, Git can negotiate
common history before sending a pack. From the checkout, run
`git config --local push.negotiate true` to enable this for Git and hosted
`crab push` across the checkout's remotes. It adds a round trip. Use
`git -c push.negotiate=true push origin HEAD` for a single push instead.
Direct `crab://` publication uses the native storage pipeline.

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
object. Git LFS still handles checkout.

During a retry, Crab can reuse
verified batches while the server session is live. Local transfer receipts
in `.git/crab/xet` are scoped to the hosted repository and login.
A completed transfer does not confirm that the branch was updated.

Hosted ship uses Git's index and commits staged changes. Review the index
before shipping. A failed push leaves the local commit available for retry.
Use `crab push` after resolving the failure.

Use `crab auth setup-git` for
ordinary Git outside the CLI. Direct Crab/Xet pointers depend on their own
store. Copying a pointer alone cannot migrate a dataset to Crab Server.
For a native repository moving to managed hosting, see
[Git storage and recovery](../../crab-server/docs/git.md#git-storage-and-recovery).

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

By default, `read-file` streams the Git blob, including any pointer text,
up to the server's 256 MiB Git object limit. To download a stored file
through Crab Server, pass a full commit ID and the pointer format.

```sh
crab repo read-file weights.xet -R team/tools --ref "$commit" --content xet > weights.xet
crab repo read-file model.bin -R team/tools --ref "$commit" --content lfs > model.bin
```

Use `xet` for native Crab pointers and `lfs` for Git LFS pointers, including
those published through the `crab-xet` transfer adapter. The server checks
the repository grant and resolves the pointer at that commit and path.
No bucket credentials are needed. Stored downloads stream to stdout with a
30-minute deadline. The wrong format or a moving ref fails. Both modes
reject `--json`. Check the exit code before using a redirected file.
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
the server rejects a changed cursor.

Directory pages allow 200 entries,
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
to clear the template flag.

Edits, renames and archive changes read the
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
after five minutes.

Sync updates the hosted fork. It never force-pushes or
changes your checkout. Pull locally after a successful sync.

### Delete an organization repository

Use `auth login --with-token` with a Settings token scoped for `repo` and
`delete_repo`. Browser login omits deletion rights. An explicit repository
name and the current organization's deletion permission are required.

**Deletion can remove private forks.** Preview the impact first. Check
eligibility, private forks to remove and public forks to detach. Without
`--confirm`, the command stops after the preview.

```sh
crab repo delete team/experiments --preview
```

Set `CONFIRMATION` to the exact text from the preview (`data.confirmation`
with `--json`). Review the impact before adding `--include-private-forks`.

```sh
crab repo delete team/experiments --confirm "$CONFIRMATION"
```

A rename, name reuse or unrelated catalog change can invalidate the
confirmation. Preview again and review the new result. Restore through
**Deleted repositories** in the organization settings.
