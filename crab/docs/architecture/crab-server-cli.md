# Crab CLI for Crab Server and serverless Git

**Proposal · 2026-12-16 · baseline `5cc15cae4ab`**

See the [technical design and implementation plan](crab-server-cli-implementation.md)
for component ownership, wire contracts, staged changes, failure handling,
end-to-end scenarios and release gates.

The proposed CLI supports Crab Server and direct object storage side by
side in one installation. Keep Git remotes, filters and stored data intact. The command
path selects the operation. Git uses the selected remote's transport. Signing
in never changes another repository's mode.

The serverless column uses the Phase A command paths. Phase B adds token
login, status, logout and authenticated API requests for Crab Server.
Hosted repository creation, listing, detail, clone and Git credential setup now have command handlers. The table also includes planned commands. Check the installed binary's help
for availability. Git and the documented GitHub CLI workflows remain supported.

![HTTPS uses a Crab Server account. A crab:// remote uses the Git helper and storage credentials.](../../../diagram/crab-cli/remotes.svg)

## Two workflows in one installation

| Task | Crab Server | Serverless Git |
| --- | --- | --- |
| Authorize | `crab auth login --hostname git.example.com --with-token` and `crab auth setup-git` | Existing cloud credential chain or `crab storage auth login --provider PROVIDER` for provider OIDC |
| Create | `crab repo create team/models --private` | In the project, `crab configure s3://bucket/models`. GCS and Azure use `gs://` and `azure://`. |
| Clone | `crab repo clone team/models` or `crab clone HTTPS_URL` | `crab clone --lazy crab://bucket/models` |
| Stage and commit | `git add` and `git commit`, or `crab ship` to include push | `crab add` and `git commit`, or `crab ship` to include push |
| Exchange commits | Git fetch, pull and push via HTTPS, including `crab pull` and `crab push` | Git fetch, pull and push via `git-remote-crab`. Also support native `crab push` and the `crab pull` wrapper with hydration policy. |
| Inspect | `crab repo view`, `crab pr status` | `crab storage status`, `crab storage cache stats`, `crab hydrate`, `crab dehydrate` |

Server developers need no bucket credentials. Direct users need no hosted
account or reachable Crab Server. Neither workflow enrolls a bucket into a
server catalog. Keep their storage prefixes disjoint. Direct writes to a
server-owned prefix would bypass server authorization and publication.
See the [current direct workflow](../../../crates/crab-cli/README.md)
and the [proposed routing rules](crab-server-cli-implementation.md#git-and-command-routing).

## Hosted command coverage

Use the [GitHub CLI reference](https://cli.github.com/manual/gh_help_reference)
for command names and flag meanings. Implement them in Rust against Crab Server.
Users should need only `crab` and Git for basic hosted repository access.

The tables below classify all 35 top-level entries in that reference, including
help and previews. They describe proposed work. For commands people can run
today, see [using gh with Crab Server](https://crab.build/docs/server/github-cli)
and the [compatibility contract](../../../crates/crab-server/docs/github-api.md).

The [real gh test](../../../crates/crab-server/src/github/tests/gh.rs) invokes
24 distinct commands. These are the strongest starting points for parity.
The test is opt-in and this review did not execute it.

| Family | Invocations in the fixture |
| --- | --- |
| `gh auth` | login with token, status, setup-git |
| `gh api` | user |
| `gh repo` | create, clone, view, list |
| `gh label` | list, create |
| `gh issue` | create, list, comment, view, close, reopen |
| `gh pr` | create, list, view, diff, review by comment, checkout, status, merge with branch deletion |

## Retire the planned service client

The CLI in `v1.2.4` and `v2.0.0-alpha.1` included `managed_admin::run_repository` for a planned service. There is no deployed administration service to migrate. Phase A removes those commands and the desktop picker. The [dispatcher](../../../crates/crab-cli/src/main.rs) assigns `auth`, `api` and `repo` to Crab Server.

Use Crab Server for repository administration. Implement each hosted operation
against the [server API](../../../crates/crab-server/docs/github-api.md) only
when its semantics and permissions are supported. See the
[cleanup plan](crab-server-cli-implementation.md#remove-the-planned-administration-client).

## Command ownership after migration

Give Crab Server the top-level names used by `gh`. Select the product by
command path before resolving any credentials. `--hostname` selects a Crab
Server instance only. Never use it to switch protocols.

| Before Phase A | Phase A migration | Top-level meaning after migration |
| --- | --- | --- |
| Old `repo create/list/info/rename/archive/delete/restore` | Remove all seven handlers. No compatibility commands. | Hosted `repo create/list/view/clone` first. Gate lifecycle writes separately. No `info` alias or CLI restore. |
| `login [SERVICE]` without a provider and service `logout [SERVICE]` | Remove service discovery, sign-in and logout commands. | Use `crab auth login/logout` for Crab Server. Require fresh sign-in. |
| `organization`, `member`, `service-account` | Remove these command trees. | `crab org list` reads server memberships. No implied administration support. |
| [login --provider](../../../crates/crab-cli/src/cmd/login.rs), provider logout, [auth status](../../../crates/crab-cli/src/cmd/auth_status.rs) and `auth refresh` | `crab storage auth login --provider PROVIDER`, `crab storage auth logout/status/refresh` | `crab auth status` checks the server account. Reserve hosted refresh for renewable grants. |
| `status` including `--porcelain` and `--json` | `crab storage status` with the same output options | `crab status` summarizes personal activity. `git status` stays Git's worktree view. |
| `cache stats/verify/clean/budget` | `crab storage cache stats/verify/clean/budget` | Reserve `crab cache` for hosted CI caches. Preserve nested `optimize cache` commands. |
| Pipeline `run` and `workflow` including checkpoint calls | `crab data run`, `crab data workflow` with their argument trees | `crab run` and `crab workflow` refer to hosted CI. Keep `repro`, `exp run` and `queue` local. |
| `status --workflow` and `workflow status` | One `crab data workflow status` path. Replace `--workflow -R` with `--recursive`. | Hosted commands can use `-R OWNER/NAME` only within their own parsers. |
| [Dataset release](../../../crates/crab-cli/src/cmd/release.rs) `create/verify/export/list` | `crab data release create/verify/export/list` | `crab release` manages server releases by Git tag. |

### Shared names and lookalikes

The exact overlap between the pre-migration root commands at `5cc15cae4ab`
and the 35 upstream families is `auth`, `cache`, `config`, `release`, `repo`,
`run`, `status` and `workflow`. Help is also shared. Keep one help tree and
the existing `completions` spelling. `skills` remains the bundled Crab catalog.
Upstream `completion` and `skill` have different spellings. Add no aliases.

Use the existing [data namespace](../../../crates/crab-cli/src/cmd/data.rs).
Its `data status` already reports source freshness. Keep that separate from
hydration and workflow status. Keep [config get/set](../../../crates/crab-cli/src/cmd/config.rs)
shared for existing project and local keys. Keep server account selection
in the protected user store, outside project config.

Define hosted meanings
of `--hostname`, `--repo` and `-R` only on hosted parsers.
`mount --repo` accepts a local path or storage source and local operations such as
[pipeline execution](../../../crates/crab-cli/src/cmd/run.rs) use `-R` for recursion.
Retire the service selector `--service`. Keep `--remote` scoped to its caller.

All unlisted paths retain their owners. This includes `init`, `configure`,
`setup`, `clone`, `track`, `add`, `ship`, `fetch`, `push`, `pull`, `mirror`,
`hydrate`, `dehydrate`, `mount`, `lfs`, `gc`, `fsck`, `doctor`, `optimize`,
`replica` and Git's hidden drivers. Hosted clones use `crab repo clone` for shorthand or
`crab clone` for the repository URL. On signed-in hosts, clone and pull
use a scoped helper for [Git over HTTPS](../../../crates/crab-server/docs/git.md).

### Breaking release and migration

The original forms shipped in `v1.2.4` and `v2.0.0-alpha.1` in
`crab/src/main.rs` and `crab/src/cmd/managed_admin.rs`. Publish the move
as a breaking CLI change. Migrate callers and examples in the same release.
Preserve output schemas for relocated storage and data commands only.
Remove administration-only schemas with their handlers. Never convert old
profiles to server accounts, replay old requests or rewrite remotes.

- Reject managed-only flags such as `--service`, `--revision` and `--cursor`
  on hosted repository commands before network access. Scripts using
  `crab repo create ORG/NAME` without visibility must fail noninteractively.
  Require explicit consent for destructive writes.
- Identical reads such as `repo list ORG`, `auth status`, `status` and
  `release list` change meaning. Show their replacements in the upgrade
  guide. Require an explicit tag for hosted `release create` in scripts.
  Reject dataset-only flags such as `--publish` and `--allow-dirty` on
  hosted releases. For hosted `run rerun`, require a run ID and explicit
  confirmation in scripts. A local stage named `rerun` must never trigger
  a provider job on upgrade. Reserve hosted names until their operations ship.
- Remove profile selection and the cross-provider sweep from
  [logout](../../../crates/crab-cli/src/cmd/logout.rs). Scope
  `storage auth logout --all` to provider tokens. Hosted logout affects
  only server credentials. Neither deletes unrelated files.
- Migrate [installed Git aliases](../../../crates/crab-cli/src/cmd/install.rs).
  Generate `git crab-status` as `!crab storage status`. Have doctor identify
  the exact old `!crab status` value and offer a scoped repair. Preserve user
  edits. Refresh generated shell completions and stale command suggestions.
- Update the [desktop agent calls](crab-server-cli-implementation.md#desktop-migration), the
  [workflow checkpoint invocation](../../../crates/crab-cli/tests/workflow_exp.rs),
  automation, [root help](../../../crates/crab-cli/src/cmd/help.rs), completion,
  CLI references and examples. Test the bundled CLI with its sidecar.
  See [migration and coexistence tests](crab-server-cli-implementation.md#migration-and-coexistence-tests).

## First release

Commands for a team repository, using a personal access token (PAT)
supplied on standard input from a secret manager. With one signed-in host,
the remaining commands can omit the hostname.

```sh
crab auth login --hostname git.example.com --with-token
crab auth status
crab auth setup-git
crab repo create team/models --private
crab repo list team --limit 30 --json
crab repo clone team/models
(cd models && crab repo view)
```

For repository-scoped server commands, accept `-R/--repo [HOST/]OWNER/NAME`. Resolve an
explicit target first, then a selected Git remote, then a single signed-in
host if only the host is missing. Reject conflicting hosts and ambiguous
remotes before sending a request.

Never infer a service from a failed request.
Keep `--json` as Crab's structured output flag with new server-specific
schemas. Use `--limit`, `--web`, `--title`, `--body` and `--body-file -`
where meaningful. Reject unsupported flags before performing any write.

### Authentication

1. **Token login first.** The user issues a PAT in Settings. Read it once
   from stdin or a hidden prompt. Verify the HTTPS origin, account via
   `GET /api/v3/user` and granted scopes via `X-OAuth-Scopes`. Display host,
   account and permissions. Save only validated credentials in protected
   storage keyed by origin and account, separately from provider OIDC tokens.
2. **Use the minimum scopes.** Request `repo` for private repositories and
   writes, `read:org` for membership discovery. Honor current account roles.
   PATs lack identity-provider group claims. A browser session may see more.
   `gist` and `workflow` grant nothing. Keep `delete_repo` out of normal login.
3. **Make Git setup explicit.** Install a [Git credential helper](https://git-scm.com/docs/gitcredentials)
   only for the chosen HTTPS host and port. Use the selected account's PAT as
   the Git password. Keep tokens out of URLs, argv, logs, JSON and Git config.
   On logout, remove local credentials and explain that revocation is in
   Settings. Check status against the server so expired or revoked credentials
   fail visibly. A repository Git token cannot authenticate the API.
4. **Add browser approval next.** [gh auth login](https://cli.github.com/manual/gh_auth_login)
   offers an interactive web flow. Crab Server currently signs a user into a
   browser and restricts PAT management to browser sessions. To offer a similar
   experience, add a server-issued [device authorization grant](https://www.rfc-editor.org/rfc/rfc8628.html)
   with browser consent showing account, host and scopes, short-lived codes,
   bounded polling, denial, expiry and single redemption. Test revocation and
   account suspension. Keep token login for automation. Never import browser
   cookies or reuse an upstream identity provider's token as a Crab PAT.

The [HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs)
accepts PATs on the GitHub-compatible API and Git transport. It does not
authorize general browser routes such as `/api/repos` with a PAT.
The [scope definitions](../../../crates/crab-server/src/auth/personal_tokens.rs)
and [authentication tests](../../../crates/crab-server/src/github/tests/mod.rs)
cover that distinction. Keep it when adding endpoints.

### Repository commands and request contracts

Use a single HTTP client in `crab-cli` for the [REST routes](../../../crates/crab-server/src/github/rest.rs)
and [GraphQL schema](../../../crates/crab-server/src/github/schema.graphql).
Both already delegate to [native handlers](../../../crates/crab-server/src/github/native.rs)
that enforce repository identity and permissions. Keep authorization on the
server. An API client needs neither bucket credentials nor a dependency on
the server binary.

| Proposed command | Request and behavior |
| --- | --- |
| [`repo create [OWNER/]NAME`](https://cli.github.com/manual/gh_repo_create) | For the viewer, `POST /api/v3/user/repos`. For an organization, `POST /api/v3/orgs/{org}/repos`. Reject another user's namespace. Send name, optional description and explicit visibility. Require `--private` or `--public` in scripts and prompt with private selected interactively. Omitting visibility from REST currently selects public. |
| [`repo list [OWNER]`](https://cli.github.com/manual/gh_repo_list) | Query `viewer.repositories` or `repositoryOwner(login: …).repositories` at `POST /api/graphql`. Default to the viewer's own repositories. Use `--limit` as a total cap, default 30. Preserve owner boundaries. REST equivalents are `/api/v3/user/repos`, `/api/v3/users/{login}/repos` and `/api/v3/orgs/{org}/repos`. |
| `repo view [OWNER/NAME]` | `GET /api/v3/repos/{owner}/{repo}` for canonical name, visibility, permissions, branch and URLs. Fetch `/readme` only on demand. An empty repository is a successful result. |
| `repo clone [HOST/]OWNER/NAME [DIR]` | Resolve the repository, validate the returned `clone_url` against the selected origin and use Git protocol v2. A failed clone after successful creation must identify the created repository and give a retry command. |
| `org list` | GraphQL `viewer.organizations` with cursors. REST `GET /api/v3/user/orgs` asks for only the first 100. Explain missing `read:org` before presenting an empty membership list. |
| `browse`, `api` | Open the verified web URL. Resolve `api user` under `/api/v3` and `api graphql` under `/api/graphql`. Restrict requests and pagination to the selected API origin and paths. Report GraphQL errors even on HTTP 200. |

The [creation resolver](../../../crates/crab-server/src/github/objects/mutations.rs)
creates a repository with a new server-side request ID. It defaults to an
empty repository. Use `--add-readme`, `--license` and `--gitignore` for
initial files from the native catalog. After a lost
reply, look up the expected name and report uncertainty about ownership of
the write. Never retry creation blindly.

Use either `--clone` or `--source DIR`.
For an existing worktree, check the remote name and optional committed
branch before creation. Attach the new repository as `--remote NAME`
(default `origin`) and publish the selected commit only with `--push`.
Report a failed attach or push separately from repository creation.
Reject `--internal` because Crab supports private and public visibility.

For lists, request only `nameWithOwner`, `description`, `visibility`,
`isArchived`, `isFork`, `url` and page information. The [repository resolver](../../../crates/crab-server/src/github/objects/repository.rs)
can answer these fields from browse rows. REST's standard fragment also
requests stars and refs for each row. Avoid `totalCount` and per-row detail
reads. The [owner resolver](../../../crates/crab-server/src/github/objects/actors.rs)
uses the personal namespace for the viewer, even when REST asks for multiple
affiliations.

Follow `pageInfo.endCursor` or REST `Link: rel="next"` with opaque `after`
values. Cap pages at 100. For an unfiltered full page of 30, budget one
GraphQL request and one native catalog page. For 1,000 rows, target ten
requests and twenty full native pages of 50, with no idle polling. Measure
storage operations, bytes and retries against the equivalent catalog browse
before release.

Visibility, fork and archive filters run in the native catalog.
Each page uses at most one native request per 50 requested rows, rounded up,
when the query omits `totalCount`. A sparse page can return no matches.
Preserve the native continuation in `pageInfo.endCursor` even then. The CLI
exposes `data.next` for `--after` and rejects missing or repeated continuations.

## Command map

**First** uses existing authenticated APIs, Git or local client behavior.
**Next** uses the same interfaces but needs additional client work or proof.
**Extend** requires a new or expanded token-authorized server operation.
**Defer** means the semantics lack a clear Crab equivalent or require a
separate product decision. A family can span multiple stages.

### Daily work

| gh family | First | Next | Extend | Defer |
| --- | --- | --- | --- | --- |
| `auth` | login with PAT, status, logout, setup-git | switch | login with browser approval, refresh for renewable grants | token export |
| `repo` | create, list, view, clone | set-default | edit, rename, archive, unarchive, guarded delete, fork, sync, read-dir, read-file, gitignore and license list/view | autolink, deploy-key |
| `org` | list | | | |
| `browse` | repository URL | issue, PR, file, commit links | | |
| `api` | REST and GraphQL | pagination, input files | | arbitrary destinations |
| `issue` | | create, list, view, edit, comment, close, reopen, repository status | develop, lock, unlock, pin, unpin, transfer, cross-repository status | delete, artifact |
| `label` | | list, create, edit, delete, clone | | |
| `pr` | | create, list, view, diff, checkout, status, checks, comment, edit, ready, review, close, reopen, merge | lock, unlock, update-branch, reviewer requests, pending and inline reviews, base changes, auto-merge controls | revert |
| `search` | | issues and prs in one repository | code, repos, cross-repository issues and prs | commits until indexed search has a contract |
| `status` | | | personal activity as `crab status` | |

### Collaboration and delivery

| gh family | Proposed scope | Reason |
| --- | --- | --- |
| `project` | Extend list, view, create, edit, close, copy, field and item operations, link/unlink and mark-template where supported. Defer project deletion. | [Projects](../../../crates/crab-server/docs/projects.md) have repository and organization scopes, access redaction, item revisions and different template capabilities. Map close to archive only with explicit semantics. |
| `release` | [Hosted commands](../../../crates/crab-cli/README.md#publish-a-git-release) cover list, view, create, edit, delete, upload, download and delete-asset. Defer verify and verify-asset. | [Hosted releases](../../../crates/crab-server/src/api/releases/mod.rs) use tags, drafts, numbered releases and assets. Provenance verification needs a separate trust contract. |
| `ruleset` | Extend list and view, then check. | [Repository rulesets](../../../crates/crab-server/src/api/rulesets.rs) include inherited rules. Require server evaluation for effective policy. |
| `run` | Extend list, view, watch and rerun as `crab run` where provider history and retry exist. Defer cancel, delete and download. | [Integration runs](../../../crates/crab-server/src/api/integrations/mod.rs) belong to specific connections. A check result is insufficient to infer job logs or artifacts. |
| `workflow` | Extend list and view as `crab workflow` for configured providers. Defer run, enable and disable until corresponding controls exist. | [Provider connections](../../../crates/crab-server/docs/checks.md) can dispatch external CI. [Native Actions](crab-actions-runner.md) is a proposal. |
| `cache` | Defer Actions cache list and delete. | Local Crab cache management has a different owner and lifetime. |
| `secret`, `variable` | Defer all scopes. | Provider credentials do not define repository, environment and organization workflow variables or secrets. |
| `event` | Defer listen and subscription management. | [Live event subscriptions](https://cli.github.com/manual/gh_event) require a client subscription API. Outbound webhooks are a separate integration. |
| `discussion` | Defer all verbs. | Crab's discussion search covers issues and PRs. A standalone forum would need its own model. |
| `attestation` | Defer download, trusted-root and verify. | Define issuer, provenance storage and verification policy first. |

### Client features and separate services

| gh family | Decision |
| --- | --- |
| `help`, `completion`, `config` | First, extend generated help and existing `crab completions`. Preserve `config get/set`. Defer generic config listing and cache clearing until needed. Never expose credentials. |
| `alias` | Defer local shortcuts. They can ship independently of server support. |
| `licenses` | Keep CLI dependency notices separate from repository license templates. Evaluate with packaging. |
| `ssh-key`, `gpg-key` | Defer key registration. The proposed transport uses HTTPS. A repository deploy token is distinct from an SSH deploy key. |
| `skill`, `extension` | Keep existing Crab skills separate. Defer third-party discovery, installation, updates and execution pending distribution and trust decisions. |
| `gist`, `codespace`, `copilot`, `agent-task` | Defer all commands. Each depends on a separate hosted service beyond the repository API. |
| `preview` | Skip upstream prompt experiments. Test Crab's own prompts and noninteractive behavior. |

## Second release delivery order

1. **Issues and labels.** Use GraphQL `repository.issues` or search with
   `repo:OWNER/NAME is:issue`. The REST issue collection also returns PRs.
   Resolve the typed node before editing or commenting. Use `addComment`,
   `updateIssue`, `closeIssue` and `reopenIssue`. Support ordinary close
   reasons first. Use REST `/api/v3/repos/{owner}/{repo}/labels` for label management.
   Label cloning requires separate source reads and destination writes.
   Report conflicts and partial completion.
2. **PR inspection.** Use `repository.pullRequests` and `pullRequest(number:)`
   for lists and detail. Fetch unified diffs via the REST pull endpoint with
   the diff media type. Read `statusCheckRollup` on the head commit for
   `checks`. Distinguish no checks, pending checks and success. Use the
   actual source remote and head branch for checkout. Crab publishes no
   synthetic `refs/pull/N/head`. Require a verified fork remote for fork PRs.
3. **PR writes.** Require a pushed head in scripts. Support draft creation,
   title/body edits, labels, assignees, comments and draft transitions.
   Use `addPullRequestReview` with the inspected `commitOID` for immediate
   comment, approval or change request. Reading requested reviewers does
   not establish permission or API support to request them.
4. **Merge.** Pass `expectedHeadOid` to `mergePullRequest`. Honor the
   server's merge policy. `mergeable: UNKNOWN` is inconclusive. Re-read
   publication state before reporting success or deleting a branch. Report
   pending and rejected outcomes separately. Delete only the intended,
   unchanged branch when explicitly requested. REST branch deletion reads
   the tip at deletion time. Require a comparison against the reviewed tip
   before offering automatic cleanup.

The [discussion resolvers](../../../crates/crab-server/src/github/objects/discussions.rs)
implement repository-scoped search and check aggregation. The
[mutation resolvers](../../../crates/crab-server/src/github/objects/mutations.rs)
define the supported edits, head checks and review states.

## Server backlog

Extend the existing PAT-authorized routes for operations with a GitHub
equivalent. Delegate to the same native handlers as the browser, including
authorization, UUID binding, revision checks, request IDs and audit. For
Crab-specific operations, define a narrow token-authorized contract with
explicit scopes. Do not enable PATs across all browser routes.

**Gate repository deletion separately.** REST delete exists and checks
`delete_repo`. The [native eligibility check](../../../crates/crab-server/src/api/repository_deletion.rs)
limits it to organization repositories and applies administrator and
organization policy. The REST path resolves the name at request time.
The [CLI extension](../../../crates/crab-server/docs/github-api.md#repository-administration)
previews the affected forks and binds deletion to the confirmed UUID, name
version and catalog revision. Private fork removal requires explicit
consent. [Restoration](../../../crates/crab-server/docs/repository-apis.md#delete-and-restore-an-organization-repository)
remains in organization settings.

| Priority | Native operations to expose | Boundary to preserve |
| --- | --- | --- |
| 1 | Browser approval and revocation, repository metadata, [rename](../../../crates/crab-server/src/api/repository_name.rs), [archive](../../../crates/crab-server/src/api/branches.rs), initial files, [fork](../../../crates/crab-server/src/git_import/mod.rs) and [fork sync](../../../crates/crab-server/src/api/fork_sync.rs) | Account lifecycle, creation policy, captured repository UUID and version. Sync only from the actual upstream with previewed branch tips. Defer force reset. |
| 2 | [Development branches](../../../crates/crab-server/src/api/links/mod.rs), [issue pins and transfer](../../../crates/crab-server/src/api/issues/mod.rs), [locks](../../../crates/crab-server/src/api/discussion_lock.rs), [PR review requests](../../../crates/crab-server/src/api/pulls/review_requests/mod.rs) and [branch updates](../../../crates/crab-server/src/api/pulls/branch_update/mod.rs) | Match triage, team, source, destination and fork permissions. [Issue artifacts](https://cli.github.com/manual/gh_issue_artifact) need richer semantics than comment attachments. |
| 3 | [Tree, blob, catalog and code search](../../../crates/crab-server/docs/repository-apis.md), [personal work](../../../crates/crab-server/src/api/personal_work.rs) and [notifications](../../../crates/crab-server/src/api/notifications/mod.rs) | Pin reads to commits, honor indexing and pagination, bound downloads and retain visibility checks. Avoid a client loop over every repository. |
| 4 | Hosted releases, projects, rulesets and provider run history | Qualify each resource and write independently. Preserve project item versions, release asset identities and provider boundaries. |

## Acceptance gates

Use the isolated home and Git environment from the `gh` fixture. Extend
coverage beyond its personal repository example with the [catalog creation](../../../crates/crab-server/src/api/catalog_tests.rs)
and [organization paging](../../../crates/crab-server/src/api/catalog_browse/tests.rs)
cases. Run these scenarios in a dedicated test environment.

- **Login and repositories.** Run the built `crab` binary against a fresh
  authenticated server. Create both personal and team repositories, verify
  owner and visibility in the browser, list across pages, clone the empty
  repository, push a commit and read it from a second clone. Verify logout
  removes Git access in the isolated home.
- **Failure cases.** Exercise two hosts, multiple accounts, a missing scope,
  a reader denied a write, revoked credentials, an unknown owner, duplicate
  names, a dropped create response and a failed local clone. Verify no
  cross-host credentials or duplicate mutations.
- **Collaboration.** File and label an issue. Push a branch, open a PR,
  inspect the diff and checks, review from a second account, reject a stale
  head, merge and confirm the resulting commit on the base branch.
- **Serverless Git.** Run the [direct round trip](crab-server-cli-implementation.md#serverless-git-round-trip)
  without a server. Compare a fresh clone's hydrated bytes with the source
  after both native and Git-helper pushes. Repeat while signed in to a server.
- **Regression.** Keep the existing `gh` fixture. Check each relocated
  operation against its tagged behavior and JSON schema. Exercise direct
  clone before and after server login. Verify retired commands, flags and
  service locators fail without discovery, hosted writes or bucket access.
