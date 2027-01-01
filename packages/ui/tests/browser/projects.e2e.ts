import { test, expect, type Page } from "@playwright/test";
import { pickDate } from "./date-picker";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
const repo = {
  id: "00000000-0000-4000-8000-000000000099",
  owner: "team",
  name: "project",
  description: "",
  access: "write",
  archived: false,
  can_admin: true,
  archive_version: 0,
  protection_version: 0,
};
const views = [
  {
    id: "00000000-0000-4000-8000-000000000001",
    name: "Table",
    layout: "table",
    query: "",
    status: null,
    hide_closed: false,
  },
  {
    id: "00000000-0000-4000-8000-000000000002",
    name: "Board",
    layout: "board",
    query: "",
    status: null,
    hide_closed: false,
  },
  {
    id: "00000000-0000-4000-8000-000000000003",
    name: "Roadmap",
    layout: "roadmap",
    query: "",
    status: null,
    hide_closed: false,
  },
];
const definition = {
  name: "Team planning",
  description: "Plan work together",
  readme: "",
  statuses: ["Todo", "In progress", "Done"],
  fields: [],
  views,
  is_template: false,
};
async function setup(page: Page) {
  await page.clock.setFixedTime(new Date("2026-10-23T12:00:00Z"));
  const projects = new Map<
    string,
    {
      id: string;
      definition: typeof definition;
      version: number;
      archived: boolean;
      created_at: number;
      updated_at: number;
    }
  >();
  type Entry = {
    id: string;
    subject: { kind: "issue" | "pull"; number: number } | null;
    title: string;
    body: string;
    status: string;
    priority: number;
    start: string | null;
    end: string | null;
    values: Record<string, string>;
  };
  const items = new Map<string, Entry[]>();
  const revisions = new Map<string, number>();
  const decisions = new Map<string, object>();
  const submissions: { request_id: string; command: object }[] = [];
  let lose = false;
  let reject = false;
  let writable = true;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          user: { issuer: "test", subject: "alice", name: "Alice" },
          csrf: "test-csrf",
        },
      });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [repo] } });
    const root = "/api/repos/team/project/projects";
    if (path === `${root}/templates`)
      return route.fulfill({
        json: {
          items: [
            {
              id: "team-planning",
              description: "Plan work together",
              definition,
            },
          ],
        },
      });
    if (path === `${root}/candidates`)
      return route.fulfill({
        json: {
          items: [
            {
              subject: { kind: "issue", number: 1 },
              title: "Ship project management",
              state: "open",
            },
            {
              subject: { kind: "pull", number: 2 },
              title: "Implement workspace",
              state: "open",
            },
          ],
        },
      });
    if (path === root) {
      const archivedFilter = url.searchParams.get("archived") === "true";
      const templatesFilter = url.searchParams.get("templates") === "true";
      const list = [...projects.values()].filter(
        (entry) =>
          entry.archived === archivedFilter &&
          (!templatesFilter || entry.definition.is_template),
      );
      return route.fulfill({
        json: {
          items: list,
          next: null,
          can_manage: writable,
        },
      });
    }
    if (path === `${root}/commands` || path === `${root}/cancel`) {
      const body = request.postDataJSON() as {
        request_id: string;
        command: {
          kind: string;
          id: string;
          project: string;
          source?: string;
          name: string;
          version: number;
          item: Entry;
          definition: typeof definition;
          archived: boolean;
        };
      };
      submissions.push(body);
      expect(request.headers()["x-csrf-token"]).toBe("test-csrf");
      expect(request.headers()["x-crab-repository-id"]).toBe(repo.id);
      if (reject) {
        reject = false;
        return route.fulfill({
          status: 413,
          headers: { "X-Crab-Write-Outcome": "rejected" },
          json: { error: { message: "Project input is too large" } },
        });
      }
      const saved = decisions.get(body.request_id);
      if (saved) return route.fulfill({ json: saved });
      const command = body.command;
      let id = command.project;
      if (command.kind === "create") {
        id = command.id;
        projects.set(id, {
          id,
          definition: { ...definition, name: command.name },
          version: 1,
          archived: false,
          created_at: 1700000000000,
          updated_at: 1700000000000,
        });
        items.set(id, []);
      } else if (command.kind === "copy" && command.source) {
        const source = projects.get(command.source)!;
        id = command.id;
        projects.set(id, {
          id,
          definition: {
            ...source.definition,
            name: command.name,
            is_template: false,
          },
          version: 1,
          archived: false,
          created_at: 1700000000001,
          updated_at: 1700000000001,
        });
        items.set(id, []);
      } else {
        const project = projects.get(id)!;
        if (command.kind === "item")
          expect(command.version).toBe(revisions.get(command.item.id) ?? 0);
        else expect(project.version).toBe(command.version);
        project.version++;
        if (command.kind === "edit") {
          project.definition = command.definition;
          project.archived = command.archived;
        }
        if (command.kind === "item") {
          revisions.set(command.item.id, command.version + 1);
          const current = items.get(id)!;
          const index = current.findIndex(
            (item) => item.id === command.item.id,
          );
          if (index < 0) current.push(command.item);
          else current[index] = command.item;
        }
      }
      const result = {
        outcome: "applied",
        project: id,
        version: projects.get(id)!.version,
      };
      decisions.set(body.request_id, result);
      if (lose) {
        lose = false;
        return route.abort("failed");
      }
      return route.fulfill({ json: result });
    }
    const match = new RegExp(`${root}/([^/]+)(/items)?$`).exec(path);
    if (match) {
      const project = projects.get(match[1])!;
      if (!match[2])
        return route.fulfill({ json: { project, can_manage: writable } });
      const entries = items
        .get(project.id)!
        .filter(
          (item) =>
            !url.searchParams.has("item") ||
            item.id === url.searchParams.get("item"),
        );
      const counts: Record<string, number> = {};
      for (const item of entries)
        counts[item.status] = (counts[item.status] ?? 0) + 1;
      return route.fulfill({
        json: {
          can_manage: writable,
          page: {
            project,
            revision: project.version,
            total: entries.length,
            counts,
            next: null,
            items: entries.map((item) => ({
              version: revisions.get(item.id),
              blocked: item.subject?.kind === "issue",
              item,
              work: item.subject
                ? {
                    subject: item.subject,
                    title:
                      item.subject.kind === "issue"
                        ? "Ship project management"
                        : "Implement workspace",
                    state: "open",
                  }
                : null,
              assignees: [],
              parent: null,
              progress:
                item.subject?.kind === "issue" ? { total: 2, closed: 1 } : null,
              links:
                item.subject?.kind === "issue"
                  ? [
                      {
                        subject: { kind: "pull", number: 2 },
                        title: "Implement workspace",
                        state: "open",
                      },
                    ]
                  : [],
              more_links: false,
            })),
          },
        },
      });
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: `Unexpected API ${path}` } },
    });
  });
  return {
    submissions,
    rejectNext: () => {
      reject = true;
    },
    loseNext: () => {
      lose = true;
    },
    readOnly: () => {
      writable = false;
    },
  };
}
async function create(page: Page) {
  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await page
    .getByLabel("Project name", { exact: true })
    .fill("Release planning");
  await page
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Release planning", exact: true }),
  ).toBeVisible();
}
test("templates, linked issue and PR items, board moves, roadmap dates, saved settings and responsive views", async ({
  page,
}) => {
  await setup(page);
  await create(page);
  await expect(page.getByRole("tablist").getByRole("tab")).toHaveText([
    "Table",
    "Board",
    "Roadmap",
    "History",
  ]);
  await page.getByRole("button", { name: "Add item", exact: true }).click();
  await page.getByLabel("Add", { exact: true }).click();
  await page
    .getByRole("option", {
      name: "Existing issue or pull request",
      exact: true,
    })
    .click();
  await page
    .getByRole("button", { name: "Ship project management #1" })
    .click();
  await page
    .getByRole("button", { name: "Add to project", exact: true })
    .click();
  await expect(
    page.getByRole("link", { name: "Ship project management", exact: true }),
  ).toBeVisible();
  await expect(page.getByText("1/2", { exact: true })).toBeVisible();
  const blocked = page.getByText("Blocked", { exact: true });
  await expect(blocked).toBeVisible();
  await page.getByLabel("Status for Ship project management").click();
  await page.getByRole("option", { name: "In progress", exact: true }).click();
  await expect(
    page.getByLabel("Status for Ship project management"),
  ).toHaveText("In progress");
  await page.getByRole("tab", { name: "Board", exact: true }).click();
  await expect(
    page
      .locator(".project-board-column")
      .filter({
        has: page.getByRole("heading", { name: "In progress", exact: true }),
      })
      .getByRole("link", { name: "Ship project management", exact: true }),
  ).toBeVisible();
  await expect(blocked).toBeVisible();
  await page.getByRole("button", { name: "Column limit for Done" }).click();
  const limit = page.getByRole("dialog", { name: "Column limit for Done" });
  await expect(
    limit.getByRole("spinbutton", { name: "Item limit" }),
  ).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(limit).toBeHidden();
  await page
    .getByRole("button", { name: "Edit Ship project management", exact: true })
    .click();
  await pickDate(page, "Start date", "2026-10-01");
  await pickDate(page, "Target date", "2026-10-31");
  await page.getByRole("button", { name: "Save item", exact: true }).click();
  await page.getByRole("tab", { name: "Roadmap", exact: true }).click();
  await expect(
    page.getByRole("table", { name: "Project roadmap" }),
  ).toBeVisible();
  await expect(blocked).toBeVisible();
  await expect(
    page.getByRole("button", { name: /Schedule Ship project management/ }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByLabel("Make available as a project template").check();
  await page
    .getByRole("button", { name: "Save project settings", exact: true })
    .click();
  // Reloading before the save is acknowledged leaves a pending command
  // and makes the project read-only until the user resolves it.
  await expect(
    page.getByRole("dialog", { name: "Project settings" }),
  ).toBeHidden();
  await page.reload();
  await expect(page.getByText("Template", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Release planning", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await expect(
    page.getByLabel("Make available as a project template"),
  ).toBeChecked();
  await page.keyboard.press("Escape");
  await page.setViewportSize({ width: 390, height: 844 });
  await selectDarkTheme(page);
  await page.getByRole("tab", { name: "Table", exact: true }).click();
  const items = page.getByRole("table", { name: "Project items" });
  const status = items.getByLabel("Status for Ship project management");
  await expect(status).toBeInViewport();
  await status.click();
  await page.getByRole("option", { name: "Done", exact: true }).click();
  await expect(status).toHaveText("Done");
  await expectNoAccessibilityViolations(page);
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
});
test("an uncertain command retains its UUID and payload across reload and navigation without duplicate projects", async ({
  page,
}) => {
  const fixture = await setup(page);
  fixture.loseNext();
  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await page.getByLabel("Project name", { exact: true }).fill("Recover me");
  await page
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  await expect(page.getByRole("dialog").getByRole("alert")).toBeVisible();
  await page.reload();
  await expect(
    page.getByRole("button", { name: "Retry submission", exact: true }),
  ).toBeVisible();
  await page.evaluate(() => {
    history.pushState(null, "", "/team/project/issues");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  // The open form is allowed to unmount; the account/repository-bound intent lives above routing.
  await page
    .getByRole("button", { name: "Retry submission", exact: true })
    .click();
  await expect(
    page.getByText("Project submission", { exact: true }),
  ).toHaveCount(0);
  expect(fixture.submissions).toHaveLength(2);
  expect(fixture.submissions[1]).toEqual(fixture.submissions[0]);
  await page.goto("/team/project/projects");
  await expect(
    page.getByRole("link", { name: "Recover me", exact: true }),
  ).toHaveCount(1);
});

test("a failed creation can be recovered from inside its modal", async ({
  page,
}) => {
  const fixture = await setup(page);
  fixture.loseNext();
  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await page
    .getByLabel("Project name", { exact: true })
    .fill("Recovered from dialog");
  await page
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("alert")).toBeVisible();
  await dialog
    .getByRole("button", { name: "Retry submission", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Recovered from dialog", exact: true }),
  ).toBeVisible();
  expect(fixture.submissions[1]).toEqual(fixture.submissions[0]);
});
test("editing a draft keeps it a draft and read-only users have no project writes", async ({
  page,
}) => {
  const fixture = await setup(page);
  await create(page);
  await page.getByRole("button", { name: "Add item", exact: true }).click();
  await page.getByLabel("Add", { exact: true }).click();
  await page.getByRole("option", { name: "Draft note", exact: true }).click();
  await page.getByLabel("Title", { exact: true }).fill("Explore an idea");
  await page
    .getByRole("button", { name: "Add to project", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Edit Explore an idea", exact: true })
    .click();
  await page.getByLabel("Description", { exact: true }).fill("Notes to keep");
  await page.getByRole("button", { name: "Save item", exact: true }).click();
  await expect(page.getByText("Draft note", { exact: true })).toBeVisible();
  expect(fixture.submissions.at(-1)?.command).toMatchObject({
    kind: "item",
    item: { subject: null, body: "Notes to keep" },
  });
  fixture.readOnly();
  await page.reload();
  await expect(
    page.getByText("Explore an idea", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Add item", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Settings", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("combobox", { name: "Status for Explore an idea" }),
  ).toHaveCount(0);
});

test("repository item and settings drafts restore through reload with their original fields", async ({
  page,
}) => {
  const state = await setup(page);
  await create(page);
  await page.getByRole("button", { name: "Add item", exact: true }).click();
  await page.getByLabel("Add", { exact: true }).click();
  await page.getByRole("option", { name: "Draft note", exact: true }).click();
  await page
    .getByLabel("Title", { exact: true })
    .fill("Unsubmitted repository task");
  await page
    .getByLabel("Description", { exact: true })
    .fill("Preserve the full draft body.");
  await page.reload();
  await page
    .getByRole("button", { name: "Resume item draft", exact: true })
    .click();
  await expect(page.getByLabel("Title", { exact: true })).toHaveValue(
    "Unsubmitted repository task",
  );
  await expect(page.getByLabel("Description", { exact: true })).toHaveValue(
    "Preserve the full draft body.",
  );
  await page
    .getByRole("button", { name: "Add to project", exact: true })
    .click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(state.submissions.at(-1)?.command).toMatchObject({
    kind: "item",
    version: 0,
    item: { subject: null, body: "Preserve the full draft body." },
  });
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page
    .getByLabel("Project README", { exact: true })
    .fill("# Unfinished project brief\n\nKeep the original revision.");
  await page.reload();
  await page
    .getByRole("button", { name: "Resume settings draft", exact: true })
    .click();
  await expect(page.getByLabel("Project README", { exact: true })).toHaveValue(
    "# Unfinished project brief\n\nKeep the original revision.",
  );
});

test("a proven input rejection releases the form so it can be corrected", async ({
  page,
}) => {
  const fixture = await setup(page);
  fixture.rejectNext();
  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await page.getByLabel("Project name", { exact: true }).fill("Rejected input");
  await page
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  await expect(page.getByRole("dialog").getByRole("alert")).toHaveText(
    "Project input is too large",
  );
  await expect(
    page
      .getByRole("dialog")
      .getByRole("button", { name: "Retry submission", exact: true }),
  ).toHaveCount(0);
  await page
    .getByLabel("Project name", { exact: true })
    .fill("Corrected input");
  await page
    .getByRole("button", { name: "Create project", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Corrected input", exact: true }),
  ).toBeVisible();
  expect(fixture.submissions[1].request_id).not.toBe(
    fixture.submissions[0].request_id,
  );
});

test("project creation modal renders distinct layout and field previews in light and dark themes", async ({
  page,
}) => {
  await setup(page);
  await page.route("**/api/repos/team/project/projects/templates*", (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: "table",
            description: "Start with a flexible list of work.",
            definition: {
              ...definition,
              name: "Table",
              statuses: ["Todo", "In progress", "Done"],
              fields: [],
              views: [{ ...views[0], name: "Table", layout: "table" }],
            },
          },
          {
            id: "board",
            description: "Move work through a visual workflow.",
            definition: {
              ...definition,
              name: "Board",
              statuses: ["Todo", "In progress", "Done"],
              fields: [],
              views: [{ ...views[1], name: "Board", layout: "board" }],
            },
          },
          {
            id: "roadmap",
            description: "Plan work over time with start and target dates.",
            definition: {
              ...definition,
              name: "Roadmap",
              statuses: ["Planned", "In progress", "Shipped"],
              fields: [],
              views: [{ ...views[2], name: "Roadmap", layout: "roadmap" }],
            },
          },
          {
            id: "team-planning",
            description: "Prioritize your backlog and plan the next cycle.",
            definition: {
              ...definition,
              name: "Team planning",
              statuses: ["Backlog", "Ready", "In progress", "Done"],
              fields: [
                { id: "cycle", name: "Cycle", definition: { kind: "text" } },
                {
                  id: "estimate",
                  name: "Estimate",
                  definition: { kind: "number" },
                },
              ],
              views: [{ ...views[0], name: "Team planning", layout: "table" }],
            },
          },
          {
            id: "bug-tracker",
            description: "Triage, prioritize, and resolve reported problems.",
            definition: {
              ...definition,
              name: "Bug tracker",
              statuses: [
                "Triage",
                "Confirmed",
                "In progress",
                "Fixed",
                "Won't fix",
              ],
              fields: [
                {
                  id: "severity",
                  name: "Severity",
                  definition: {
                    kind: "select",
                    options: ["Critical", "High", "Medium", "Low"],
                  },
                },
              ],
              views: [{ ...views[1], name: "Bug tracker", layout: "board" }],
            },
          },
        ],
      },
    }),
  );

  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Create a project" });
  await expect(dialog).toBeVisible();

  await expect(dialog.locator('[data-preview-layout="table"]')).toHaveCount(2);
  await expect(dialog.locator('[data-preview-layout="board"]')).toHaveCount(2);
  await expect(dialog.locator('[data-preview-layout="roadmap"]')).toHaveCount(
    1,
  );

  const teamPlanningCard = dialog.locator(".project-template-choice", {
    hasText: "Team planning",
  });
  await expect(teamPlanningCard).toContainText("Cycle");
  await expect(teamPlanningCard).toContainText("Estimate");

  const bugTrackerCard = dialog.locator(".project-template-choice", {
    hasText: "Bug tracker",
  });
  await expect(bugTrackerCard).toContainText("Severity");
  await expect(bugTrackerCard).toContainText("+2 more lanes");

  await expectNoAccessibilityViolations(page);
  await dialog.getByRole("button", { name: "Close", exact: true }).click();
  await selectDarkTheme(page);
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await expect(dialog).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

for (const kind of ["create", "settings", "item"] as const)
  test(`root exports an unsubmitted project ${kind} draft after repository replacement`, async ({
    page,
  }) => {
    await setup(page);
    if (kind === "create") {
      await page.goto("/team/project/projects");
      await page
        .getByRole("button", { name: "New project", exact: true })
        .click();
      await page
        .getByLabel("Project name", { exact: true })
        .fill("Retained project text");
    } else {
      await create(page);
      await page
        .getByRole("button", {
          name: kind === "settings" ? "Settings" : "Add item",
          exact: true,
        })
        .click();
      if (kind === "settings")
        await page
          .getByLabel("Project README", { exact: true })
          .fill("# Retained settings");
      else {
        await page.getByLabel("Add", { exact: true }).click();
        await page
          .getByRole("option", { name: "Draft note", exact: true })
          .click();
        await page
          .getByLabel("Title", { exact: true })
          .fill("Retained item text");
      }
    }
    const records = await page.evaluate(() =>
      Object.entries(sessionStorage).filter(([key]) =>
        key.startsWith("crab.projects.draft.v1:"),
      ),
    );
    expect(records).toHaveLength(1);
    await page.route("**/api/repos**", (route) =>
      new URL(route.request().url()).pathname === "/api/repos"
        ? route.fulfill({
            json: {
              repositories: [
                { ...repo, id: "00000000-0000-4000-8000-000000000098" },
              ],
            },
          })
        : route.fulfill({
            status: 403,
            json: { error: { message: "Access removed" } },
          }),
    );
    await page.reload();
    await expect(
      page
        .locator("main")
        .getByRole("region", { name: "Saved project drafts" }),
    ).toHaveCount(0);
    await page.getByRole("button", { name: /Saved project drafts/ }).click();
    const recovery = page.getByRole("region", { name: "Saved project drafts" });
    await expect(
      recovery.getByRole("link", { name: "Export saved draft" }),
    ).toHaveAttribute(
      "href",
      `data:application/json;charset=utf-8,${encodeURIComponent(records[0][1])}`,
    );
    await expect(
      recovery.getByRole("link", { name: "Open saved draft" }),
    ).toHaveCount(0);
    await page.route("**/api/session", (route) =>
      route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "csrf",
          user: { issuer: "test", subject: "bob", name: "Bob" },
        },
      }),
    );
    await page.reload();
    await expect(
      page.getByRole("button", { name: /Saved project drafts/ }),
    ).toHaveCount(0);
    await page.unroute("**/api/session");
    await page.reload();
    await page.getByRole("button", { name: /Saved project drafts/ }).click();
    await expect(
      recovery.getByRole("link", { name: "Export saved draft" }),
    ).toBeVisible();
    await recovery.getByRole("button", { name: "Discard saved draft" }).click();
    expect(
      await page.evaluate((key) => sessionStorage.getItem(key), records[0][0]),
    ).toBeNull();
  });

test("unsupported project key suffixes remain raw exports without resume links", async ({
  page,
}) => {
  await setup(page);
  await page.goto("/team/project/projects");
  await page.getByRole("button", { name: "New project", exact: true }).click();
  await page
    .getByLabel("Project name", { exact: true })
    .fill("Exact draft identity");
  const record = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([key]) =>
        key.startsWith("crab.projects.draft.v1:"),
      )!,
  );
  await page.evaluate(([key, content]) => {
    sessionStorage.setItem(`${key}:`, content);
    sessionStorage.setItem(`${key}::`, content);
  }, record);
  await page.goto("/team/project/branches");
  await expect(
    page.locator("main").getByRole("region", { name: "Saved project drafts" }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: /Saved project drafts/ }).click();
  const recovery = page.getByRole("region", { name: "Saved project drafts" });
  await expect(
    recovery.getByRole("link", { name: "Export saved draft" }),
  ).toHaveCount(3);
  await expect(
    recovery.getByRole("link", { name: "Open saved draft" }),
  ).toHaveCount(1);
  await expect(
    recovery.getByText("Unreadable project draft", { exact: true }),
  ).toHaveCount(2);
  const retained = await page.evaluate(
    (key) => [
      sessionStorage.getItem(`${key}:`),
      sessionStorage.getItem(`${key}::`),
    ],
    record[0],
  );
  expect(retained).toEqual([record[1], record[1]]);
});

test("GitHub-style projects index sidebar, filters, row actions, inline views and details panel work across themes and mobile", async ({
  page,
}) => {
  await setup(page);
  await page.goto("/team/project/projects");
  const sidebar = page.getByRole("complementary", { name: "Issue navigation" });
  await expect(sidebar).toBeVisible();
  await expect(
    sidebar.getByRole("link", { name: "Projects", exact: true }),
  ).toHaveAttribute("aria-current", "page");

  await create(page);
  await expect(sidebar).toHaveCount(0);

  // Open details side pane and check workflow progress + accessible contrast
  await page.getByRole("button", { name: "Project details" }).click();
  await expect(
    page.getByRole("complementary", { name: "Project overview and insights" }),
  ).toBeVisible();
  await expect(
    page.getByRole("region", { name: "Workflow progress" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);

  // Create a view inline via "+ New view" and save filter changes directly on the view
  await page.getByRole("button", { name: "New view" }).click();
  await page.getByRole("menuitem", { name: "Board" }).click();
  await expect(page.getByRole("tablist").getByRole("tab")).toHaveText([
    "Table",
    "Board",
    "Roadmap",
    "Board 2",
    "History",
  ]);
  await page.getByRole("combobox", { name: "Filter by status" }).click();
  await page.getByRole("option", { name: "In progress", exact: true }).click();
  await page.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Save changes", exact: true }),
  ).toHaveCount(0);

  // Return to repository projects index and exercise search, row menu, Open/Closed, Make a copy, Templates
  await page.goto("/team/project/projects");
  await expectNoAccessibilityViolations(page);
  await page
    .getByRole("searchbox", { name: "Search projects by name" })
    .fill("Nonexistent");
  await expect(page.getByText("No matching projects")).toBeVisible();
  await page.getByRole("button", { name: "Clear search", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Release planning", exact: true }),
  ).toBeVisible();

  // Close project via row actions menu and verify Closed state nav
  await page
    .getByRole("button", { name: "Project actions for Release planning" })
    .click();
  await page.getByRole("menuitem", { name: "Close project" }).click();
  await page.getByRole("link", { name: /Closed/ }).click();
  await expect(
    page.getByRole("link", { name: "Release planning", exact: true }),
  ).toBeVisible();

  // Reopen via row actions menu, then copy the project
  await page
    .getByRole("button", { name: "Project actions for Release planning" })
    .click();
  await page.getByRole("menuitem", { name: "Reopen project" }).click();
  await page.getByRole("link", { name: /^Open/ }).click();
  await page
    .getByRole("button", { name: "Project actions for Release planning" })
    .click();
  await page.getByRole("menuitem", { name: "Make a copy" }).click();
  await page.getByRole("button", { name: "Copy project", exact: true }).click();
  await expect(
    page.getByRole("heading", {
      name: "Copy of Release planning",
      exact: true,
    }),
  ).toBeVisible();

  await selectDarkTheme(page);
  await page.goto("/team/project/projects");
  await page.setViewportSize({ width: 390, height: 844 });
  await expectNoAccessibilityViolations(page);
  const overflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth >
      document.documentElement.clientWidth,
  );
  expect(overflow).toBe(false);
});
