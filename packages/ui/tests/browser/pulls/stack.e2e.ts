import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./fixture";
import { selectDarkTheme } from "../accessibility";

async function setup(page: Page) {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  function item(number: number, title: string, head: string, base: string) {
    return {
      ...pull,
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
          can_bulk_edit: false,
        },
      });
    },
  );
  return searches;
}

test("stack navigation preserves the list order and highlights the selected pull", async ({
  page,
}) => {
  const searches = await setup(page);
  await page.goto("/team/project/pulls");
  const tree = page.getByRole("navigation", { name: "Pull request stack" });
  await expect(tree.getByRole("link")).toHaveText([
    /Build the docs layout/,
    /Write the setup guide/,
    /Add copyable examples/,
    /Document the CLI/,
  ]);
  await expect(tree.locator("ul ul ul > li")).toHaveText(
    /Add copyable examples/,
  );
  await expect(tree.getByText("Draft")).toBeVisible();
  await expect(page.locator(".issue-list .issue-link").first()).toHaveText(
    "Update the landing page",
  );
  const toggle = page.getByRole("button", { name: /Stacked pull requests/ });
  await toggle.click();
  await expect(tree).toBeHidden();
  await toggle.click();
  expect(searches).toHaveLength(0);
  await tree.getByRole("link", { name: /Write the setup guide/ }).click();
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
  const searches = await setup(page);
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
