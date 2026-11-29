import type { Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import { emptyIssueTemplates } from "./fixtures";
import type { CreationSelection } from "@/components/discussion/create/metadata";
import { blankItem, type Project } from "@/features/projects/model";

interface Input {
  request_id: string;
  title: string;
  body: string;
  draft?: boolean;
  metadata: CreationSelection;
}
export async function mockDiscussionCreation(
  page: Page,
  kind: "issues" | "pulls",
  failures: "lost" | "rejected" | "none",
) {
  const base = await mockPullRequest(page);
  const writes: Input[] = [];
  let created: Input | undefined;
  let effects = 0;
  let typeId: string | null = null;
  const typeWrites: unknown[] = [];
  const projectWrites: unknown[] = [];
  const project: Project = {
    id: "00000000-0000-4000-8000-000000000020",
    version: 1,
    archived: false,
    created_at: 1,
    updated_at: 1,
    definition: {
      name: "Release planning",
      description: "Plan the release",
      readme: "",
      statuses: ["Todo", "Done"],
      fields: [],
      views: [],
      is_template: false,
    },
  };
  const issueType = {
    id: "00000000-0000-4000-8000-000000000030",
    name: "Bug",
    color: "red",
    description: "A defect",
  };
  const label = {
    id: 1,
    name: "bug",
    color: "1d76db",
    description: "Confirmed defect",
    version: 1,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
  };
  const person = {
    id: "00000000-0000-4000-8000-000000000001",
    name: "Local operator",
    profile: null,
  };
  const milestone = {
    number: 1,
    title: "Release",
    description: "",
    state: "open",
    due_on: null,
    author: "Alice",
    open_count: 1,
    closed_count: 0,
    version: 1,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
    closed_at: null,
  };
  const detail = () => ({
    ...base.pull(),
    number: 2,
    title: created!.title,
    body: created!.body,
    draft: created!.draft ?? false,
    version: 1,
    can_label: true,
    can_assign: true,
    can_close: true,
    labels: created!.metadata.label_ids.length ? [label] : [],
    assignees: created!.metadata.assignee_ids.length ? [person] : [],
    issue_type_version: typeId ? 1 : 0,
    issue_type: typeId ? issueType : null,
    issue_types: [issueType],
  });
  await page.route("**/api/repos/team/project/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const root = "/api/repos/team/project/";
    if (url.pathname === root + "issues/templates")
      return route.fulfill({ json: emptyIssueTemplates });
    if (url.pathname === root + "assignees")
      return route.fulfill({ json: { items: [person], can_manage: true } });
    if (url.pathname === root + "labels")
      return route.fulfill({ json: { items: [label], can_manage: true } });
    if (url.pathname === root + "discussion-search/issue-types")
      return route.fulfill({
        json: {
          items: [
            {
              id: issueType.id,
              title: issueType.name,
              description: issueType.description,
            },
          ],
          truncated: false,
        },
      });
    if (url.pathname === root + "projects")
      return route.fulfill({
        json: { items: [project], next: null, can_manage: true },
      });
    if (url.pathname === root + "issues/2/type") {
      const input = request.postDataJSON();
      typeWrites.push(input);
      typeId = input.type_id;
      return route.fulfill({ json: { version: 1 } });
    }
    if (url.pathname === root + "projects/commands") {
      const input = request.postDataJSON();
      projectWrites.push(input);
      return route.fulfill({
        json: { outcome: "applied", project: project.id, version: 1 },
      });
    }
    if (url.pathname === root + "issues/2/projects")
      return route.fulfill({
        json: {
          items: projectWrites.length
            ? [
                {
                  project,
                  item: {
                    ...blankItem("Todo"),
                    subject: { kind: "issue", number: 2 },
                  },
                },
              ]
            : [],
          can_manage: true,
        },
      });
    if (url.pathname === root + "discussion-search/milestones")
      return route.fulfill({ json: { items: [milestone], truncated: false } });
    if (url.pathname === root + "milestones/1")
      return route.fulfill({ json: { milestone, can_manage: true } });
    if (url.pathname === root + "milestones/1/items")
      return route.fulfill({ json: { items: [], next: null } });
    if (url.pathname === root + kind && request.method() === "POST") {
      const input = request.postDataJSON() as Input;
      writes.push(input);
      if (failures === "rejected" && writes.length === 1)
        return route.fulfill({
          status: 400,
          headers: { "X-Crab-Write-Outcome": "rejected" },
          json: {
            error: {
              code: "creation_rejected",
              message: "An initial label is no longer available",
            },
          },
        });
      if (!created) {
        created = input;
        effects++;
      }
      if (failures === "lost" && writes.length === 1)
        return route.abort("failed");
      if (failures === "lost" && writes.length === 2)
        return route.fulfill({
          status: 403,
          json: {
            error: {
              code: "forbidden",
              message: "Current context is unavailable",
            },
          },
        });
      return route.fulfill({ status: 201, json: detail() });
    }
    if (url.pathname === root + kind + "/2")
      return route.fulfill({ json: detail() });
    if (url.pathname === root + kind + "/2/milestone")
      return route.fulfill({
        json: {
          milestone: created!.metadata.milestone ? milestone : null,
          version: 1,
          can_manage: true,
        },
      });
    return route.fallback();
  });
  return {
    writes,
    effects: () => effects,
    typeWrites,
    projectWrites,
    project,
    issueType,
  };
}
