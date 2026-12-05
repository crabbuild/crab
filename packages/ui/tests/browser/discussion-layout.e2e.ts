import { emptyPullRollup } from "./fixtures";
import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
  contrastRatio,
} from "./accessibility";

async function fixture(
  page: Page,
  options?: { selectable: boolean; issueTitle: string },
) {
  await mockPullRequest(page);
  const reads: string[] = [];
  const shared = {
    number: 1,
    title: "Keep navigation predictable",
    state: "open",
    author: { name: "Alice", profile: null },
    created_at: 1700000000000,
    comment_count: 3,
    reaction_count: 0,
    labels: [{ id: 1, name: "Help wanted", color: "008672" }],
    assignees: [
      {
        id: "00000000-0000-4000-8000-000000000001",
        name: "Alice",
        profile: null,
      },
    ],
  };
  for (const kind of ["issues", "pulls"]) {
    await page.route(`**/api/repos/team/project/${kind}?**`, (route) => {
      reads.push(route.request().url());
      const issue = {
        ...shared,
        kind: "issue",
        title: options?.issueTitle ?? shared.title,
        version: 1,
      };
      const pull = {
        ...shared,
        kind: "pull",
        rollup: emptyPullRollup(),
        title: "Review navigation",
        draft: true,
        base_ref: "refs/heads/main",
        head_ref: "refs/heads/feature/navigation",
      };
      return route.fulfill({
        json: {
          repository_id: "00000000-0000-4000-8000-000000000099",
          can_bulk_edit: options?.selectable ?? false,
          items: kind === "issues" ? [issue, pull] : [pull],
          next: null,
          authored_by_me: false,
          assigned_to_me: false,
          review_requested_from_me: false,
          matching: kind === "issues" ? 2 : 1,
          counts: { open: 2, closed: 0, merged: 0 },
          navigation: {
            kind: "state",
            selected: "open",
            open: "is:open",
            closed: "is:closed",
          },
        },
      });
    });
  }
  return reads;
}

test("discussion groups keep one frame on hover and row controls align with the first title line", async ({
  page,
}) => {
  const issueTitle =
    "Keep the issue title aligned when it wraps onto the next line";
  await fixture(page, { selectable: true, issueTitle });
  await page.goto("/team/project/issues");
  const state = page.getByRole("navigation", { name: "Issue state" });
  const density = page.getByRole("radiogroup", { name: "List density" });
  const comfortable = density.getByRole("radio", { name: "Comfortable" });
  const naturalDefault = density.getByRole("radio", { name: "Default" });
  const compact = density.getByRole("radio", { name: "Compact" });
  const title = page.getByRole("link", { name: issueTitle, exact: true });
  const row = page.getByRole("listitem").filter({ has: title });
  const checkbox = row.getByRole("checkbox");
  const icon = row.getByRole("img", { name: "open", exact: true });

  async function expectAlignment() {
    const titleCenter = await title.evaluate((element) => {
      const firstLine = element.getClientRects()[0];
      return firstLine.y + firstLine.height / 2;
    });
    for (const control of [checkbox, icon]) {
      const bounds = (await control.boundingBox())!;
      expect(
        Math.abs(bounds.y + bounds.height / 2 - titleCenter),
      ).toBeLessThanOrEqual(1);
    }
  }

  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    const stateGroup = state.getByRole("group");
    const closed = stateGroup.getByRole("link", { name: "Closed 0" });
    for (const { group, segment } of [
      { group: stateGroup, segment: closed },
      { group: density, segment: compact },
    ]) {
      await expect(group).toHaveCSS("height", "28px");
      await expect(group).toHaveCSS("border-top-width", "1px");
      const idle = await segment.evaluate(
        (element) => getComputedStyle(element).backgroundColor,
      );
      const frame = await group.evaluate(
        (element) => getComputedStyle(element).borderColor,
      );
      await segment.hover();
      await expect(segment).not.toHaveCSS("background-color", idle);
      await expect(segment).toHaveCSS("border-top-width", "0px");
      await expect(group).toHaveCSS("border-color", frame);
    }
    await naturalDefault.click();
    await expectAlignment();
    await comfortable.click();
    await expect(checkbox).toHaveCSS("margin-top", "3.2px");
    await expectAlignment();
    await compact.click();
    await expectAlignment();
  }
  await page.setViewportSize({ width: 390, height: 844 });
  expect(
    await title.evaluate((element) => element.getClientRects().length),
  ).toBeGreaterThan(1);
  await expectAlignment();
  await naturalDefault.click();
  await expectAlignment();
});

