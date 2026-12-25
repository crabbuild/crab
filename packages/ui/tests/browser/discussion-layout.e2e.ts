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
      const query = new URL(route.request().url()).searchParams.get("q");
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
            selected: query === "is:closed" ? "closed" : "open",
            open: "is:open",
            closed: "is:closed",
          },
        },
      });
    });
  }
}

test("discussion groups keep one frame on hover and row controls align with the first title line", async ({
  page,
}) => {
  const issueTitle =
    "Keep the issue title aligned when it wraps onto the next line";
  await fixture(page, { selectable: true, issueTitle });
  await page.goto("/team/project/issues");
  const state = page.getByRole("navigation", { name: "Issue state" });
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
    await expect(stateGroup).toHaveCSS("height", "28px");
    await expect(stateGroup).toHaveCSS("border-top-width", "1px");
    const idle = await closed.evaluate(
      (element) => getComputedStyle(element).backgroundColor,
    );
    const frame = await stateGroup.evaluate(
      (element) => getComputedStyle(element).borderColor,
    );
    await closed.hover();
    await expect(closed).not.toHaveCSS("background-color", idle);
    await expect(closed).toHaveCSS("border-top-width", "0px");
    await expect(stateGroup).toHaveCSS("border-color", frame);
    await expectAlignment();
  }
  await page.setViewportSize({ width: 390, height: 844 });
  // Wait for the desktop sidebar to switch to the mobile disclosure before
  // comparing title and control positions across separate layout reads.
  await expect(
    page.getByRole("button", { name: "Issue navigation", exact: true }),
  ).toHaveAttribute("aria-expanded", "false");
  expect(
    await title.evaluate((element) => element.getClientRects().length),
  ).toBeGreaterThan(1);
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

test("states and filters share one row on both discussion lists", async ({
  page,
}) => {
  await fixture(page, {
    selectable: true,
    issueTitle: "Keep navigation predictable",
  });
  for (const [view, name] of [
    ["issues", "Issue state"],
    ["pulls", "Pull request state"],
  ]) {
    await page.goto(`/team/project/${view}`);
    const state = page.getByRole("navigation", { name, exact: true });
    const open = state.getByRole("link", { name: "Open 2", exact: true });
    const closed = state.getByRole("link", { name: "Closed 0", exact: true });
    const filters = page.getByRole("group", { name: "Discussion filters" });
    const sort = filters.getByRole("button", { name: "Sort discussions" });

    await expect(open).toHaveAttribute("aria-current", "page");
    const density = page.getByRole("radiogroup", { name: "List density" });
    for (const width of [1440, 1024, 768, 767, 640, 500, 430, 390, 320]) {
      await page.setViewportSize({ width, height: 900 });
      if (width >= 768) await expect(density).toBeVisible();
      else await expect(density).toHaveCount(0);
      await expect
        .poll(async () => {
          const [status, firstFilter, order, densityBounds] = await Promise.all(
            [
              closed.boundingBox(),
              filters.getByRole("button").first().boundingBox(),
              sort.boundingBox(),
              width >= 768 ? density.boundingBox() : null,
            ],
          );
          // A breakpoint can replace the first filter during measurement.
          if (
            !status ||
            !firstFilter ||
            !order ||
            (width >= 768 && !densityBounds)
          )
            return false;
          const center = (box: { y: number; height: number }) =>
            box.y + box.height / 2;
          return (
            firstFilter.x >= status.x + status.width &&
            Math.abs(center(firstFilter) - center(status)) <= 1 &&
            Math.abs(center(order) - center(status)) <= 1 &&
            order.x + order.width <= width &&
            (!densityBounds ||
              (densityBounds.x >= order.x + order.width &&
                densityBounds.x + densityBounds.width <= width &&
                Math.abs(center(densityBounds) - center(status)) <= 1))
          );
        })
        .toBe(true);
    }

    await expect(state.getByRole("group")).toHaveCSS("height", "28px");
    const more = filters.getByRole("button", { name: "More filters" });
    for (const button of [more, sort]) {
      await expect(button).toHaveCSS("height", "28px");
      await expect(button).toHaveCSS("width", "28px");
    }
    await closed.click();
    await expect(page).toHaveURL(/q=is%3Aclosed/);
    await expect(closed).toHaveAttribute("aria-current", "page");
    await expect(
      page.getByRole("link", { name: "Review navigation", exact: true }),
    ).toBeVisible();
  }
});

test("list density is adjustable on tablets and persists when the switcher is hidden", async ({
  page,
}) => {
  await fixture(page);
  await page.setViewportSize({ width: 768, height: 900 });
  await page.goto("/team/project/issues");
  const density = page.getByRole("radiogroup", { name: "List density" });
  const list = page.locator(".issue-list");
  await expect(list).toHaveAttribute("data-density", "default");
  await density
    .getByRole("radio", { name: "Comfortable", exact: true })
    .click();
  await expect(list).toHaveAttribute("data-density", "comfortable");
  await density.getByRole("radio", { name: "Compact", exact: true }).click();
  await expect(list).toHaveAttribute("data-density", "compact");

  await page.setViewportSize({ width: 767, height: 900 });
  await expect(density).toHaveCount(0);
  await page.goto("/team/project/pulls");
  await expect(density).toHaveCount(0);
  await expect(list).toHaveAttribute("data-density", "compact");

  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(
    density.getByRole("radio", { name: "Compact", exact: true }),
  ).toHaveAttribute("aria-checked", "true");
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
  test(`${view} navigation stays accessible on mobile when browser storage is denied`, async ({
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
    await selectDarkTheme(page);
    const navigation =
      view === "issues" ? "Issue navigation" : "Pull request navigation";
    const toggle = page.getByRole("button", { name: navigation, exact: true });
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await toggle.click();
    await expect(
      page.getByRole("navigation", { name: navigation }),
    ).toBeVisible();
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
