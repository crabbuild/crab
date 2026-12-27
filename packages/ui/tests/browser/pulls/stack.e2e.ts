import { chooseSelectOption } from "../select";
import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./fixture";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "../accessibility";

async function setup(page: Page, selectable = false) {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  function item(number: number, title: string, head: string, base: string) {
    return {
      ...pull,
      merge_requirements: {
        ...pull.merge_requirements,
        approvals: 1,
        checks: [],
        checks_satisfied: true,
        satisfied: true,
      },
      number,
      title,
      kind: "pull",
      rollup: null,
      labels: [],
      assignees: [],
      comment_count: 0,
      head_ref: "refs/heads/" + head,
      base_ref: "refs/heads/" + base,
    };
  }
  const pulls = [
    item(5, "Update the landing page", "docs-next", "main"),
    { ...item(4, "Document the CLI", "cli", "docs"), draft: true },
    item(3, "Add copyable examples", "examples", "guide"),
    item(2, "Write the setup guide", "guide", "docs"),
    item(1, "Build the docs layout", "docs", "main"),
  ];
  const searches: string[] = [];
  await page.route(
    (url) => /^\/api\/repos\/team\/project\/pulls\/\d+$/.test(url.pathname),
    (route) => {
      const number = Number(
        new URL(route.request().url()).pathname.split("/").pop(),
      );
      return route.fulfill({ json: pulls.find((p) => p.number === number) });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls",
    (route) => {
      const q = new URL(route.request().url()).searchParams.get("q");
      if (q) searches.push(q);
      const items = !q
        ? pulls
        : pulls.filter(
            (p) =>
              q.includes(`base:"${p.base_ref.slice("refs/heads/".length)}"`) ||
              [...q.matchAll(/head:"([^"]+)"/g)].some(([, prefix]) =>
                p.head_ref.slice("refs/heads/".length).startsWith(prefix),
              ),
          );
      return route.fulfill({
        json: {
          items,
          next: null,
          matching: items.length,
          counts: { open: items.length, closed: 0, merged: 0 },
          navigation: { kind: "results" },
          repository_id: fixture.lifecycle.repositoryId,
          can_bulk_edit: selectable,
        },
      });
    },
  );
  return { searches, pulls };
}

test("stack navigation preserves the list order and highlights the selected pull", async ({
  page,
}) => {
  const { searches } = await setup(page);
  await page.goto("/team/project/pulls");
  const rows = page.locator(".issue-list .issue-link");
  await expect(rows).toHaveText([
    "Update the landing page",
    "Build the docs layout",
    "Write the setup guide",
    "Add copyable examples",
    "Document the CLI",
  ]);
  await expect(
    page.getByRole("link", { name: "Parent pull request #2" }),
  ).toHaveAttribute("href", "/team/project/pull/2?stack=1");
  await expect(page.getByText("Draft", { exact: true })).toBeVisible();
  const toggle = page.getByRole("button", { name: /Stack of 4 pull requests/ });
  await toggle.click();
  await expect(rows).toHaveText([
    "Update the landing page",
    "Build the docs layout",
  ]);
  await toggle.click();
  expect(searches).toHaveLength(0);
  await rows.first().focus();
  await page.keyboard.press("j");
  await page.keyboard.press("j");
  await page.keyboard.press("k");
  await expect(rows.nth(1)).toBeFocused();
  await page.keyboard.press("j");
  await page.keyboard.press("Enter");
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(page).toHaveURL(/\/pull\/2\?stack=1$/);
  await expect(tree.locator('[aria-current="page"]')).toContainText(
    "Write the setup guide",
  );
  await expect(tree.getByRole("link")).toHaveText([
    /Build the docs layout/,
    /Write the setup guide/,
    /Add copyable examples/,
    /Document the CLI/,
  ]);
  expect(searches[0]).toBe('is:open (head:"docs" OR base:"guide")');
  expect(searches.length).toBeLessThanOrEqual(4);
  await page.setViewportSize({ width: 320, height: 800 });
  await selectDarkTheme(page);
  await expect(tree).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await tree.getByRole("link", { name: /Document the CLI/ }).press("Enter");
  await expect(tree.locator('[aria-current="page"]')).toContainText(
    "Document the CLI",
  );
});

