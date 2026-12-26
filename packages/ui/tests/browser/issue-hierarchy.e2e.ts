import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import { emptyReactions } from "./fixtures";

const issues = "/team/project/issues";
const api = "/api/repos" + issues;

async function setup(page: Page) {
  const fixture = await mockPullRequest(page);
  function item(
    number: number,
    title: string,
    parent: number | null,
    total = 0,
    closed = 0,
  ) {
    return {
      kind: "issue",
      number,
      title,
      state: "open",
      state_reason: null,
      body: "Track the remaining work for this release.",
      author: { name: "Alice", profile: null },
      version: 1,
      created_at: 1700000000000,
      updated_at: 1700000000000,
      labels: [],
      assignees: [],
      comment_count: 0,
      reactions: emptyReactions(),
      hierarchy: { parent, progress: { total, closed } },
    };
  }
  const items = [
    item(6, "Publish release notes", 3),
    item(5, "Check permissions", 9),
    item(4, "Verify deployment", 2),
    item(3, "Prepare documentation", 2, 1),
    item(2, "Ship the server", 1, 3, 1),
    item(1, "Plan the release", null, 1),
  ];
  const reads: number[] = [];
  await page.route(
    (url) => url.pathname === api,
    (route) =>
      route.fulfill({
        json: {
          repository_id: fixture.lifecycle.repositoryId,
          can_bulk_edit: true,
          items,
          counts: { open: items.length, closed: 1, merged: 0 },
          matching: items.length,
          next: null,
          navigation: { kind: "results" },
        },
      }),
  );
  await page.route(
    (url) => new RegExp(`^${api}/[0-9]+$`).test(url.pathname),
    (route) => {
      const number = Number(
        new URL(route.request().url()).pathname.split("/").pop(),
      );
      return route.fulfill({ json: items.find((i) => i.number === number) });
    },
  );
  const work = (number: number) => ({
    subject: { kind: "issue", number },
    title: items.find((i) => i.number === number)?.title ?? "Review checklist",
    state: number === 7 ? "closed" : "open",
  });
  await page.route(
    (url) => url.pathname.endsWith("/hierarchy"),
    (route) => {
      const number = Number(
        new URL(route.request().url()).pathname.split("/").at(-2),
      );
      reads.push(number);
      const issue = items.find((i) => i.number === number)!;
      const parent = issue.hierarchy.parent;
      const children = items
        .filter((i) => i.hierarchy.parent === number)
        .reverse();
      return route.fulfill({
        json: {
          can_manage: true,
          hierarchy: {
            version: 1,
            order_token: "order",
            progress: issue.hierarchy.progress,
            parent: parent ? work(parent) : null,
            ancestors: number === 3 ? [work(1)] : [],
            children: [
              ...children.map((i) => work(i.number)),
              ...(number === 2 ? [work(7)] : []),
            ],
            expandable: children
              .filter((i) => i.hierarchy.progress.total)
              .map((i) => i.number),
          },
        },
      });
    },
  );
  return reads;
}

test("issue trees group only matching rows and remember the independent list preference", async ({
  page,
}) => {
  const reads = await setup(page);
  await page.goto(issues);
  const rows = page.locator(".issue-list .issue-link");
  await expect(rows).toHaveText([
    "Plan the release",
    "Ship the server",
    "Verify deployment",
    "Prepare documentation",
    "Publish release notes",
    "Check permissions",
  ]);
  await expect(
    page.getByRole("link", { name: "Parent issue #9" }),
  ).toHaveAttribute("href", issues + "/9");
  await expect(
    page.getByRole("progressbar", { name: "Closed sub-issues of #2" }),
  ).toHaveAttribute("aria-valuenow", "1");
  await expectNoAccessibilityViolations(page);
  const layout = page.getByRole("radiogroup", { name: "Issue layout" });
  await layout.getByRole("radio", { name: "List" }).click();
  await page.reload();
  await expect(rows.first()).toHaveText("Publish release notes");
  await layout.getByRole("radio", { name: "Tree" }).click();
  await expect(rows.first()).toHaveText("Plan the release");
  expect(reads).toEqual([]);
  await page.setViewportSize({ width: 320, height: 800 });
  await selectDarkTheme(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
});

test("keyboard and bulk actions skip collapsed issue branches", async ({
  page,
}) => {
  await setup(page);
  let selection: string | null = null;
  await page.route("**/discussions/selection?**", (route) => {
    selection = new URL(route.request().url()).searchParams.get("items");
    return route.fulfill({ json: { items: [] } });
  });
  await page.goto(issues);
  const toggle = page.getByRole("button", {
    name: "Sub-issues of #2 on this page",
  });
  await toggle.click();
  const rows = page.locator(".issue-list .issue-link");
  await expect(rows).toHaveText([
    "Plan the release",
    "Ship the server",
    "Check permissions",
  ]);
  await rows.nth(1).press("j");
  await expect(rows.last()).toBeFocused();
  await page
    .getByRole("checkbox", { name: "Select all visible items" })
    .click();
  await expect.poll(() => selection).toBe("issue:1:1,issue:2:1,issue:5:1");
  await expect(toggle).toBeDisabled();
});

test("the current issue connects ancestors to lazy, retryable branches in priority order", async ({
  page,
}) => {
  const reads = await setup(page);
  await page.goto(issues + "/2");
  const tree = page.getByRole("navigation", { name: "Issue hierarchy" });
  await expect(tree.locator('[aria-current="page"]')).toContainText(
    "Ship the server",
  );
  await expect(tree.getByRole("link")).toHaveText([
    /Plan the release/,
    /Ship the server/,
    /Prepare documentation/,
    /Verify deployment/,
    /Review checklist/,
  ]);
  expect(reads).toEqual([2]);
  await page.route(
    (url) => url.pathname === api + "/3/hierarchy",
    (route) =>
      route.fulfill({
        status: 503,
        json: { error: { message: "Branch unavailable" } },
      }),
    { times: 1 },
  );
  await tree.getByRole("button", { name: "Sub-issues of #3" }).click();
  await expect(tree.getByRole("alert")).toContainText("Branch unavailable");
  await tree.getByRole("button", { name: "Try again" }).click();
  await expect(
    tree.getByRole("link", { name: /Publish release notes/ }),
  ).toBeVisible();
  expect(reads).toEqual([2, 3]);
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 320, height: 800 });
  await selectDarkTheme(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await tree
    .getByRole("link", { name: /Prepare documentation/ })
    .press("Enter");
  await expect(tree.locator('[aria-current="page"]')).toContainText(
    "Prepare documentation",
  );
  await expect(tree.getByRole("link").first()).toContainText(
    "Plan the release",
  );
});

test("a child moved between reads cannot show descendants under its former parent", async ({
  page,
}) => {
  const reads = await setup(page);
  await page.goto(issues + "/2");
  const tree = page.getByRole("navigation", { name: "Issue hierarchy" });
  await page.route(
    (url) => url.pathname === api + "/3/hierarchy",
    (route) =>
      route.fulfill({
        json: {
          hierarchy: {
            parent: null,
            children: [
              {
                subject: { kind: "issue", number: 2 },
                title: "Ship the server",
                state: "open",
              },
            ],
          },
        },
      }),
    { times: 1 },
  );
  const toggle = tree.getByRole("button", { name: "Sub-issues of #3" });
  await toggle.click();
  await expect(tree.getByRole("status")).toContainText("Issue #3 moved");
  await expect(tree.getByRole("link", { name: /Ship the server/ })).toHaveCount(
    1,
  );
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.poll(() => reads).toEqual([2, 2]);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
});
