import { expect, test, type Page } from "@playwright/test";
import { fulfillIdleReads } from "./fixtures";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

type View = {
  id: string;
  name: string;
  query: string;
  sort: string;
  direction: string;
};
type Collection = { version: number; items: View[] };
async function fixture(
  page: Page,
  options?: { loseReply?: boolean; conflict?: boolean },
) {
  let collection: Collection = { version: 0, items: [] };
  let loseReply = options?.loseReply ?? false;
  const writes: Collection[] = [];
  const searches: URL[] = [];
  const unexpected: string[] = [];
  const repo = {
    id: "00000000-0000-4000-8000-000000000099",
    owner: "team",
    name: "project",
    description: "",
    access: "write",
    can_admin: true,
    can_maintain: true,
    archived: false,
    archive_version: 0,
    protection_version: 0,
    protected_branches: [],
  };
  await page.route("**/api/**", async (route) => {
    if (await fulfillIdleReads(route)) return;
    const url = new URL(route.request().url());
    const path = url.pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: { authenticated: true, mode: "local", user: null, csrf: null },
      });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [repo] } });
    if (path.endsWith("/issue-views")) {
      expect(route.request().headers()["x-crab-repository-id"]).toBe(repo.id);
      if (route.request().method() === "GET")
        return route.fulfill({ json: collection });
      const body = route.request().postDataJSON() as Collection;
      writes.push(body);
      if (options?.conflict)
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "conflict",
              message: "Views changed in another session",
            },
          },
        });
      if (JSON.stringify(collection.items) !== JSON.stringify(body.items)) {
        expect(body.version).toBe(collection.version);
        collection = { version: body.version + 1, items: body.items };
      }
      if (loseReply) {
        loseReply = false;
        return route.abort("connectionreset");
      }
      return route.fulfill({ json: collection });
    }
    if (path.endsWith("/issues/pins"))
      return route.fulfill({
        json: {
          version: 0,
          items: [
            {
              number: 1,
              title: "Pinned issue",
              state: "open",
              state_reason: null,
              author: { name: "Alice", profile: null },
              created_at: 1700000000000,
              comment_count: 0,
            },
          ],
          can_manage: false,
        },
      });
    if (path.endsWith("/issues")) {
      searches.push(url);
      return route.fulfill({
        json: {
          repository_id: repo.id,
          can_bulk_edit: false,
          items: [],
          next: null,
          counts: { open: 0, closed: 0, merged: 0 },
          matching: 0,
          authored_by_me: false,
          assigned_to_me: false,
          review_requested_from_me: false,
          navigation: { kind: "results" },
        },
      });
    }
    unexpected.push(path);
    return route.fulfill({
      status: 404,
      json: { error: { message: `Unexpected ${path}` } },
    });
  });
  return { writes, searches, unexpected, state: () => collection };
}

