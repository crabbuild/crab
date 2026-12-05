import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
import { expectNoAccessibilityViolations } from "./accessibility";

async function mockOverview(page: Page) {
  await page.route(
    (url) =>
      [
        "/api/repos/team/project/tree",
        "/api/repos/team/project/tree-attribution",
        "/api/repos/team/project/commit",
      ].includes(url.pathname),
    (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path.endsWith("/tree"))
        return route.fulfill({
          json: {
            items: [],
            next: null,
            commit: "a".repeat(40),
            directory_oid: "b".repeat(40),
            generation: 1,
          },
        });
      if (path.endsWith("/tree-attribution"))
        return route.fulfill({
          json: {
            state: "ready",
            items: [],
            commit: "a".repeat(40),
            directory_oid: "b".repeat(40),
            generation: 1,
          },
        });
      return route.fulfill({
        json: {
          oid: "a".repeat(40),
          tree: "b".repeat(40),
          parents: [],
          author: "Alice",
          author_seconds: 1_700_000_000,
          message: "Initial commit",
        },
      });
    },
  );
}

for (const width of [1740, 375]) {
  test(`repository stars recover lost replies and persist at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const { lifecycle } = await mockPullRequest(page);
    await mockOverview(page);
    let current = { count: 0, starred: false, version: 0 };
    let loseReply = true;
    await page.route(
      (url) => url.pathname === "/api/repos/team/project/star",
      (route) => {
        if (route.request().method() === "GET")
          return route.fulfill({ json: current });
        expect(route.request().headers()["x-crab-repository-id"]).toBe(
          lifecycle.repositoryId,
        );
        const desired = route.request().postDataJSON();
        if (desired.starred !== current.starred) {
          expect(desired.version).toBe(current.version);
          current = {
            count: desired.starred ? 1 : 0,
            starred: desired.starred,
            version: current.version + 1,
          };
        }
        if (loseReply) {
          loseReply = false;
          return route.abort("failed");
        }
        return route.fulfill({ json: current });
      },
    );
    await page.goto("/team/project");
    const header = page.locator(".repo-header-actions");
    await expect(
      header.getByRole("button", { name: "Watch", exact: true }),
    ).toBeVisible();
    await expect(
      header.getByRole("button", { name: "Fork repository" }),
    ).toBeVisible();
    const star = header.getByRole("button", {
      name: "Star repository",
      exact: true,
    });
    await star.click();
    await expect(header.getByRole("alert")).toContainText("response was lost");
    await expect(star).toHaveAttribute("aria-pressed", "false");
    await star.click();
    const unstar = header.getByRole("button", { name: "Unstar repository" });
    await expect(unstar).toHaveText("Starred1");
    await page.reload();
    await expect(unstar).toHaveAttribute("aria-pressed", "true");
    await unstar.click();
    await expect(star).toHaveText("Star0");
    expect(current).toEqual({ count: 0, starred: false, version: 2 });
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBe(width);
    await expectNoAccessibilityViolations(page);
    await page.screenshot({
      path: test.info().outputPath("repository-actions-light.png"),
    });
    await page.emulateMedia({ colorScheme: "dark" });
    await expectNoAccessibilityViolations(page);
    await page.screenshot({
      path: test.info().outputPath("repository-actions-dark.png"),
    });
  });
}

test("an unreadable star count can be reloaded without disabling the repository", async ({
  page,
}) => {
  await mockPullRequest(page);
  await mockOverview(page);
  let available = false;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/star",
    (route) =>
      available
        ? route.fulfill({ json: { count: 5, starred: false, version: 0 } })
        : route.fulfill({
            status: 503,
            json: { error: { message: "Star storage is unavailable" } },
          }),
  );
  await page.goto("/team/project");
  const header = page.locator(".repo-header-actions");
  await expect(header.getByRole("alert")).toHaveText(
    "Star storage is unavailable",
  );
  await expect(
    page.getByRole("heading", { name: "project", exact: true }),
  ).toBeVisible();
  available = true;
  await header.getByRole("button", { name: "Reload stars" }).click();
  await expect(
    header.getByRole("button", { name: "Star repository" }),
  ).toHaveText("Star5");
});

test("a stale star choice reloads the current version before another change", async ({
  page,
}) => {
  await mockPullRequest(page);
  await mockOverview(page);
  let current = { count: 0, starred: false, version: 0 };
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/star",
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({ json: current });
      const desired = route.request().postDataJSON();
      if (desired.version === 0) {
        current = { count: 3, starred: false, version: 2 };
        return route.fulfill({
          status: 409,
          json: {
            error: { code: "conflict", message: "Newer preference saved" },
          },
        });
      }
      expect(desired).toEqual({ starred: true, version: 2 });
      current = { count: 4, starred: true, version: 3 };
      return route.fulfill({ json: current });
    },
  );
  await page.goto("/team/project");
  const header = page.locator(".repo-header-actions");
  const star = header.getByRole("button", { name: "Star repository" });
  await star.click();
  await expect(star).toBeDisabled();
  await expect(header.getByRole("alert")).toHaveText("Newer preference saved");
  await header.getByRole("button", { name: "Reload stars" }).click();
  await expect(star).toHaveText("Star3");
  await star.click();
  await expect(
    header.getByRole("button", { name: "Unstar repository" }),
  ).toHaveText("Starred4");
});
