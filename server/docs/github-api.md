# GitHub API and the GitHub CLI

Point the GitHub CLI at the Crab Server hostname. Requests use the
same repository grants, rulesets, archive policy and audit as the browser.

| Client operation | Path |
| --- | --- |
| GraphQL | `/api/graphql` |
| REST | `/api/v3` |
| Smart HTTP Git | `https://HOST/OWNER/NAME.git` or the `/git/` route |

Replace `HOST`, `OWNER` and `NAME` with the server and repository you use.
Check the supported operations below before relying on a GitHub workflow.

## Create a personal access token

Open **Settings → Personal access tokens**, or call the session API, which
accepts only an interactive browser session (a token cannot mint tokens):

```http
POST /api/personal-access-tokens
{"name": "GitHub CLI", "scopes": ["repo", "read:org", "gist"], "expires_in_days": 30, "request_id": "UUID", "expected_sign_in_id": "CURRENT_SESSION_SIGN_IN_UUID"}
```

Only the original proved issuance returns `{state:"issued",credential:{token,...}}`;
Crab stores only its digest. `GET` returns `missing` or a bounded `ready` inventory
with issued `items` and `pending` admissions.
`DELETE /api/personal-access-tokens/{id}` cancels or revokes one, including a listed Pending
reservation whose request journal is lost. Tokens expire after 1 to 366 days, and
at most50 reservations exist per account.

| Scope | Effect |
| --- | --- |
| `repo` | Repository access up to your current role. Without it, a token reads public repositories only. |
| `read:org` | Organization and team membership reads. `write:org` and `admin:org` grant the same. |
| `delete_repo` | Repository deletion, which also needs the administrator role. |
| `gist`, `workflow` | Accepted so GitHub CLI's scope check passes; they grant nothing. |

A token acts as its account, but carries no identity-provider group claims:
only individual, organization, and team grants apply. Issuance pins the
account's lifecycle revision, so suspension or a SCIM deactivation revokes
the token for good, like browser sessions.

Tokens authenticate only the
`Authorization` header of GitHub API requests (`token`, `Bearer`, or Basic),
the Basic password of Git transport with any username, and `Bearer` requests
to the [Hugging Face listener](huggingface.md). Cookies never
authenticate the GitHub API, so it needs no CSRF proof.

## Sign in with the GitHub CLI

```sh
gh auth login --hostname crab.example.com --with-token < token.txt
gh auth setup-git --hostname crab.example.com
gh repo clone crab.example.com/OWNER/NAME
```

`gh auth setup-git` lets gh answer Git credential prompts with the token.
Inside a clone, gh resolves the host and repository from the `origin` remote.
Without a terminal, `gh pr create` opens a pull request only for a branch
that is already pushed, so scripts run `git push -u origin BRANCH` first.

## Know the compatibility contract

`GET /api/v3/meta` reports `installed_version` `3.17.0`, and responses carry
`X-GitHub-Enterprise-Version`; gh enables features by this version and by
introspecting the schema. GraphQL validates documents before execution: a
field Crab does not serve fails with GitHub's own message, such as `Field
'projectItems' doesn't exist on type 'Issue'`, which gh already tolerates.

Node IDs are opaque and embed the repository UUID, so a stale ID never acts on
a repository that reuses the same address. Numeric REST IDs are stable,
JavaScript-safe, and only comment IDs are addressable.

Lists use cursor
pagination: follow the `Link` header (`after=`); page numbers beyond the first
are rejected rather than walked. Rate-limit headers report an unused
allowance because Crab enforces none per token.

Pull request branches use GitHub's short names, and `headRefName` filters
match a branch exactly. A pull request opened from a fork, through
`owner:branch` or `headRepositoryId`, binds the base and head commits current
at the request, as the browser's comparison step does. Review requests list
people and teams; Crab teams have no slug, so a team's `slug` is its UUID.

## Crab CLI extensions

Owner repository connections forward visibility, fork and archive filters to
the native catalog. Use `pageInfo.hasNextPage` and `pageInfo.endCursor` even
when a bounded scan returns no nodes. Keep the owner and filters unchanged.

