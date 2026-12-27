import { expect, test, type Page } from "@playwright/test";
import { chooseSelectOption } from "./select";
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
      can_edit: true,
      hierarchy: { version: 1, parent, progress: { total, closed } },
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

test("preview follows visible issues and restores the original filtered tree", async ({
  page,
}) => {
  const branches = await setup(page);
  const reads: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (new RegExp(`^${api}/[0-9]+$`).test(path)) reads.push(path);
  });
  await page.goto(issues + "?q=is%3Aopen&sort=updated&direction=asc");
  const url = page.url();
  const toggle = page.getByRole("button", {
    name: "Sub-issues of #2 on this page",
  });
  await toggle.click();
  const origin = page.getByRole("link", {
    name: "Ship the server",
    exact: true,
  });
  await origin.focus();
  const scroll = await page.evaluate(() => window.scrollY);
  expect(reads).toEqual([]);
  await origin.press("Space");
  const dialog = page.getByRole("dialog", { name: /Preview issue/ });
  await expect(dialog).toContainText("Track the remaining work");
  await expect(dialog).toContainText("1/3 sub-issues closed");
  await expect(
    dialog.getByRole("link", { name: "Open full issue" }),
  ).toHaveAttribute("href", issues + "/2");
  const resize = dialog.getByRole("separator", {
    name: "Resize issue preview",
  });
  const width = (await dialog.boundingBox())!.width;
  await resize.press("ArrowLeft");
  await expect
    .poll(async () => (await dialog.boundingBox())!.width)
    .toBeGreaterThan(width);
  await page.keyboard.press("j");
  await expect(
    dialog.getByRole("heading", { name: "Check permissions" }),
  ).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: "Next issue" }),
  ).toBeDisabled();
  await page.keyboard.press("k");
  await expect(
    dialog.getByRole("heading", { name: "Ship the server" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(origin).toBeFocused();
  await expect(page).toHaveURL(url);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(await page.evaluate(() => window.scrollY)).toBe(scroll);
  expect(branches).toEqual([]);
  expect(reads).toEqual([api + "/2", api + "/5"]);
});

test("preview can retry on mobile and open the full issue", async ({
  page,
}) => {
  await setup(page);
  await page.route(
    (url) => url.pathname === api + "/1",
    (route) =>
      route.fulfill({
        status: 503,
        json: { error: { message: "Issue unavailable", code: "unavailable" } },
      }),
    { times: 1 },
  );
  await page.setViewportSize({ width: 320, height: 740 });
  await page.goto(issues);
  await page
    .getByRole("button", { name: "Preview issue #1", exact: true })
    .click();
  const dialog = page.getByRole("dialog", { name: "Preview issue #1" });
  await dialog.getByRole("button", { name: "Try again" }).click();
  await expect(dialog).toContainText("Track the remaining work");
  expect((await dialog.boundingBox())!.width).toBe(320);
  expect(await dialog.evaluate((element) => element.scrollWidth)).toBe(320);
  await expect(
    dialog.getByRole("button", { name: "Edit assignees" }),
  ).toHaveCount(0);
  await dialog.getByRole("link", { name: "Open full issue" }).click();
  await expect(page).toHaveURL(issues + "/1");
});

test("preview assigns with the issue version and refreshes the list on close", async ({
  page,
}) => {
  await setup(page);
  const person = {
    id: "00000000-0000-4000-8000-000000000001",
    name: "Jess",
    profile: null,
  };
  let version = 7;
  let listReads = 0;
  await page.route(
    (url) => url.pathname === api,
    async (route) => {
      listReads++;
      await route.fallback();
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/assignees"),
    (route) => route.fulfill({ json: { items: [person], can_manage: true } }),
  );
  await page.route(
    (url) => url.pathname === api + "/2",
    (route) => {
      if (route.request().method() === "PATCH") {
        expect(route.request().postDataJSON()).toEqual({
          version: 7,
          assignee_ids: [person.id],
        });
        version++;
      }
      return route.fulfill({
        json: {
          number: 2,
          title: "Ship the server",
          state: "open",
          version,
          body: "Ready for QA",
          author: { name: "Alice", profile: null },
          created_at: 1700000000000,
          can_assign: true,
          assignees: version === 7 ? [] : [person],
          labels: [],
        },
      });
    },
  );
  await page.goto(issues);
  const trigger = page.getByRole("button", {
    name: "Preview issue #2",
    exact: true,
  });
  await trigger.click();
  const preview = page.getByRole("dialog", { name: "Preview issue #2" });
  await preview.getByRole("button", { name: "Edit assignees" }).click();
  await page.getByRole("textbox", { name: "Filter assignees" }).press("j");
  await page.getByRole("checkbox", { name: "Jess" }).click();
  await page.getByRole("button", { name: "Apply assignees" }).click();
  await expect(preview.locator(".metadata-assignees")).toHaveText("Jess");
  const beforeClose = listReads;
  await preview.getByRole("button", { name: "Close preview" }).click();
  await expect.poll(() => listReads).toBe(beforeClose + 1);
  await expect(trigger).toBeFocused();
});

test("browse hidden children from a preview without adding them to bulk selection", async ({
  page,
}) => {
  const reads = await setup(page);
  await page.route("**/discussions/selection?**", (route) =>
    route.fulfill({ json: { items: [] } }),
  );
  await page.goto(issues);
  await page.getByRole("button", { name: "Collapse all", exact: true }).click();
  await expect(page.locator(".issue-list .issue-link")).toHaveText([
    "Plan the release",
    "Check permissions",
  ]);
  await page.getByRole("button", { name: "Expand all", exact: true }).click();
  const selected = page.getByRole("checkbox", { name: /Select issue #2:/ });
  await selected.click();
  await page
    .getByRole("button", { name: "Preview issue #2", exact: true })
    .click();
  const preview = page.getByRole("dialog", { name: "Preview issue #2" });
  await preview.getByRole("button", { name: "Browse hierarchy" }).click();
  await expect(
    preview.getByRole("link", { name: /Review checklist/ }),
  ).toBeVisible();
  await expect(
    preview.getByRole("button", { name: "Add sub-issue" }),
  ).toHaveCount(0);
  await preview.getByRole("button", { name: "Close preview" }).click();
  await expect(selected).toBeChecked();
  await expect(page.locator(".issue-list .issue-link")).toHaveCount(6);
  expect(reads).toEqual([2]);
});

test("table remembers columns and grouping and previews adjacent rows", async ({
  page,
}) => {
  const reads = await setup(page);
  await page.goto(issues);
  await page.getByRole("radio", { name: "Table", exact: true }).click();
  const table = page.getByRole("table", { name: "Issues on this page" });
  await expect(
    table.getByRole("columnheader", { name: "Comments" }),
  ).toBeVisible();
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Group issues by" }),
    "Parent",
  );
  await page.getByRole("button", { name: "Columns" }).click();
  await page.getByRole("menuitemcheckbox", { name: "Comments" }).click();
  await page.keyboard.press("Escape");
  await page.reload();
  await expect(table.getByText("#2 · 2", { exact: true })).toBeVisible();
  await expect(
    table.getByRole("columnheader", { name: "Comments" }),
  ).toHaveCount(0);
  await expect(table.locator(".issue-link")).toHaveCount(6);
  await table
    .getByRole("button", { name: "Preview issue #4", exact: true })
    .click();
  await expect(
    page.getByRole("dialog", { name: "Preview issue #4" }),
  ).toBeVisible();
  await page.keyboard.press("j");
  await expect(
    page.getByRole("dialog", { name: "Preview issue #3" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(
    table.getByRole("button", { name: "Preview issue #4", exact: true }),
  ).toBeFocused();
  expect(reads).toEqual([]);
});

test("return from the full issue restores filters, collapsed branches and row focus", async ({
  page,
}) => {
  await setup(page);
  await page.goto(issues + "?q=is%3Aopen&sort=updated");
  const url = page.url();
  const toggle = page.getByRole("button", {
    name: "Sub-issues of #2 on this page",
  });
  await toggle.click();
  const origin = page
    .locator(".issue-list .issue-link")
    .filter({ hasText: "Ship the server" });
  await page
    .getByRole("button", { name: "Preview issue #2", exact: true })
    .click();
  await page.getByRole("link", { name: "Open full issue" }).click();
  await page
    .getByRole("navigation", { name: "Issue sections" })
    .getByRole("button", { name: "Hierarchy" })
    .click();
  await expect(page.locator(".project-sub-issues")).toBeFocused();
  await page.getByRole("link", { name: "Back to issues" }).click();
  await expect(page).toHaveURL(url);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(origin).toBeFocused();
});

test("preview closes and reopens with the current version and close reason", async ({
  page,
}) => {
  await setup(page);
  let version = 2;
  await page.route(
    (url) => url.pathname === api + "/1",
    (route) => {
      if (route.request().method() === "PATCH") {
        expect(route.request().postDataJSON()).toEqual(
          version === 2
            ? { version, state: "closed", state_reason: "completed" }
            : { version, state: "open" },
        );
        version++;
      }
      return route.fulfill({
        json: {
          number: 1,
          title: "Plan the release",
          version,
          can_close: true,
          body: "Test",
          created_at: 1700000000000,
          author: { name: "Alice", profile: null },
          state: version === 3 ? "closed" : "open",
          state_reason: version === 3 ? "completed" : null,
        },
      });
    },
  );
  await page.goto(issues);
  await page
    .getByRole("button", { name: "Preview issue #1", exact: true })
    .click();
  const dialog = page.getByRole("dialog", { name: "Preview issue #1" });
  await dialog
    .getByRole("button", { name: "Close issue", exact: true })
    .click();
  await dialog
    .getByRole("button", { name: "Reopen issue", exact: true })
    .click();
  await expect(
    dialog.getByRole("button", { name: "Close issue", exact: true }),
  ).toBeEnabled();
  expect(version).toBe(4);
});

test("quick creation in the drawer keeps the parent and refreshes the hierarchy", async ({
  page,
}) => {
  const reads = await setup(page);
  let applied = false;
  await page.route(
    (url) => url.pathname.endsWith("/projects/commands"),
    (route) => {
      expect(route.request().postDataJSON().command).toEqual({
        kind: "sub_issue",
        parent: 2,
        title: "Ship notes",
        body: "",
      });
      applied = true;
      return route.fulfill({
        json: { outcome: "applied", project: null, version: 2 },
      });
    },
  );
  await page.goto(issues);
  await page
    .getByRole("button", { name: "Preview issue #2", exact: true })
    .click();
  await page.getByRole("button", { name: "Browse hierarchy" }).click();
  const title = page.getByRole("textbox", { name: "New sub-issue title" });
  await title.fill(" Ship notes ");
  await title.press("Enter");
  await expect.poll(() => applied).toBe(true);
  await expect.poll(() => reads).toEqual([2, 2]);
  await expect(title).toHaveValue("");
  await expect(
    page.getByRole("dialog", { name: "Preview issue #2" }),
  ).toBeVisible();
});

test("tree drag and undo use the acknowledged edge version", async ({
  page,
}) => {
  await setup(page);
  const moves: unknown[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/projects/commands"),
    (route) => {
      moves.push(route.request().postDataJSON().command);
      return route.fulfill({
        json: { outcome: "applied", project: null, version: moves.length + 1 },
      });
    },
  );
  await page.goto(issues);
  await page.getByRole("button", { name: "Organize tree" }).click();
  await page
    .getByRole("button", { name: "Move issue #4" })
    .dragTo(
      page
        .locator(".issue-list li")
        .filter({ hasText: "Prepare documentation" }),
    );
  await page.getByRole("button", { name: "Undo", exact: true }).click();
  await expect(
    page.getByRole("status").filter({ hasText: "Undid change to #4" }),
  ).toBeVisible();
  expect(moves).toEqual([
    { kind: "parent", child: 4, parent: 3, version: 1 },
    { kind: "parent", child: 4, parent: 2, version: 2 },
  ]);
});

test("board and timeline preserve the issue selection and keyboard order", async ({
  page,
}) => {
  await setup(page);
  await page.route("**/discussions/selection?**", (route) =>
    route.fulfill({ json: { items: [] } }),
  );
  await page.goto(issues);
  await page.getByRole("radio", { name: "Board", exact: true }).click();
  const board = page.getByRole("region", { name: "Issue board" });
  await expect(board.locator(".issue-link")).toHaveCount(6);
  await board.getByRole("checkbox", { name: /Select issue #4:/ }).click();
  await page.getByRole("radio", { name: "Timeline", exact: true }).click();
  const timeline = page.getByRole("region", { name: "Issue timeline" });
  await expect(
    timeline.getByRole("checkbox", { name: /Select issue #4:/ }),
  ).toBeChecked();
  await timeline.locator(".issue-link").first().focus();
  await page.keyboard.press("j");
  await expect(timeline.locator(".issue-link").nth(1)).toBeFocused();
  await page.reload();
  await expect(timeline).toBeVisible();
});

test("table title undo submits the latest version", async ({ page }) => {
  await setup(page);
  const edits: unknown[] = [];
  await page.route(
    (url) => url.pathname === api + "/4",
    (route) => {
      const edit = route.request().postDataJSON();
      edits.push(edit);
      return route.fulfill({
        json: { number: 4, title: edit.title, version: edit.version + 1 },
      });
    },
  );
  await page.goto(issues);
  await page.getByRole("radio", { name: "Table", exact: true }).click();
  await page.getByRole("button", { name: "Edit title of #4" }).click();
  const input = page.getByRole("textbox", { name: "Title of #4" });
  await input.fill("Verify staging");
  await input.press("Enter");
  await page.getByRole("button", { name: "Undo", exact: true }).click();
  await expect
    .poll(() => edits)
    .toEqual([
      { version: 1, title: "Verify staging" },
      { version: 2, title: "Verify deployment" },
    ]);
});

test("preview rolls back a failed close and accepts the next receipt without a GET", async ({
  page,
}) => {
  await setup(page);
  let reads = 0;
  let edits = 0;
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    (url) => url.pathname === api + "/2",
    async (route) => {
      if (route.request().method() === "PATCH") {
        edits++;
        expect(route.request().postDataJSON().version).toBe(1);
        if (edits === 1) {
          await pending;
          return route.fulfill({
            status: 422,
            json: { error: { message: "Close failed" } },
          });
        }
      } else reads++;
      return route.fulfill({
        json: {
          number: 2,
          title: "Ship the server",
          state: edits === 2 ? "closed" : "open",
          version: edits === 2 ? 2 : 1,
          body: "Ready for QA",
          author: { name: "Alice", profile: null },
          created_at: 1700000000000,
          can_close: true,
          assignees: [],
          labels: [],
        },
      });
    },
  );
  await page.goto(issues);
  await page
    .getByRole("button", { name: "Preview issue #2", exact: true })
    .click();
  const dialog = page.getByRole("dialog", { name: "Preview issue #2" });
  const close = dialog.getByRole("button", {
    name: "Close issue",
    exact: true,
  });
  await close.click();
  try {
    await expect(dialog.locator(".issue-state")).toHaveText("Closed");
  } finally {
    release();
  }
  await expect(dialog).toContainText("Close failed");
  await expect(dialog.locator(".issue-state")).toHaveText("Open");
  await close.click();
  await expect(
    dialog.getByRole("button", { name: "Reopen issue", exact: true }),
  ).toBeEnabled();
  expect(reads).toBe(1);
});

test("drag feedback keeps rows still and Escape leaves the keyboard move form available", async ({
  page,
}) => {
  await setup(page);
  await page.setViewportSize({ width: 1280, height: 1100 });
  const writes: string[] = [];
  page.on("request", (request) => {
    if (request.url().endsWith("/projects/commands"))
      writes.push(request.method());
  });
  await page.goto(issues);
  await page.getByRole("button", { name: "Organize tree" }).click();
  const handle = page.getByRole("button", { name: "Move issue #4" });
  const row = page
    .locator(".issue-list li")
    .filter({ hasText: "Prepare documentation" });
  await handle.hover();
  const before = (await row.boundingBox())!;
  await page.mouse.down();
  await page.mouse.move(before.x + 30, before.y + before.height / 2, {
    steps: 8,
  });
  await expect(row).toHaveAttribute("data-drop", "inside");
  expect(await row.boundingBox()).toEqual(before);
  await page.mouse.move(before.x + 30, before.y + 2);
  await expect(row).toHaveAttribute("data-drop", "before");
  await page.keyboard.press("Escape");
  await page.mouse.up();
  await expect(row).not.toHaveAttribute("data-drop", /.+/);
  await expect(page.getByLabel("New parent number")).toHaveCount(0);
  await handle.press("Enter");
  await expect(page.getByLabel("New parent number")).toBeFocused();
  await expect(page.getByRole("button", { name: "Move up" })).toBeVisible();
  expect(writes).toEqual([]);
});

test("sibling drops use the complete branch order and root drops use the edge version", async ({
  page,
}) => {
  const reads = await setup(page);
  const moves: unknown[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/projects/commands"),
    (route) => {
      moves.push(route.request().postDataJSON().command);
      return route.fulfill({
        json: { outcome: "applied", project: null, version: 2 },
      });
    },
  );
  await page.setViewportSize({ width: 1280, height: 1100 });
  await page.goto(issues);
  await page.getByRole("button", { name: "Organize tree" }).click();
  const handle = page.getByRole("button", { name: "Move issue #4" });
  await handle.dragTo(
    page.locator(".issue-list li").filter({ hasText: "Prepare documentation" }),
    { targetPosition: { x: 40, y: 3 } },
  );
  await expect(page.getByText("Updated #4", { exact: false })).toBeVisible();
  expect(reads).toEqual([2]);
  await page
    .getByRole("button", { name: "Move issue #3" })
    .dragTo(page.getByText("Drop to make root"));
  await expect
    .poll(() => moves)
    .toEqual([
      {
        kind: "reorder_sub_issue",
        child: 4,
        parent: 2,
        sibling: 3,
        position: "before",
        order_token: "order",
      },
      { kind: "parent", child: 3, parent: null, version: 1 },
    ]);
});