test("link buttons retain the same readable control colors and geometry as native buttons", async ({
  page,
}) => {
  await fixture(page);
  await page.goto("/team/project/pulls");
  const labels = page
    .locator(".section-heading")
    .getByRole("link", { name: "Labels", exact: true });
  const create = page.getByRole("button", {
    name: "New pull request",
    exact: true,
  });
  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    const colors = await labels.evaluate((node) => ({
      foreground: getComputedStyle(node).color,
      background: getComputedStyle(node).backgroundColor,
      body: getComputedStyle(document.body).color,
    }));
    expect(colors.foreground).toBe(colors.body);
    expect(
      contrastRatio(colors.foreground, colors.background),
    ).toBeGreaterThanOrEqual(4.5);
    await labels.hover();
    await expect(labels).toHaveCSS("text-decoration-line", "none");
    expect((await labels.boundingBox())!.height).toBe(
      (await create.boundingBox())!.height,
    );
    await expectNoAccessibilityViolations(page);
  }
});

test("density changes both discussion kinds without fetching, rewriting the query or losing metadata", async ({
  page,
}) => {
  const reads = await fixture(page);
  await page.goto(
    "/team/project/issues?q=is%3Aopen&sort=comments&direction=asc&powerbar=1",
  );
  const row = page.locator(".issue-list li").first();
  const pullRow = page.locator(".issue-list li").nth(1);
  await expect(row).toContainText("Keep navigation predictable");
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "default",
  );
  const group = page.getByRole("radiogroup", { name: "List density" });
  const comfortableRadio = group.getByRole("radio", {
    name: "Comfortable",
    exact: true,
  });
  const defaultRadio = group.getByRole("radio", {
    name: "Default",
    exact: true,
  });
  const compactRadio = group.getByRole("radio", {
    name: "Compact",
    exact: true,
  });
  await expect(defaultRadio).toHaveAttribute("aria-checked", "true");
  const defaultHeight = (await row.boundingBox())!.height;
  const url = page.url();
  const before = reads.length;

  await defaultRadio.focus();
  await page.keyboard.press("ArrowLeft");
  await expect(comfortableRadio).toBeFocused();
  await page.keyboard.press("Space");
  await expect(comfortableRadio).toHaveAttribute("aria-checked", "true");
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "comfortable",
  );
  const comfortableHeight = (await row.boundingBox())!.height;
  expect(comfortableHeight).toBeGreaterThan(defaultHeight + 10);

  await page.keyboard.press("ArrowRight");
  await expect(defaultRadio).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(compactRadio).toBeFocused();
  await page.keyboard.press("Space");
  await expect(compactRadio).toHaveAttribute("aria-checked", "true");
  const selectedColor = await compactRadio.evaluate(
    (element) => getComputedStyle(element).backgroundColor,
  );
  const unselectedColor = await comfortableRadio.evaluate(
    (element) => getComputedStyle(element).backgroundColor,
  );
  expect(selectedColor).not.toBe(unselectedColor);
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "compact",
  );
  const compactHeight = (await row.boundingBox())!.height;
  expect(compactHeight).toBeLessThan(defaultHeight - 10);
  expect(compactHeight).toBeLessThanOrEqual(46);
  expect((await pullRow.boundingBox())!.height).toBeLessThanOrEqual(46);

  // Compact renders title, metadata, and PR branches on the same horizontal row.
  const singleRowSpread = await pullRow.evaluate((item) => {
    const title = item.querySelector(".issue-link")!;
    const meta = item.querySelector(".discussion-row-meta")!;
    const branches = item.querySelector(".pull-branches")!;
    const center = (element: Element) => {
      const rect = element.getBoundingClientRect();
      return rect.top + rect.height / 2;
    };
    const centers = [center(title), center(meta), center(branches)];
    return Math.max(...centers) - Math.min(...centers);
  });
  expect(singleRowSpread).toBeLessThanOrEqual(4);

  expect(page.url()).toBe(url);
  expect(reads.length).toBe(before);
  await expect(row.getByText("Help wanted", { exact: true })).toBeVisible();
  await expect(
    row.getByRole("img", { name: "Assigned to Alice" }),
  ).toBeVisible();
  await expect(row.getByRole("link", { name: "3 comments" })).toBeVisible();
  await expect(row).toContainText("by Alice");
  await expect(pullRow).toContainText("feature/navigation");
  await page.reload();
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "compact",
  );
  await page
    .locator(".repo-header")
    .getByRole("link", { name: "Pull requests", exact: true })
    .click();
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "compact",
  );
  await expect(
    page.getByRole("complementary", { name: "Pull request navigation" }),
  ).toBeVisible();
  await defaultRadio.click();
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "default",
  );
  await comfortableRadio.click();
  await expect(page.locator(".issue-list")).toHaveAttribute(
    "data-density",
    "comfortable",
  );
});

