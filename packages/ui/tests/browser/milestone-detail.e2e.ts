import { expect, test, type Page } from "@playwright/test";
import type { Milestone } from "@/features/milestones/model";
import { fulfillIdleReads } from "./fixtures";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

interface WorkItem {
  subject: { kind: "issue" | "pull"; number: number };
  title: string;
  state: "open" | "closed" | "merged";
}

async function setupMilestoneDetail(
  page: Page,
  initial: Milestone,
  items: WorkItem[],
) {
  let milestone = { ...initial };
  await page.route("**/api/**", async (route) => {
    if (await fulfillIdleReads(route)) return;
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          account: null,
          mode: "local",
          user: null,
          csrf: null,
        },
      });
    }
    if (path === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "",
              access: "admin",
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    }
    if (path === "/api/repos/team/project/milestones/1") {
      if (request.method() === "PATCH") {
        const body = request.postDataJSON() as Partial<Milestone>;
        milestone = {
          ...milestone,
          ...body,
          version: milestone.version + 1,
          updated_at: milestone.updated_at + 60_000,
        };
        return route.fulfill({ json: milestone });
      }
      return route.fulfill({ json: { milestone, can_manage: true } });
    }
    if (path === "/api/repos/team/project/milestones/1/items") {
      return route.fulfill({ json: { items, next: null } });
    }
    throw new Error(
      `Unexpected milestone request: ${request.method()} ${path}`,
    );
  });
}

test("empty milestone detail uses GitHub-style header and shadcn Empty state", async ({
  page,
}) => {
  await setupMilestoneDetail(
    page,
    {
      number: 1,
      title: "Prolly GA",
      description: "Milestone to track Prolly GA",
      state: "open",
      due_on: null,
      author: "Alice",
      open_count: 0,
      closed_count: 0,
      version: 1,
      created_at: 1_700_000_000_000,
      updated_at: 1_700_000_000_000,
      closed_at: null,
    },
    [],
  );

  await page.goto("/team/project/milestones/1");
  await expect(
    page.getByRole("link", { name: "Back to milestones" }),
  ).toHaveAttribute("href", "/team/project/milestones");
  await expect(
    page.getByRole("heading", { name: "Prolly GA", level: 1 }),
  ).toBeVisible();
  await expect(
    page.locator(".milestone-detail-meta").getByText("Open", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("No due date")).toBeVisible();
  await expect(page.getByText("Last updated")).toBeVisible();
  await expect(page.getByText("Milestone to track Prolly GA")).toBeVisible();
  await expect(page.getByText("0% complete")).toBeVisible();
  await expect(
    page.getByRole("progressbar", { name: "Prolly GA progress" }),
  ).toHaveAttribute("aria-valuenow", "0");
  await expect(page.getByRole("button", { name: "Edit" })).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Close milestone" }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "New issue" })).toBeVisible();

  await expect(page.getByRole("button", { name: /Open\s*0/ })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await expect(
    page.getByRole("button", { name: /Closed\s*0/ }),
  ).toHaveAttribute("aria-pressed", "false");
  await expect(
    page.getByRole("heading", { name: "No issues or pull requests yet" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("milestone detail filters open and closed work, closes milestone, and opens edit form", async ({
  page,
}) => {
  await setupMilestoneDetail(
    page,
    {
      number: 1,
      title: "Release v2",
      description: "",
      state: "open",
      due_on: "2026-12-05",
      author: "Alice",
      open_count: 1,
      closed_count: 1,
      version: 1,
      created_at: 1_700_000_000_000,
      updated_at: 1_700_000_000_000,
      closed_at: null,
    },
    [
      {
        subject: { kind: "issue", number: 12 },
        title: "Open follow-up task",
        state: "open",
      },
      {
        subject: { kind: "pull", number: 8 },
        title: "Shipped core fix",
        state: "merged",
      },
    ],
  );

  await page.goto("/team/project/milestones/1");
  await expect(page.getByText("50% complete")).toBeVisible();
  await expect(page.getByText("Open follow-up task")).toBeVisible();
  await expect(page.getByText("Shipped core fix")).toBeHidden();

  await page.getByRole("button", { name: /Closed\s*1/ }).click();
  await expect(page.getByText("Shipped core fix")).toBeVisible();
  await expect(page.getByText("Open follow-up task")).toBeHidden();
  await expectNoAccessibilityViolations(page);

  await page.getByRole("button", { name: "Close milestone" }).click();
  await expect(
    page.locator(".milestone-detail-meta").getByText("Closed", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Reopen milestone" }),
  ).toBeVisible();

  await page.getByRole("button", { name: "Edit" }).click();
  await expect(
    page.getByRole("heading", { name: "Edit milestone" }),
  ).toBeVisible();
});
