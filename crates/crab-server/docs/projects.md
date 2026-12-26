# Projects

| Repository task | Access |
| --- | --- |
| View projects | Read |
| Manage projects | Write |
| Organize sub-issues | Triage |

See [shared projects](#shared-projects) for work spanning repositories.

## Repository projects

Open `/{owner}/{name}/projects` to create a project from Team planning, Kanban,
Feature release, Bug tracker, Iterative development, Product launch, Roadmap,
Team retrospective, or a blank Table/Board template. Existing repository ACLs
apply: Read to view, Write to manage. Projects use native Cellar persistence.

Projects support saved table/board/roadmap views, validated custom fields,
workflow status/priority/dates, draft notes, current issue/PR references and links,
settings/README, archival and reusable repository templates. Repository Triage
access allows creating and linking sub-issues, changing or removing their parent,
and reordering siblings with the issue page's move buttons.

[Issue trees](../../../packages/ui/docs/collaboration.md#browse-an-issue-hierarchy)
use the same repository relationships. Issue search returns the parent number
and direct child progress with each result. The hierarchy endpoint returns
the parent, earlier ancestors in root-first order and the numbers of children
on the page that can expand. Each expansion reads one more level.

Completion progress updates as children close or reopen.
Creating/converting a project draft into an issue and assigning a parent are
atomic. Workflow status does not close issues or merge PRs automatically.

Both project scopes can filter item pages by priority. In the UI, **Settings**
→ **Views** saves a default priority for a table, board or roadmap view.
Matching item totals include the entire filtered result before pagination.

For an existing repository, update peers and explicitly run:

```sh
crab-server --config server.toml cells prepare-projects --owner OWNER --name NAME
```

See `CELLAR.md` for schema ownership, command recovery, bounds and access rules.

## Shared projects

Open an organization's Projects tab or
`/-/organizations/ORGANIZATION_UUID/projects` to plan across multiple repositories.
Members create projects; their creator and organization owners manage planning.
Link accessible repositories, add their current issues/PRs, and organize draft
notes with statuses, priorities, dates, custom fields and saved views. The
overview contains a project brief, lead, delivery status/health and timeframe.

Repository permissions remain independent. Shared readers without source access
see redacted items; linking a repository grants no access to it and never moves
or copies its issues. Existing repository projects retain their own ACL/model.

Fresh organization bootstrap prepares shared projects. Existing organizations
require `cells prepare-organization-projects --organization UUID --actor OWNER_UUID`
through the private mTLS listener after updating all peers; prepare teams first
when upgrading an organization that predates team authority. See `CELLAR.md`.

Both project scopes use independent item revisions: new items start with
`version: 0`; edits/removals carry the row's `version`. Collection revisions
still protect pagination and project settings. A same-item conflict retains the
browser draft and offers a saved-value comparison before an explicit retry.

The History view records actor, time, collection revision and changed fields.
`GET .../projects/{id}/history` reads newest first; `before=REVISION` reads older
entries and `after=REVISION` reads forward for workers, ten per page. Repository
access and organization membership still apply; restricted source references
and private identity claims are not returned.

Existing project Cells require the preparation commands above for item revision
format 2, even when the original project tables already exist. Preparation
resumes in bounded frames and does not invent history for earlier edits. Deploy
all peers and the embedded UI together.

Unconfirmed submissions are checkpointed before sending in account-bound,
per-tab session storage. Reload offers recovery with the original UUID, route
and payload; another account cannot replay it. Storage failure prevents a new
write. Closing the tab clears this browser checkpoint; permanent server decisions
remain available to an identical request.

Unsubmitted item, creation, settings
and planning-property drafts retain their fields and captured revisions in the
same account's tab session. Resume, export or discard them from the project
workspace. A confirmed applied result clears only its matching draft; a rejected
or cancelled submission retains it. Storage failures preserve the current form
and expose retry actions before any new submission.