test("stack reads wait for expansion and recover from failed searches", async ({
  page,
}) => {
  const { searches } = await setup(page);
  await page.goto("/team/project/pull/2");
  const button = page.getByRole("button", { name: "View stack" });
  await expect(button).toBeVisible();
  expect(searches).toHaveLength(0);
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/pulls",
    (route) =>
      route.fulfill({
        status: 503,
        json: { error: { message: "Search unavailable" } },
      }),
    { times: 1 },
  );
  await button.click();
  await expect(page.getByRole("alert")).toContainText("Search unavailable");
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(
    page.getByRole("navigation", { name: "Pull request stack" }),
  ).toBeVisible();
});

test("list layout keeps the original result order and persists without extra reads", async ({
  page,
}) => {
  const { searches } = await setup(page);
  await page.goto("/team/project/pulls");
  const layout = page.getByRole("radiogroup", { name: "Pull request layout" });
  await layout.getByRole("radio", { name: "List" }).click();
  const rows = page.locator(".issue-list .issue-link");
  await expect(rows).toHaveText([
    "Update the landing page",
    "Document the CLI",
    "Add copyable examples",
    "Write the setup guide",
    "Build the docs layout",
  ]);
  await page.reload();
  await expect(layout.getByRole("radio", { name: "List" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
  await layout.getByRole("radio", { name: "Tree" }).click();
  await page.setViewportSize({ width: 320, height: 800 });
  await selectDarkTheme(page);
  await expect(rows.nth(1)).toHaveText("Build the docs layout");
  await expectNoAccessibilityViolations(page);
  expect(
    await page
      .locator(".issue-list")
      .evaluate((list) => list.scrollWidth <= list.clientWidth),
  ).toBe(true);
  expect(searches).toHaveLength(0);
});

test("preview reads only the selected PR and returns focus on Escape", async ({
  page,
}) => {
  await setup(page);
  const reads: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (/\/pulls\/\d+$/.test(path)) reads.push(path);
  });
  await page.goto("/team/project/pulls");
  const button = page.getByRole("button", { name: "Preview pull request #4" });
  await expect(button).toBeVisible();
  expect(reads).toEqual([]);
  await button.click();
  const preview = page.getByRole("dialog", { name: "Preview pull request #4" });
  await expect(preview).toContainText("Document the CLI");
  await expect(preview.getByText("Draft · Merge requirements")).toBeVisible();
  await expect
    .poll(() =>
      preview
        .locator(".pull-overview-card")
        .evaluate((card) => card.scrollHeight <= card.clientHeight),
    )
    .toBe(true);
  await page.setViewportSize({ width: 320, height: 620 });
  await button.evaluate((el) => el.scrollIntoView({ block: "center" }));
  await expect
    .poll(() =>
      preview.evaluate((el) => {
        const bounds = el.getBoundingClientRect();
        return (
          bounds.top >= 0 &&
          bounds.bottom <= innerHeight &&
          el.scrollWidth <= el.clientWidth
        );
      }),
    )
    .toBe(true);
  expect(reads).toEqual(["/api/repos/team/project/pulls/4"]);
  await page.keyboard.press("Escape");
  await expect(button).toBeFocused();
  await expect(
    page.getByRole("link", { name: "Files changed in pull request #4" }),
  ).toHaveAttribute("href", "/team/project/pull/4/files");
});

test("bulk selection follows visible stacks and skips folded children", async ({
  page,
}) => {
  await setup(page, true);
  const selections: string[][] = [];
  await page.route("**/discussions/selection?**", (route) => {
    const ids = new URL(route.request().url()).searchParams
      .get("items")!
      .split(",")
      .map((item) => item.split(":")[1]);
    selections.push(ids);
    return route.fulfill({ json: { items: [] } });
  });
  await page.goto("/team/project/pulls");
  const stack = page.getByRole("button", { name: /Stack of 4 pull requests/ });
  await stack.click();
  const all = page.getByRole("checkbox", {
    name: "Select all visible pull requests",
  });
  await all.click();
  await expect.poll(() => selections.at(-1)).toEqual(["5", "1"]);
  await expect(stack).toBeDisabled();
  await all.click();
  await stack.click();
  await page.getByRole("checkbox", { name: /Select pull request #1/ }).click();
  await page
    .getByRole("checkbox", { name: /Select pull request #3/ })
    .click({ modifiers: ["Shift"] });
  await expect.poll(() => selections.at(-1)).toEqual(["1", "2", "3"]);
});

test("stack snapshots check only visible relatives on demand and lead to the parent", async ({
  page,
}) => {
  await setup(page);
  const reads: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (/\/pulls\/[1345]$/.test(path)) reads.push(path.slice(-1));
  });
  await page.goto("/team/project/pull/2?stack=1");
  const check = page.getByRole("button", { name: "Check readiness (3)" });
  await expect(check).toBeVisible();
  expect(reads).toEqual([]);
  await check.click();
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(tree.getByText("After #2")).toBeVisible();
  await expect(tree.getByText("Draft", { exact: true })).toBeVisible();
  await expect.poll(() => reads.sort()).toEqual(["1", "3", "4"]);
  await expect(
    page.getByRole("link", { name: "Review #1 first" }),
  ).toHaveAttribute("href", "/team/project/pull/1?stack=1#merge-requirements");
});
test("PR commands leave editors alone and open the review form without submitting", async ({
  page,
}) => {
  await setup(page);
  await page.goto("/team/project/pull/2");
  const input = page.getByRole("combobox", { name: "Find a command" });
  await page.locator("#pull-comment").press("Alt+Shift+p");
  await expect(input).toHaveCount(0);
  await page.getByRole("button", { name: "PR commands" }).focus();
  await page.keyboard.press("Alt+Shift+p");
  await expect(input).toBeFocused();
  await input.press("ArrowDown");
  await expect(page.getByRole("option", { selected: true })).toHaveText(
    "Commits",
  );
  await input.fill("files");
  await input.press("Enter");
  await expect(
    page.getByRole("button", { name: "Review changes" }),
  ).toBeEnabled();
  await page.keyboard.press("Alt+Shift+p");
  await input.fill("review changes");
  await input.press("Enter");
  await expect(
    page.getByRole("button", { name: "Submit review" }),
  ).toBeVisible();
});

test("stack connectors meet at each parent and stop at the last visible sibling", async ({
  page,
}) => {
  await setup(page);
  await page.goto("/team/project/pull/2?stack=1");
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(tree.getByRole("link")).toHaveCount(4);

  async function checkLines() {
    const gaps = await tree.evaluate((nav) => {
      const gaps: number[] = [];
      for (const row of nav.querySelectorAll(".pull-stack-row")) {
        const line = getComputedStyle(row, "::after");
        const children = row.nextElementSibling;
        if (!children) {
          if (line.content !== "none")
            throw Error("Line continues below a leaf");
          continue;
        }
        const anchor = row
          .querySelector("button, .pull-status-icon svg")!
          .getBoundingClientRect();
        const box = row.getBoundingClientRect();
        const x = box.left + parseFloat(line.left);
        gaps.push(
          x - (anchor.left + anchor.width / 2),
          box.top +
            parseFloat(line.top) +
            parseFloat(line.height) -
            children.getBoundingClientRect().top,
        );
        for (const item of children.children) {
          const elbow = getComputedStyle(item, "::before");
          const continuation = getComputedStyle(item, "::after");
          const edge = item.getBoundingClientRect();
          const target = item
            .querySelector("button, a")!
            .getBoundingClientRect();
          gaps.push(
            edge.left - x,
            edge.left + parseFloat(elbow.width) - target.left,
          );
          if (item.nextElementSibling)
            gaps.push(parseFloat(continuation.height) - edge.height);
          else if (continuation.content !== "none")
            throw Error("Line continues past the last sibling");
        }
      }
      return gaps;
    });
    expect(gaps.length).toBeGreaterThan(0);
    expect(Math.max(...gaps.map(Math.abs))).toBeLessThan(1);
  }

  await checkLines();
  await page.setViewportSize({ width: 320, height: 800 });
  await tree.getByRole("button", { name: "Dependents of #2" }).click();
  await checkLines();
  await page.getByRole("button", { name: "Needs attention" }).click();
  await checkLines();
});

test("filtering a folded stack shows the path to a draft without fetching it", async ({
  page,
}) => {
  const { searches } = await setup(page);
  const reads: string[] = [];
  page.on("request", (request) => {
    if (/\/pulls\/[134]$/.test(new URL(request.url()).pathname))
      reads.push(request.url());
  });
  await page.goto("/team/project/pull/2?stack=1");
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  const fold = tree.getByRole("button", { name: "Dependents of #1" });
  const filter = page.getByRole("button", { name: "Needs attention" });
  await fold.click();
  await expect(tree.getByRole("link")).toHaveCount(1);
  await filter.click();
  await expect(tree.getByRole("link")).toHaveText([
    /Build the docs layout/,
    /Document the CLI/,
  ]);
  await filter.click();
  await expect(fold).toHaveAttribute("aria-expanded", "false");
  expect(reads).toEqual([]);
  const count = searches.length;
  await page.getByRole("button", { name: "Check readiness (3)" }).click();
  await expect(page.getByText("3 met", { exact: true })).toBeVisible();
  await fold.click();
  await expect(tree.getByText("Requirements met")).toHaveCount(3);
  expect(reads).toHaveLength(3);
  expect(searches).toHaveLength(count);
  await page.getByRole("button", { name: "Refresh stack" }).click();
  await expect(
    page.getByRole("button", { name: "Check readiness (3)" }),
  ).toBeVisible();
  expect(searches.length).toBeGreaterThan(count);
  expect(reads).toHaveLength(3);
});

test("unavailable and retargeted PRs never count as passing", async ({
  page,
}) => {
  const { pulls } = await setup(page);
  await page.route(
    (url) => url.pathname.endsWith("/pulls/1"),
    (route) =>
      route.fulfill({
        status: 503,
        json: { error: { message: "Unavailable" } },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/pulls/3"),
    (route) =>
      route.fulfill({
        json: {
          ...pulls.find((item) => item.number === 3),
          base_ref: "refs/heads/main",
        },
      }),
  );
  await page.goto("/team/project/pull/2?stack=1");
  await page.getByRole("button", { name: "Check readiness (3)" }).click();
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(tree.getByText("Unavailable")).toBeVisible();
  await expect(tree.getByText("Branch changed")).toBeVisible();
  await expect(page.getByText("3 need attention")).toBeVisible();
});

test("a child links to its parent and previews a single rebase with dependent PRs", async ({
  page,
}) => {
  const { pulls } = await setup(page);
  const child = pulls.find((item) => item.number === 2)!;
  const update = {
    request_id: "019b21da-55c0-7000-8000-000000000127",
    version: child.version,
    head_oid: child.head_oid,
    base_oid: child.base_oid,
  };
  const writes: unknown[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/pulls/2"),
    (route) =>
      route.fulfill({
        json: { ...child, can_merge: true, can_update_branch: true },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/branches/deletion"),
    (route) => route.fulfill({ json: { retarget: null } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/pulls/2/update-branch"),
    (route) => {
      if (route.request().method() === "POST") {
        writes.push(route.request().postDataJSON());
        return route.fulfill({ json: { commit: "c".repeat(40) } });
      }
      return route.fulfill({ json: { update: writes.length ? null : update } });
    },
  );
  await page.goto("/team/project/pull/2?stack=1");
  await expect(
    page.getByRole("link", { name: "Review parent #1" }),
  ).toHaveAttribute("href", "/team/project/pull/1?stack=1");
  await expect(page.getByText("Stacked change", { exact: true })).toBeVisible();
  const review = page.getByRole("button", { name: "Review rebase" });
  await review.click();
  const dialog = page.getByRole("dialog", { name: "Rebase branch" });
  await expect(dialog).toContainText("Start with #3");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(review).toBeFocused();
  expect(writes).toEqual([]);
  await review.click();
  await dialog.getByRole("button", { name: "Rebase branch" }).click();
  await expect.poll(() => writes).toEqual([{ ...update, method: "rebase" }]);
  await expect(review).toBeHidden();
});

test("Stacks focuses the page on related pulls and starts a compact file review", async ({
  page,
}) => {
  const { searches } = await setup(page, true);
  await page.goto("/team/project/pulls");
  const stacks = page.getByRole("radio", { name: "Stacks" });
  await stacks.click();
  await page.reload();
  await expect(stacks).toHaveAttribute("aria-checked", "true");
  const rows = page.locator(".issue-list .issue-link");
  await expect(rows).toHaveText([
    "Build the docs layout",
    "Write the setup guide",
    "Add copyable examples",
    "Document the CLI",
  ]);
  await expect(
    page.getByRole("checkbox", { name: "Select all visible pull requests" }),
  ).toBeVisible();
  const fold = page.getByRole("button", { name: /Stack of 4 pull requests/ });
  await fold.click();
  await expect(rows).toHaveCount(1);
  await fold.click();
  await page.setViewportSize({ width: 320, height: 800 });
  await expectNoAccessibilityViolations(page);
  expect(searches).toEqual([]);
  await page.getByRole("link", { name: /Review stack from #1/ }).click();
  await expect(page).toHaveURL(/\/pull\/1\/files\?stack=compact$/);
  await expect(
    page.getByRole("button", { name: "Previous pull request in stack" }),
  ).toBeDisabled();
  await page
    .getByRole("button", { name: "Next pull request in stack" })
    .click();
  await expect(page).toHaveURL(/\/pull\/2\/files\?stack=compact$/);
  await expect(
    page.getByRole("button", { name: /Switch pull request in stack, 2\/4/ }),
  ).toBeVisible();
  await expect(
    page.getByRole("navigation", { name: "Pull request stack" }),
  ).toBeHidden();
});

test("the switcher keeps the review tab, drops thread context and respects editor focus", async ({
  page,
}) => {
  const { searches, pulls } = await setup(page);
  pulls[1].title = "Very long title ".repeat(14);
  await page.goto("/team/project/pull/2?stack=1");
  const trigger = page.getByRole("button", {
    name: /Switch pull request in stack, 2\/4/,
  });
  await expect(trigger).toBeVisible();
  const count = searches.length;
  await page.getByRole("button", { name: "Hide stack" }).click();
  await page.locator("#pull-comment").press("Shift+j");
  await expect(page).toHaveURL(/\/pull\/2\?stack=compact$/);
  await page.setViewportSize({ width: 320, height: 640 });
  await selectDarkTheme(page);
  await trigger.click();
  const dialog = page.getByRole("dialog", { name: "Switch pull request" });
  await expect(dialog.locator('[aria-current="page"]')).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(
    dialog.getByRole("link", { name: /Add copyable examples/ }),
  ).toBeFocused();
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(trigger).toBeFocused();
  expect(searches).toHaveLength(count);
  await page.goto(
    "/team/project/pull/2/files?stack=compact&threads=unresolved",
  );
  await trigger.click();
  await dialog.getByRole("link", { name: /Add copyable examples/ }).click();
  await expect(page).toHaveURL(/\/pull\/3\/files\?stack=compact$/);
  await expect(
    page.getByRole("button", { name: /Switch pull request in stack, 3\/4/ }),
  ).toBeVisible();
  await page.keyboard.press("Shift+k");
  await expect(trigger).toBeVisible();
  await page
    .getByRole("navigation", { name: "Pull request", exact: true })
    .getByRole("link", { name: "Conversation" })
    .click();
  await expect(page).toHaveURL(/\/pull\/2\?stack=compact$/);
  await trigger.press("Shift+j");
  await expect(page).toHaveURL(/\/pull\/3\?stack=compact$/);
});

test("Add to stack proposes the selected local branch and waits for a new head", async ({
  page,
}) => {
  const { pulls } = await setup(page);
  const base = "refs/heads/guide";
  const head = "refs/heads/guide-next";
  const parent = pulls.find((p) => p.number === 2)!;
  const child = {
    ...parent,
    number: 6,
    title: "Extend the guide",
    base_ref: base,
    head_ref: head,
    base_oid: parent.head_oid,
    head_oid: "c".repeat(40),
  };
  await page.route(
    (url) => url.pathname.endsWith("/project/refs"),
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: parent.base_oid },
          generation: 2,
          refs: [
            { name: "refs/heads/main", oid: parent.base_oid },
            { name: base, oid: child.base_oid },
            { name: head, oid: child.head_oid },
          ],
        },
      }),
  );
  const comparisons: string[] = [];
  await page.route("**/project/changes?**", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const rev = params.get("rev");
    if (rev === parent.head_oid) return route.fallback();
    if (rev !== child.head_oid) {
      comparisons.push(rev!);
      expect(params.get("base")).toBe(base);
    }
    return route.fulfill({
      json: {
        base: child.base_oid,
        base_tip: child.base_oid,
        commit: child.head_oid,
        changes: [],
        generation: 2,
      },
    });
  });
  await page.route(
    (url) => url.pathname.endsWith("/project/pulls"),
    (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      expect(route.request().postDataJSON()).toMatchObject({
        base_ref: base,
        head_ref: head,
        expected: { base_oid: child.base_oid, head_oid: child.head_oid },
      });
      pulls.push(child);
      return route.fulfill({ status: 201, json: child });
    },
  );
  await page.goto("/team/project/pull/2?stack=1");
  await page.getByRole("link", { name: "Add to stack" }).click();
  await expect(page.getByLabel("base:")).toHaveText("guide");
  const compare = page.getByLabel("compare:");
  await expect(compare).toHaveText("Choose a branch");
  expect(comparisons).toEqual([]);
  await chooseSelectOption(compare, head);
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill(child.title);
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/pull\/6\?stack=1$/);
  await expect(
    page
      .getByRole("navigation", { name: "Pull request stack" })
      .locator('[aria-current="page"]'),
  ).toContainText("After #2");
  expect(comparisons).toEqual([head]);
});

test("a saved Stacks layout keeps unrelated results out of bulk selection", async ({
  page,
}) => {
  const { pulls } = await setup(page, true);
  await page.goto("/team/project/pulls");
  await page.getByRole("radio", { name: "Stacks" }).click();
  pulls.splice(1);
  await page.reload();
  await expect(
    page.getByRole("heading", { name: "No stacks on this page" }),
  ).toBeVisible();
  await expect(
    page.getByRole("checkbox", { name: "Select all visible pull requests" }),
  ).toBeDisabled();
  await page.getByRole("radio", { name: "List" }).click();
  await expect(page.locator(".issue-link")).toHaveText(
    "Update the landing page",
  );
});

test("a fork can join a stack but cannot be proposed as a local base", async ({
  page,
}) => {
  const { pulls } = await setup(page);
  const pull = pulls.find((item) => item.number === 3)!;
  Object.assign(pull, {
    head_repository: { id: "fork", owner: "alice", name: "example" },
  });
  await page.goto("/team/project/pull/3?stack=1");
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(tree.locator('[aria-current="page"]')).toContainText(
    "alice/example:examples",
  );
  await expect(page.getByRole("link", { name: "Add to stack" })).toHaveCount(0);
  await page
    .getByRole("button", { name: /Switch pull request in stack/ })
    .click();
  await expect(
    page.getByRole("dialog", { name: "Switch pull request" }),
  ).toBeVisible();
  await expect(page.getByRole("link", { name: "Add to stack" })).toHaveCount(0);
});

test("the last open child links to the merged parent confirmed by the base check", async ({
  page,
}) => {
  const { pulls } = await setup(page);
  const child = pulls.find((pull) => pull.number === 3)!;
  pulls.splice(0, pulls.length, child);
  await page.route(
    (url) => url.pathname.endsWith("/pulls/3"),
    (route) =>
      route.fulfill({
        json: { ...child, can_merge: true, can_update_branch: true },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/pulls/3/update-branch"),
    (route) => route.fulfill({ json: { update: null } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/branches/deletion"),
    (route) =>
      route.fulfill({
        json: {
          retarget: {
            pull: 2,
            base_ref: "refs/heads/docs",
            pulls: [3],
            token: "matched",
          },
        },
      }),
  );
  await page.goto("/team/project/pull/3?stack=compact");
  const header = page.locator(".pull-header-shell");
  await expect(
    header.getByRole("link", { name: "#2", exact: true }),
  ).toHaveAttribute("href", "/team/project/pull/2");
  await expect(header).toContainText(
    "#2 merged into docs. Check the base before continuing.",
  );
  await expect(
    header.getByRole("group", { name: "Stack navigation" }),
  ).toHaveCount(0);
});
