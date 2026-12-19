# Repository access and projects

Use the avatar menu for profile settings, SSO sign-out, repositories and
organizations. The header has a separate Git access control.

## Find a repository

| View | Scope |
| --- | --- |
| **Browse public repositories** | Signed-out access to public code, issues and pull requests. **Properties** shows effective values on public organization repositories. |
| **All accessible** | Personal, organization and operator-managed repositories you can read. |
| **Personal** at `/-/repositories/personal` | Your account namespace. Creation and import use the same namespace. |
| `/-/users/{actor}/repositories` | Readable repositories in that user's namespace. |
| **Your organizations** | Memberships and invitations, including organizations with no repositories. |

The repository header links to the organization when accessible.
**Star** saves a per-account choice and count across reloads. Use **Watch**
to subscribe to topics and releases. **Fork** opens the destination picker.
These controls also appear in local mode.

### Create or import

- Open `/-/repositories/new` or `/-/new`. Select Personal or an eligible
  organization. **Settings → Member privileges** limits visibility choices.
- Open `/-/repositories/import` or `/-/import`. The job saves visibility and
  property selections. Another owner can resume from a shared link.
- Verify organization ownership before import. An unavailable check blocks
  creation. See [import recovery](recovery.md#repository-creation-imports-and-forks).

### Repository settings

| Location | Action |
| --- | --- |
| **General → Danger Zone** | Owners change visibility. Administrators can check deletion eligibility. |
| Organization **Deleted repositories** | Owners can restore eligible repositories for 90 days. |
| **Security** at `/<owner>/<repo>/settings/security` | Readers can inspect uploaded SARIF reports. Administration stays restricted. CI or external tools run scans. |

For private forks, organization owners enable **Member privileges**, then
repository admins enable **General → Forking**. Readers can choose **Personal**
while both allow it. Owners can also fork into the organization.

Personal private forks inherit source access and rules. Removing a member
retires their forks. An accepted restoration invitation may restore eligible forks.

## People and teams

Open `/-/organizations/{name-slug}--{uuid}`. The private management CLI
bootstraps the first owner. Browser routes grant no authority.

| In **People** | Action |
| --- | --- |
| **Invitations** | Invite by public username or search pending and past offers. Recipients use **Notifications → Organization invitations** or the `/invitation` link. Email requires a verified address and opt-in. |
| **Members** | Filter by name, role or visible team. Removal revokes direct grants. Conversion to outside collaborator keeps direct and team-derived repository grants while ending memberships. |
| **Outside collaborators** | Expand roles, edit direct grants or invite a public profile. **Remove from all repositories** reviews and revokes direct grants. Recover submitted changes after reload. |

Within 90 days of removal or conversion, choose **Restore previous access**
to restore the former role and eligible team and direct grants on acceptance.
**Start fresh** discards archived grants and lets you choose a role.

### Team inheritance

- Choose a parent for visible teams. Confirm moves in **Team → Settings**.
  **Child teams** shows one level. Members and repositories mark inherited access.
- If you maintain only one side, request a move in Settings or Child teams.
  Review or withdraw under **Teams → Team requests**. Inheritance changes on approval.
  **Notifications → Team requests** spans organizations.
- **Repositories** lists readable team grants, including inherited forks.
  Owners use **Manage team access** or grant from the team list. Reload after
  conflicts because person and team edits share a catalog revision.
- Check membership sources in People. Owners can retain a manual membership
  when a provider group drops a member. See [identity group changes](recovery.md#identity-groups).

## Pick a project scope

Suppose two repositories share a release date. Use one organization project
to track both. Keep a board for a single repository's backlog in that repository.

```text
Organization: tools
├─ Release plan (shared project)
│  ├─ cli issue #12
│  └─ web pull request #7
├─ cli repository
│  └─ CLI backlog (repository project)
└─ web repository
```

Linking `cli` to the release plan keeps its backlog in place. A reader with
project access still needs access to `web` to see the pull request.

## Plan work

Planning status stays separate from closing an issue or merging a pull request.
Both scopes offer typed fields and saved table, board and roadmap views.

| | Repository project | Shared organization project |
| --- | --- | --- |
| Open | Repository **Projects** | `/-/organizations/{uuid}/projects` |
| Create | Requires Write | Current organization members |
| Plan | Templates, README, archive, sub-issues | Brief, delivery status, health, lead, dates and linked repositories |
| Filter | Title, status, priority, state | Repository, status, priority |
| Browser coverage | [Repository](../tests/browser/projects.e2e.ts) | [Workspace](../tests/browser/project-workspaces.e2e.ts) |

**Settings → Views** saves a default priority. Override it in the workspace.
**Reset filters** clears current choices. Reopening the view restores defaults.

### Repository projects

Link work from issue or pull request metadata. Create, link or reparent
sub-issues in the conversation and track completion. Drag board cards or use
the item editor. Narrow tables stack labeled fields.

Draft conversion creates an issue and replaces the draft atomically.
Pages show exact counts with bounded pagination. Read-only grants and
archival still restrict edits. Prepare existing Cells with
[`cells prepare-projects`](../../../crates/crab-server/CELLAR.md).

### Shared projects

1. In **Linked projects**, find an active project in the same organization.
   Editors can link it. Existing repository projects stay separate.
2. Administrators can set a **Default repository** under **Repositories → Manage**.
   Issue drafts preselect it when writable. Choose any writable linked repository.
3. Link existing work, create an issue or choose **Convert to issue** on a
   draft note. Conversion preserves planning fields and item identity.

Transferred issues open at their current location. Filters count them at
the published destination. Adding one again keeps its placement and history.
Readers need access along the transfer path.

### Project access

Owners configure **Settings → Project policy**. Administrators inherit the
default or set a base role and individual, team or outside grants in **Manage access**.

- Owners and the creator in their original membership retain administration.
- Outside collaborators require direct repository access and see only
  explicitly shared projects.
- Team **Projects** shows readable explicit grants. Organization owners and
  team maintainers with Project Admin can **Link a project** to grant team Read
  at the current project revision.
- Recheck organization and source access after loading details. Redact
  inaccessible work and history. Bind references to repository UUIDs.

[Projects](../src/features/projects/) owns shared views, settings and forms.
[Workspace](../src/features/projects/workspace/) owns the organization library
and source editors. Keep editors mounted during refresh. Wait for the
confirmed version before writing again.

Keep filters available during loading and errors. Reset stale cursors to the
first page with filters intact. See [server contracts](../../../crates/crab-server/docs/projects.md)
and [submission recovery](recovery.md#team-project-and-access-changes).

[Back to the UI README](../README.md)