test("workspace collapse preserves named icon navigation, focus and reload across issue and PR lists", async ({
  page,
}) => {
  await fixture(page);
  await page.goto("/team/project/issues?powerbar=1");
  const workspace = page.locator(".discussion-workspace");
  const aside = page.getByRole("complementary", { name: "Issue navigation" });
  const width = (await aside.boundingBox())!.width;
  const button = page.getByRole("button", {
    name: "Collapse sidebar",
    exact: true,
  });
  const bounds = (await button.boundingBox())!;
  expect(bounds.y + bounds.height).toBeLessThanOrEqual(
    page.viewportSize()!.height,
  );
  await button.focus();
  await page.keyboard.press("Enter");
  const expand = page.getByRole("button", {
    name: "Expand sidebar",
    exact: true,
  });
  await expect(expand).toBeFocused();
  await expect(expand).toHaveAttribute("aria-expanded", "false");
  await expect(workspace).toHaveAttribute("data-sidebar", "collapsed");
  expect((await aside.boundingBox())!.width).toBeLessThan(width / 2);
  const milestones = aside.getByRole("link", {
    name: "Milestones",
    exact: true,
  });
  await expect(milestones).toBeVisible();
  await milestones.hover();
  await expect(
    page.getByRole("tooltip", { name: "Milestones", exact: true }),
  ).toBeVisible();
  await milestones.click();
  await expect(page).toHaveURL(/milestones\?powerbar=1$/);
  await expect(workspace).toHaveAttribute("data-sidebar", "collapsed");
  await page.reload();
  await expect(workspace).toHaveAttribute("data-sidebar", "collapsed");
  await page
    .locator(".repo-header")
    .getByRole("link", { name: "Pull requests", exact: true })
    .click();
  const pulls = page.getByRole("complementary", {
    name: "Pull request navigation",
  });
  await expect(
    pulls.getByRole("link", { name: "Pull requests", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(workspace).toHaveAttribute("data-sidebar", "collapsed");
  await expand.click();
  await expect(workspace).toHaveAttribute("data-sidebar", "expanded");
  await expect(
    page.getByRole("button", { name: "Collapse sidebar", exact: true }),
  ).toBeFocused();
  await page
    .locator(".issue-list")
    .getByRole("link", { name: "Review navigation", exact: true })
    .click();
  await expect(
    page.getByRole("complementary", { name: "Pull request navigation" }),
  ).toHaveCount(0);
});

for (const view of ["issues", "pulls"] as const) {
  test(`${view} compact layout and navigation stay accessible on mobile when browser storage is denied`, async ({
    page,
  }) => {
    await page.addInitScript(() => {
      const original = Storage.prototype.getItem;
      Storage.prototype.getItem = function (key) {
        if (key.startsWith("crab-discussion-"))
          throw new DOMException("Denied", "SecurityError");
        return original.call(this, key);
      };
      const write = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (key.startsWith("crab-discussion-"))
          throw new DOMException("Denied", "QuotaExceededError");
        return write.call(this, key, value);
      };
    });
    await fixture(page);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`/team/project/${view}`);
    await expect(page.locator(".issue-list")).toHaveAttribute(
      "data-density",
      "default",
    );
    await selectDarkTheme(page);
    await page.getByRole("radio", { name: "Compact", exact: true }).click();
    const navigation =
      view === "issues" ? "Issue navigation" : "Pull request navigation";
    const toggle = page.getByRole("button", { name: navigation, exact: true });
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await toggle.click();
    await expect(
      page.getByRole("navigation", { name: navigation }),
    ).toBeVisible();
    await expect(page.locator(".issue-list")).toHaveAttribute(
      "data-density",
      "compact",
    );
    await page.keyboard.press("Escape");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(toggle).toBeFocused();
    await expectNoAccessibilityViolations(page);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await toggle.click();
    await page
      .getByRole("navigation", { name: navigation })
      .getByRole("link", { name: "Assigned to me" })
      .click();
    await expect(page).toHaveURL(/assignee%3A%40me/);
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await page.mouse.move(0, 0);
    await page.keyboard.press("Tab");
    await page.keyboard.press("Escape");
    await expectNoAccessibilityViolations(page);
    await expect(
      page.getByRole("link", {
        name:
          view === "issues"
            ? "Keep navigation predictable"
            : "Review navigation",
        exact: true,
      }),
    ).toBeVisible();
  });
}
