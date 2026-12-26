import { emptyReactions } from "../fixtures";
import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "../accessibility";
import { mockPullRequest } from "./fixture";

test("resolve an outdated conversation from the merge requirement", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  fixture.threads[0].outdated = true;
  fixture.threads.push({
    ...fixture.threads[0],
    number: 2,
    body: "Already addressed",
    resolved: true,
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1",
    (route) => {
      const unresolved = fixture.threads.filter(
        (thread) => !thread.resolved,
      ).length;
      const pull = fixture.pull();
      return route.fulfill({
        json: {
          ...pull,
          can_merge: unresolved === 0,
          merge_requirements: {
            ...pull.merge_requirements,
            required_approvals: 0,
            checks: [],
            checks_satisfied: true,
            unresolved_conversations: unresolved,
            satisfied: unresolved === 0,
          },
        },
      });
    },
  );

  await page.goto("/team/project/pull/1");
  const panel = page.getByRole("region", { name: "Merge status" });
  await expect(panel).toContainText("1 unresolved conversation");
  await expect(
    page.getByRole("link", { name: "View threads", exact: true }),
  ).toHaveAttribute("href", "/team/project/pull/1/files?threads=unresolved");
  await expect(
    panel.getByRole("button", { name: "Merge pull request", exact: true }),
  ).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  await panel
    .getByRole("link", { name: "View unresolved conversations" })
    .click();
  await expect(page).toHaveURL(/\/pull\/1\/files\?threads=unresolved$/);
  await expect(
    page.getByRole("heading", { name: "Unresolved review conversations" }),
  ).toBeVisible();
  await expect(page.locator("#review-thread-2")).toHaveCount(0);
  await page
    .locator("#review-thread-1")
    .getByRole("button", { name: "Resolve", exact: true })
    .click();
  await expect(page.locator("#review-thread-1")).toHaveCount(0);
  await page.getByRole("link", { name: "Conversation", exact: true }).click();
  await expect(panel).toContainText("All review conversations resolved.");
  await expect(
    panel.getByRole("button", { name: "Merge pull request", exact: true }),
  ).toBeVisible();
});

test("a hidden inline comment keeps its anchor and reveals its suggestion on demand", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  fixture.threads[0].minimization = { version: 1, reason: "off_topic" };
  await page.goto("/team/project/pull/1/files");
  const thread = page.locator(".diff-panel #review-thread-1");
  await expect(thread.getByText("Comment hidden · Off topic")).toBeVisible();
  await expect(page.getByText("Consider a clearer opening.")).toHaveCount(0);
  await expect(thread.getByText("Applied content")).toHaveCount(0);
  await expect(
    thread.getByRole("button", { name: "Resolve", exact: true }),
  ).toBeVisible();
  const show = thread.getByRole("button", {
    name: "Show comment",
    exact: true,
  });
  await show.click();
  await expect(thread.getByText("Consider a clearer opening.")).toBeVisible();
  await expect(thread.getByText("Applied content")).toBeVisible();
  await expect(
    thread.getByRole("button", { name: "Unhide comment" }),
  ).toHaveCount(0);
  await thread.getByRole("button", { name: "Collapse comment" }).click();
  await expect(page.getByText("Consider a clearer opening.")).toHaveCount(0);
});

test("inline review comments and replies edit through the same header menu", async ({
  page,
}) => {
  const fixture = await mockPullRequest(page);
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls/1/threads/1",
    async (route) => {
      const thread = fixture.threads[0];
      if (route.request().method() === "PATCH") {
        const input = route.request().postDataJSON();
        expect(input.version).toBe(thread.version);
        thread.body = input.body;
        thread.version = Number(thread.version) + 1;
      }
      await route.fulfill({ json: thread });
    },
  );
  let reply = {
    number: 1,
    pull: 1,
    thread: 1,
    author: { name: "Alice", profile: null },
    body: "Original reply",
    version: 1,
    created_at: 1700000000000,
    updated_at: 1700000000000,
    can_edit: true,
    reactions: emptyReactions(),
  };
  await page.route(
    (url) =>
      url.pathname === "/api/repos/team/project/pulls/1/threads/1/replies",
    (route) => route.fulfill({ json: { items: [reply], next: null } }),
  );
  await page.route(
    (url) =>
      url.pathname === "/api/repos/team/project/pulls/1/threads/1/replies/1",
    async (route) => {
      if (route.request().method() === "PATCH") {
        const input = route.request().postDataJSON();
        expect(input.version).toBe(reply.version);
        reply = { ...reply, body: input.body, version: reply.version + 1 };
      }
      await route.fulfill({ json: reply });
    },
  );
  await page.setViewportSize({ width: 375, height: 1000 });
  await page.goto("/team/project/pull/1/files?thread=1");
  const card = page.locator("#review-thread-1");
  await card
    .getByRole("button", { name: "Review comment #1 actions", exact: true })
    .click();
  await page
    .getByRole("menuitem", { name: "Edit review comment", exact: true })
    .click();
  await card
    .getByRole("textbox", { name: "Edit comment", exact: true })
    .fill("Revised inline comment");
  await card.getByRole("button", { name: "Save", exact: true }).click();
  await expect(
    card.getByText("Revised inline comment", { exact: true }),
  ).toBeVisible();
  await card
    .getByRole("button", { name: "Reply #1 actions", exact: true })
    .click();
  await page.getByRole("menuitem", { name: "Edit reply", exact: true }).click();
  await card
    .getByRole("textbox", { name: "Edit reply", exact: true })
    .fill("Revised reply");
  await card.getByRole("button", { name: "Save", exact: true }).click();
  await expect(card.getByText("Revised reply", { exact: true })).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
});