Personal and organization repository creation accept an optional nonzero UUID
as `crab_request_id` in REST or `crabRequestId` in `CreateRepositoryInput`.
After a lost response, a caller with read access can use
`GET /api/v3/repos/{owner}/{name}?crab_request_id={uuid}`. The returned
`crab_creation_verified` flag compares the repository UUID with the catalog
reservation derived from that namespace and request. This check adds no
catalog reads.

For initial files, also supply the original options as
`crab_readme=true`, `crab_gitignore` and `crab_license` where applicable.
After a reservation match, `crab_initial_commit_verified` compares the
default branch tip with the commit rebuilt from the templates, repository
metadata, current actor and observed Git timestamp. A missing or advanced
branch cannot confirm that commit. This adds one commit detail read on
recovery. Ordinary repository reads skip the check.

`mergePullRequest` accepts an optional nonzero UUID in `input.crabRequestId`.
The server generates a UUID when omitted. `PullRequest.crabMergeRequestId`
exposes the pending or completed request only to its author with write access.
A receipt alone does not establish publication. Check the PR identity,
reviewed head, merged state and merge commit. Recover a lost response with
a read of that PR. Do not repeat the mutation automatically.

The [Crab CLI](../../crates/crab-cli/README.md#collaborate-on-crab-server) selects
`StatusCheckRollup.crabComplete` to verify that the server read every
native check-run page. A commit supports up to 100 runs. Older peers that
omit this field cannot confirm complete results.

For a same-repository pull request, `GET /api/v3/repos/{owner}/{repo}/pulls/{number}/head-branch`
returns the native preview and the repository UUID. After merge, a client
can submit `request_id`, `repository_id`, `version` and `head_oid` by POST
to that path for a delete action. The native operation checks the current
permissions, branch policy, saved head and version. The extension accepts
no retargeting instructions. A cleanup failure leaves the merge in place.

### Browsing, search and personal work

These GET routes require the `repo` scope. They delegate to the
[native read APIs](repository-apis.md) and preserve their page boundaries,
access checks, indexing responses and cursor validation.
The repository browse routes use the exact repository authorized
at ingress.

They bind the delegated read to its UUID and recheck current
membership before returning the response. They do not list the catalog
or load branch settings to resolve an address.

| Path under `/api/v3/crab/` | Query and result |
| --- | --- |
| `repos/{owner}/{repo}/browse/tree` | Optional `rev`, `path` or `path_hex`, `limit` and `cursor`. Returns commit, directory OID, entries and `next`. |
| `repos/{owner}/{repo}/browse/blob` | Supply the file path and use the directory's commit for `rev` to pin the download. Returns `application/octet-stream`. |
| `repos/{owner}/{repo}/browse/crab-content` | Supply a full commit ID in `rev` and the Git path in `path_hex` to stream the file behind a native Crab/Xet pointer. |
| `repos/{owner}/{repo}/browse/lfs-content` | Supply a full commit ID in `rev` and `path_hex` to stream the file behind a Git LFS pointer. |
| `repos/{owner}/{repo}/browse/code-search` | Search a repository with `q`, optional `rev`, `path`, `kind`, `case_sensitive`, `limit` and `cursor`. |
| `search/code` | Search default branches with `q`, optional `directory`, `kind`, `case_sensitive`, `organization` and `cursor`. Groups carry pinned commits. |
| `search/repos` | Paged catalog search with `q`, `limit` and `after`. |
| `search/issues`, `search/prs` | Workspace discussion search with `q`, optional `scope`, `limit` and `after`. The route fixes the discussion kind. |
| `status` | The authenticated user's personal work feed. Select `relation`, `kind`, `state`, `limit` and `after`. |

Keep all filters unchanged when continuing from `next`. A scope or
permission change can invalidate a continuation. See the
[CLI examples](../../crates/crab-cli/README.md#search-and-check-personal-work).

### Repository administration

The [hosted commands](../../crates/crab-cli/README.md#administer-hosted-repositories)
use these Crab Server extensions. REST creation accepts `auto_init`,
`gitignore_template` and `license_template`. GraphQL accepts `crabAddReadme`,
`crabGitignoreTemplate` and `crabLicenseTemplate`. The native creation handler
validates and publishes the initial files. List keys with
`GET /api/v3/crab/templates/{gitignore|license}` and append a key to read
a rendered example.

Use a token with `repo` for `GET /api/v3/crab/repos/{owner}/{repo}/{operation}`.
The result contains `repository_id`, canonical `name` and native `data`.
POST to the same path with `repository_id` and an `input` object. The server
checks the exact authorized address again and dispatches to a fixed native
handler. A stale UUID fails with HTTP 409.

| Operation | Preconditions and behavior |
| --- | --- |
| `description`, `attributes`, `topics`, `name`, `archive` | Submit the previewed field version with the desired value. Archive takes `expected_version` and the full repository name. Rename takes a request UUID. |
| `fork` | Submit a request UUID, destination name, optional organization login and `fork_head` with the previewed branch and OID. The import checks the captured source before fetching. Poll `GET /api/v3/crab/forks/{job}?source={uuid}`, adding `organization={uuid}` for an organization destination. |
| `sync` | Preview with `?branch=refs/heads/main`. Submit the branch, upstream UUID, both observed tips and a request UUID. Only fast-forward updates or creation of a missing fork branch are supported. |
| `deletion` | Requires `delete_repo` as well. Submit the full name as `confirmation`, the name `version`, `catalog_version` and a request UUID. Private fork removal requires `include_private_forks`. The native handler rechecks organization rights and the catalog revision before publication. |

### Issue and pull request operations

Use a `repo` token with
`/api/v3/crab/repos/{owner}/{repo}/{kind}/{number}/{operation}`.
GET returns the same guarded envelope as repository administration.
POST the observed `repository_id` and the native operation's `input`.
The server resolves the exact address again and checks the caller's
current permissions. Each path selects a fixed native operation.

| Kind | Operation | Guard or result |
| --- | --- | --- |
| `issues`, `pulls` | `lock` | Supply the lock version and a lock or unlock change. |
| `issues` | `pins` | Replace the ordered repository pin list at its observed version. |
| `issues` | `develop` | Preview links and source commit with optional `?branch=NAME`. Create with a request UUID and captured source OID. |
| `issues` | `transfer` | Preview with `?destination=NAME` under the same owner. Submit the destination UUID and issue version with a request UUID. Read the source again to follow an accepted transfer. |
| `pulls` | `base` | Preview `?branch=NAME`. Bind the new base ref, both tips and PR version. |
| `pulls`, `upstream-pulls` | `update-branch` | Use the captured update proposal and select merge or rebase. The upstream route runs in the head fork. |
| `pulls` | `reviewers` | Read pages with `?after=CURSOR`. Request by current actor or team ID. Cancel by stored request or team ID. Changes require the PR version. |
| `pulls` | `inline`, `pending-review`, `submit-review` | Anchor to the diff merge base and head. Edits and publication check the authenticated author's draft version. Submission rechecks the live comparison. |
| `pulls` | `auto-merge`, `disable-auto-merge` | Schedule against both tips and PR version. Cancel by request UUID. The server tracks the scheduling account and checks current permissions before publication. |

Inspect state after a lost response before issuing another write. A queued
request or accepted transfer can outlive the client. See the
[CLI examples](../../crates/crab-cli/README.md#manage-issue-discussions).

### Projects and effective rulesets

The [planning commands](../../crates/crab-cli/README.md#plan-work-with-projects) use
`/api/v3/crab/repos/{owner}/{repo}` with `repo` scope or
`/api/v3/crab/orgs/{organization_uuid}` with both `repo` and `read:org`.
The native [project APIs](projects.md) enforce current board permissions,
linked-source access, archive state and revision checks.

| Suffix | Contract |
| --- | --- |
| `GET /projects` | Optional `archived` and `after`. Use `revision` on an organization continuation. Repository lists support `templates=true`. |
| `GET /projects/{uuid}` | Definition, board version and current access. |
| `GET /projects/{uuid}/items` | Native `page`, including item versions and redacted rows. Filter by `item` or continue with `after` and the page revision as `revision` for a repository or `version` for an organization. |
| `GET /projects/templates` | Built-in template catalog, repository scope only. |
| `POST /projects/commands` | Supply `request_id`, the observed `repository_id` in repository scope and a native `command`. Both scopes support `create`, `edit`, `item`, `remove`. Only repositories support `copy`. Only organizations support `repository` link changes. |
| `GET /rulesets` | Repository scope. Visible local and inherited rules, with native grant redaction. |
| `GET /rulesets/check?reference=refs/heads/main` | Repository scope. Active rules matching a full branch or tag ref under current repository, organization and default-branch policy. |

Only an applied project receipt means success. Item conflicts, stale repository
identity and conflicting request IDs return HTTP 409. Rejected commands return
HTTP 422. Keep the exact command and request ID together for recovery.
Project definition edits use the board version. Item creation uses zero and
subsequent edits or removals use the individual item version.

The policy check evaluates direct updates to existing refs and reports
`can_bypass` per rule without exposing actor lists. It also indicates classic
protection. A check never grants permission or reserves a ref.

### Hosted Git releases

The [Crab release commands](../../crates/crab-cli/README.md#publish-a-git-release)
use a Crab extension under `/api/v3/crab/repos/{owner}/{repo}/releases`.
A personal token needs `repo` scope. Repository grants and the
[native release API](repository-apis.md#create-and-manage-releases) govern
draft visibility, tag publication, edits and attachment lifecycle.
GitHub CLI `gh release` remains outside the compatibility surface.

| Method and suffix | Contract |
| --- | --- |
| `GET /target?rev=main` | Resolve the visible commit and repository UUID. Omit `rev` for the default branch. |
| `GET` | List with `limit`, `before` and `query`, or read one short tag with `tag`. URL-encode the tag, including slashes. |
| `POST` | Native creation JSON with the full `target_oid` and a stable `request_id`. |
| `GET /{number}` | Read metadata, version and assets. Writers can see pending reservations. |
| `PATCH` or `DELETE /{number}` | Native edit or deletion JSON with the observed version. Deletion returns 204. |
| `POST /{number}/assets` | Raw bytes with content length and type. Supply `request_id`, `name`, `version`, `size` and lowercase `sha256` in the query. Returns 201 on attachment or 200 on receipt replay. |
| `GET` or `DELETE /{number}/assets/{uuid}` | Stream the complete attachment or remove it with a versioned JSON body. A pending request UUID selects cancellation. |

Metadata reads include `repository_id`. Pass this UUID in the query on all
writes and asset downloads. Transfers use the native protected router and
preserve admission, cancellation and integrity checks. Downloads return the
complete file. Partial range reads are unavailable.

## Know what is covered

These GitHub CLI workflows are exercised end to end by
`github::tests::gh` and the document tests beside it: `auth login`, `auth
status`, `auth setup-git`, `api`, `repo create`, `repo clone`, `repo view`,
`repo list`, `label create` and `list`, `issue create`, `list`, `view`,
`comment`, `close`, and `reopen`, and `pr create`, `list`, `view`, `diff`,
`review`, `checkout`, and `merge --delete-branch`.

REST covers users,
organizations, repositories, README, branches, branch deletion, labels,
issues, comments, pull requests, diffs, files, and merges. REST pull request
listings omit `requested_reviewers`, `requested_teams`, and `auto_merge`;
read a single pull request for them.

Known gaps, each reported as an explicit error rather than a guess:

- Projects, gists, Actions workflows, releases, and stars are not served.
- Requesting reviewers (`gh pr create --reviewer`, `gh pr edit
  --add-reviewer`) and forking (`gh repo fork`) are not served yet; use the
  browser for both.
- `mergeable` is `UNKNOWN`: Crab detects conflicts when a merge runs.
- Search requires a `repo:` qualifier; global issue search and repository or
  user search use the REST listing endpoints instead.
- Changing a pull request's base branch, closing as a duplicate, and filtering
  by mention or subscription are rejected.
- Reviews are submitted at once: pending reviews and inline review comments
  are not accepted through the GitHub API.
- Crab publishes no `refs/pull/N/head` refs, so `gh pr checkout` of a fork's
  pull request needs a remote for that fork.
- `gh auth login --web` is not offered; sign in with a token.