for (const width of [1740, 375])
  test(`private views save current filters, recover a lost reply, and survive reload at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const f = await fixture(page, { loseReply: true });
    await page.goto(
      "/team/project/issues?q=is%3Aissue+is%3Aopen+label%3Abug&sort=updated&direction=asc",
    );
    const heading = page.locator(".issues-heading");
    const pinned = page.getByRole("region", { name: "Pinned issues" });
    await expect(pinned).toBeVisible();
    const a = await heading.boundingBox(),
      b = await pinned.boundingBox();
    expect(b!.y - a!.y - a!.height).toBeGreaterThanOrEqual(16);
    const nav = page.getByRole("navigation", { name: "Issue navigation" });
    const planning = nav.getByRole("group", { name: "Planning" });
    await expect(planning.getByRole("link")).toHaveText([
      "Views",
      "Projects",
      "Milestones",
      "Labels",
    ]);
    const mentioned = new URL(
      (await nav
        .getByRole("link", { name: "Mentioned", exact: true })
        .getAttribute("href")) ?? "",
      "http://localhost",
    );
    expect(mentioned.searchParams.get("reason")).toBe("mention");
    expect(mentioned.searchParams.get("kind")).toBe("issue");
    await page.getByRole("button", { name: "Save view", exact: true }).click();
    await expect(page.getByLabel("Issue filters", { exact: true })).toHaveValue(
      "is:issue is:open label:bug",
    );
    await expectNoAccessibilityViolations(page);
    await page.getByLabel("View name", { exact: true }).fill("Bug triage");
    await page.getByRole("button", { name: "Save view", exact: true }).click();
    await expect(page.getByRole("alert")).toContainText("response was lost");
    await page.getByRole("button", { name: "Save view", exact: true }).click();
    await expect(
      page.getByRole("link", { name: "Bug triage", exact: true }),
    ).toBeVisible();
    expect(f.writes[1]).toEqual(f.writes[0]);
    expect(f.state().version).toBe(1);
    await page.reload();
    await expect(
      page.getByRole("link", { name: "Bug triage", exact: true }),
    ).toBeVisible();
    await expect(page.getByRole("form", { name: "New view" })).toHaveCount(0);
    await expectNoAccessibilityViolations(page);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await page.getByRole("link", { name: "Bug triage", exact: true }).click();
    await expect(
      page.getByRole("heading", { name: "All issues", exact: true }),
    ).toBeVisible();
    await expect
      .poll(() => f.searches.at(-1)?.searchParams.get("sort"))
      .toBe("updated");
    expect(f.searches.at(-1)?.searchParams.get("direction")).toBe("asc");
    await nav.getByRole("link", { name: "Views", exact: true }).click();
    await page.getByRole("button", { name: "Edit view Bug triage" }).click();
    await page.getByLabel("View name", { exact: true }).fill("Renamed triage");
    await page.getByRole("button", { name: "Save view", exact: true }).click();
    await expect(
      page.getByRole("link", { name: "Renamed triage", exact: true }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "Delete view Renamed triage" })
      .click();
    await expect(
      page.getByRole("heading", { name: "No views yet" }),
    ).toBeVisible();
    expect(f.state()).toEqual({ version: 3, items: [] });
    expect(f.unexpected).toEqual([]);
  });

test("view conflicts retain the draft and cannot replace the latest account collection", async ({
  page,
}) => {
  const f = await fixture(page, { conflict: true });
  await page.goto("/team/project/issues/views");
  await page.getByRole("button", { name: "New view", exact: true }).click();
  await page.getByLabel("View name", { exact: true }).fill("My draft");
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("another session");
  await expect(page.getByLabel("View name", { exact: true })).toHaveValue(
    "My draft",
  );
  await expect(
    page.getByRole("button", { name: "Save view", exact: true }),
  ).toBeDisabled();
  expect(f.state()).toEqual({ version: 0, items: [] });
});

test("private Views remain usable in dark mode on mobile", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 844 });
  await fixture(page);
  await page.goto("/team/project/issues/views");
  await selectDarkTheme(page);
  await page.getByRole("button", { name: "New view", exact: true }).click();
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
});

test("long view names and queries wrap within the mobile list", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 844 });
  await fixture(page);
  await page.goto("/team/project/issues/views");
  await page.getByRole("button", { name: "New view", exact: true }).click();
  const name = "A".repeat(80);
  await page.getByLabel("View name", { exact: true }).fill(name);
  await page
    .getByLabel("Issue filters", { exact: true })
    .fill("word".repeat(60));
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await expect(page.getByRole("link", { name, exact: true })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
});

test("account switch cannot join a delayed private view response or replay its collection", async ({
  page,
}) => {
  await fixture(page);
  const firstAccount = "01900000-0000-7000-8000-000000000501";
  const secondAccount = "01900000-0000-7000-8000-000000000502";
  let account = firstAccount;
  let releaseFirst: (() => Promise<void>) | undefined;
  let secondReads = 0;
  const writes: Collection[] = [];
  const privateView = (name: string, suffix: string): View => ({
    id: `01900000-0000-7000-8000-${suffix}`,
    name,
    query: "is:issue is:open",
    sort: "updated",
    direction: "desc",
  });
  let second: Collection = {
    version: 7,
    items: [privateView("Second account view", "000000000602")],
  };
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account,
        mode: "account",
        user: {
          issuer: "https://identity.test",
          subject: "same-provider-subject",
          name: account === firstAccount ? "First account" : "Second account",
        },
        csrf: `fixture-${account}`,
      },
    }),
  );
  await page.route("**/api/repos/team/project/issue-views*", (route) => {
    expect(route.request().headers()["x-crab-repository-id"]).toBe(
      "00000000-0000-4000-8000-000000000099",
    );
    if (route.request().method() === "PUT") {
      const input = route.request().postDataJSON() as Collection;
      expect(account).toBe(secondAccount);
      expect(route.request().headers()["x-csrf-token"]).toBe(
        `fixture-${secondAccount}`,
      );
      expect(input.version).toBe(second.version);
      writes.push(input);
      second = { version: input.version + 1, items: input.items };
      return route.fulfill({ json: second });
    }
    if (account === firstAccount) {
      releaseFirst = () =>
        route.fulfill({
          json: {
            version: 42,
            items: [
              privateView("First account private search", "000000000601"),
            ],
          },
        });
      return;
    }
    secondReads += 1;
    return route.fulfill({ json: second });
  });
  await page.goto("/team/project/issues/views");
  await expect.poll(() => !!releaseFirst).toBe(true);
  account = secondAccount;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second account");
  // Flush the actual account-keyed remount before delivering A's old response.
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await releaseFirst!();
  await expect(
    page.getByRole("list", { name: "Saved issue views" }),
  ).toBeVisible();
  await expect(
    page.getByText("First account private search", { exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("link", { name: "Second account view", exact: true }),
  ).toBeVisible();
  expect(secondReads).toBeGreaterThan(0);
  await page
    .getByRole("button", { name: "Edit view Second account view" })
    .click();
  await page
    .getByLabel("View name", { exact: true })
    .fill("Second account edited view");
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Second account edited view", exact: true }),
  ).toBeVisible();
  expect(writes).toHaveLength(1);
  expect(writes[0].items.map((view) => view.id)).toEqual([
    "01900000-0000-7000-8000-000000000602",
  ]);
});
