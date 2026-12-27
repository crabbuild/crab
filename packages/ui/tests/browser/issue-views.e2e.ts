import { expect, test, type Page } from "@playwright/test";
import { fulfillIdleReads } from "./fixtures";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

type View = {
  id: string;
  name: string;
  icon: string;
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
    if (path.endsWith("/discussion-search")) {
      expect(route.request().method()).toBe("GET");
      const query = url.searchParams.get("query") ?? "";
      const cursor = Number(url.searchParams.get("cursor"));
      expect(cursor).toBeGreaterThanOrEqual(0);
      expect(cursor).toBeLessThanOrEqual(query.length);
      return route.fulfill({
        json: { start: cursor, end: cursor, items: [], error: null },
      });
    }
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
          items: [
            {
              kind: "issue",
              number: 7,
              version: 0,
              title: url.searchParams.get("q")?.includes("label:bug")
                ? "Bug to triage"
                : "Preview issue",
              state: "open",
              state_reason: null,
              closed_at: null,
              created_at: 1700000000000,
              author: { name: "Alice", profile: null },
              labels: [],
              assignees: [],
              comment_count: 0,
              reaction_count: 0,
            },
          ],
          next: url.searchParams.has("before") ? null : "next-page",
          counts: { open: 0, closed: 0, merged: 0 },
          matching: 1,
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

async function applySearch(page: Page, query: string) {
  const search = page.getByRole("combobox", {
    name: "Search issues",
    exact: true,
  });
  await search.fill(query);
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await expect(search).toHaveValue(query);
}
async function save(page: Page, name: string, icon?: string) {
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await page.getByLabel("View name", { exact: true }).fill(name);
  if (icon) {
    await page
      .getByRole("button", { name: "Choose view icon: Bookmark", exact: true })
      .click();
    const picker = page.getByRole("dialog", {
      name: "Choose a view icon",
      exact: true,
    });
    await expectNoAccessibilityViolations(page);
    await page.screenshot({
      path: test.info().outputPath("view-icon-picker.png"),
    });
    await picker.getByLabel(`${icon} icon`, { exact: true }).click();
    await expect(
      page.getByRole("button", {
        name: `Choose view icon: ${icon}`,
        exact: true,
      }),
    ).toBeFocused();
    await expect(page.getByLabel("View name", { exact: true })).toHaveValue(
      name,
    );
  }
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Save view", exact: true })
    .click();
}
for (const width of [1740, 375])
  test(`preview filters before saving private views on demand at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const f = await fixture(page, { loseReply: true });
    await page.goto("/team/project/issues/views");
    await expect(
      page.getByRole("link", { name: "Preview issue", exact: true }),
    ).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    const query = "is:issue is:open label:bug";
    await page
      .getByRole("combobox", { name: "Search issues", exact: true })
      .fill(query);
    await expect(
      page.getByRole("button", { name: "Save view", exact: true }),
    ).toBeDisabled();
    await applySearch(page, query);
    await expect(
      page.getByRole("link", { name: "Bug to triage", exact: true }),
    ).toBeVisible();
    expect(new URL(page.url()).pathname).toBe("/team/project/issues/views");
    expect(f.writes).toEqual([]);
    const control = await page
      .getByRole("combobox", { name: "Saved view", exact: true })
      .boundingBox();
    const privacy = await page
      .getByText("Only you", { exact: true })
      .boundingBox();
    const label = await page.locator('label[for$="-saved"]').boundingBox();
    const aligned = width > 600 ? control! : label!;
    expect(
      Math.abs(
        privacy!.y + privacy!.height / 2 - aligned.y - aligned.height / 2,
      ),
    ).toBeLessThanOrEqual(1);
    if (width > 600)
      expect(privacy!.x - control!.x - control!.width).toBeGreaterThanOrEqual(
        8,
      );
    else expect(control!.y).toBeGreaterThan(privacy!.y + privacy!.height);
    await page.getByRole("button", { name: "Sort discussions" }).click();
    await page
      .getByRole("menuitemradio", { name: "Updated", exact: true })
      .click();
    await page.getByRole("button", { name: "Sort discussions" }).click();
    await page
      .getByRole("menuitemradio", { name: "Oldest first", exact: true })
      .click();
    await page.getByRole("link", { name: "Older results →" }).click();
    await expect
      .poll(() => new URL(page.url()).searchParams.get("before"))
      .toBe("next-page");
    expect(new URL(page.url()).pathname).toBe("/team/project/issues/views");
    await page.getByRole("link", { name: "Back to first page" }).click();
    await save(page, "Bug triage", "Bug");
    await expect(page.getByRole("alert")).toContainText("response was lost");
    await expect(page.getByRole("dialog")).toContainText(
      "Sort: updated · Ascending",
    );
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "Save view", exact: true })
      .click();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(
      page.getByRole("combobox", { name: "Saved view", exact: true }),
    ).toContainText("Bug triage");
    expect(f.writes[1]).toEqual(f.writes[0]);
    expect(f.state()).toMatchObject({
      version: 1,
      items: [
        {
          name: "Bug triage",
          icon: "bug",
          query,
          sort: "updated",
          direction: "asc",
        },
      ],
    });
    await page.reload();
    await expect(
      page.getByRole("combobox", { name: "Saved view", exact: true }),
    ).toContainText("Bug triage");
    await expect(
      page
        .getByRole("combobox", { name: "Saved view", exact: true })
        .locator("svg.lucide-bug"),
    ).toHaveCount(1);
    await expectNoAccessibilityViolations(page);
    await page.screenshot({ path: test.info().outputPath("saved-view.png") });
    await applySearch(page, "is:issue is:closed");
    await expect(
      page.getByText("Unsaved changes", { exact: true }),
    ).toBeVisible();
    expect(f.writes).toHaveLength(2);
    await page.getByRole("button", { name: "Save view", exact: true }).click();
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    expect(f.writes).toHaveLength(2);
    await save(page, "Closed bugs");
    expect(f.state().items).toHaveLength(1);
    expect(f.state().items[0].query).toBe("is:issue is:closed");
    expect(f.state().items[0]).toMatchObject({ icon: "bug" });
    await page.getByRole("button", { name: "New view", exact: true }).click();
    await expect(
      page.getByRole("combobox", { name: "Saved view", exact: true }),
    ).toContainText("Unsaved view");
    await page.screenshot({ path: test.info().outputPath("unsaved-view.png") });
    await page
      .getByRole("combobox", { name: "Saved view", exact: true })
      .click();
    await page
      .getByRole("option", { name: "Closed bugs", exact: true })
      .click();
    await expect(
      page.getByRole("combobox", { name: "Search issues", exact: true }),
    ).toHaveValue("is:issue is:closed");
    await page.getByRole("button", { name: "Delete view Closed bugs" }).click();
    await expect(
      page.getByText("No saved views yet", { exact: true }),
    ).toBeVisible();
    expect(f.state()).toEqual({ version: 3, items: [] });
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    expect(f.unexpected).toEqual([]);
  });

test("Save view from Issues retains applied filters and opens naming only on demand", async ({
  page,
}) => {
  const f = await fixture(page);
  await page.goto(
    "/team/project/issues?q=is%3Aissue+label%3Abug&sort=updated&direction=asc",
  );
  const heading = page.locator(".issues-heading"),
    pinned = page.getByRole("region", { name: "Pinned issues" });
  await expect(pinned).toBeVisible();
  const a = await heading.boundingBox(),
    b = await pinned.boundingBox();
  expect(b!.y - a!.y - a!.height).toBeGreaterThanOrEqual(16);
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await expect(page.getByRole("dialog")).toContainText("is:issue label:bug");
  expect(f.writes).toEqual([]);
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Bug to triage", exact: true }),
  ).toBeVisible();
});

test("view conflicts retain the draft and cannot replace the latest account collection", async ({
  page,
}) => {
  const f = await fixture(page, { conflict: true });
  await page.goto("/team/project/issues/views");
  await save(page, "My draft");
  await expect(page.getByRole("alert")).toContainText("another session");
  await expect(page.getByLabel("View name", { exact: true })).toHaveValue(
    "My draft",
  );
  await expect(
    page
      .getByRole("dialog")
      .getByRole("button", { name: "Save view", exact: true }),
  ).toBeDisabled();
  expect(f.state()).toEqual({ version: 0, items: [] });
});

test("private view preview and long names remain usable in dark mode on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 844 });
  await fixture(page);
  await page.goto("/team/project/issues/views");
  await selectDarkTheme(page);
  await applySearch(page, "word".repeat(60));
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await page.getByLabel("View name", { exact: true }).fill("A".repeat(80));
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Save view", exact: true })
    .click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    375,
  );
});

test("icon picker supports keyboard selection and cancel leaves private views unchanged", async ({
  page,
}) => {
  const f = await fixture(page);
  await page.goto("/team/project/issues/views");
  await page.getByRole("button", { name: "Save view", exact: true }).click();
  await page.getByLabel("View name", { exact: true }).fill("Draft with icon");
  const trigger = page.getByRole("button", {
    name: "Choose view icon: Bookmark",
    exact: true,
  });
  await trigger.focus();
  await page.keyboard.press("Enter");
  await page.getByLabel("Bookmark icon", { exact: true }).focus();
  await page.keyboard.press("ArrowRight");
  await expect(page.getByLabel("Bug icon", { exact: true })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("button", { name: "Choose view icon: Bug", exact: true }),
  ).toBeFocused();
  await expect(page.getByLabel("View name", { exact: true })).toHaveValue(
    "Draft with icon",
  );
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  expect(f.writes).toEqual([]);
});

test("repository views are isolated from private filters and persist on reload", async ({
  page,
}) => {
  const personal = await fixture(page);
  let shared: Collection = { version: 0, items: [] };
  await page.route(
    (url) => url.pathname.endsWith("/issue-views/shared"),
    (route) => {
      if (route.request().method() === "PUT") {
        const body = route.request().postDataJSON() as Collection;
        expect(body.version).toBe(shared.version);
        shared = { version: shared.version + 1, items: body.items };
      }
      return route.fulfill({ json: shared });
    },
  );
  await page.goto("/team/project/issues/views?q=personal");
  const visibility = page.getByRole("radiogroup", { name: "View visibility" });
  await visibility.getByRole("radio", { name: "Repository" }).click();
  await expect(page.getByText("Members", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("combobox", { name: "Search issues", exact: true }),
  ).toHaveValue("is:issue is:open");
  await applySearch(page, "is:blocked OR has:sub-issue");
  await save(page, "Release risks");
  const saved = page.getByRole("combobox", { name: "Saved view", exact: true });
  await expect(saved).toContainText("Release risks");
  expect(shared.items).toMatchObject([
    { query: "is:blocked OR has:sub-issue" },
  ]);
  await page.reload();
  await expect(saved).toContainText("Release risks");
  await visibility.getByRole("radio", { name: "Personal" }).click();
  await expect(page.getByText("No saved views yet")).toBeVisible();
  expect(personal.writes).toHaveLength(0);
});
