import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import { mockPullRequest } from "./pulls/fixture";
import { chooseSelectOption } from "./select";

test("saved filters combine criteria and recover from a stale edit on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 780 });
  await page.emulateMedia({ colorScheme: "dark" });
  const { lifecycle } = await mockPullRequest(page);
  const organization = "00000000-0000-4000-8000-000000000075";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account: "01900000-0000-7000-8000-000000000502",
        user: { name: "Bob", subject: "bob" },
        csrf: "fixture-csrf",
      },
    }),
  );
  await page.route("**/api/repos", (route) =>
    route.fulfill({
      json: {
        repositories: [
          {
            id: lifecycle.repositoryId,
            owner: "team",
            name: "project",
            organization_id: organization,
          },
        ],
      },
    }),
  );
  await page.route("**/api/organizations", (route) =>
    route.fulfill({
      json: {
        items: [{ organization: { id: organization, name: "Platform" } }],
      },
    }),
  );
  const criteria = {
    view: "read",
    organization,
    reason: "review_requested",
    kind: "pull",
    author: "me",
  };
  let revision = 0;
  let saved:
    | { id: string; name: string; criteria: typeof criteria }
    | undefined;
  await page.route("**/api/notifications/filters", (route) => {
    if (route.request().method() === "PUT") {
      const { change, revision: expected } = route.request().postDataJSON();
      expect(route.request().headers()["x-csrf-token"]).toBe("fixture-csrf");
      if (expected !== revision)
        return route.fulfill({
          status: 409,
          json: { error: { code: "conflict", message: "The record changed." } },
        });
      expect(change.kind).toBe("save");
      expect(change.filter.criteria).toEqual(criteria);
      saved = change.filter;
      revision += 1;
    }
    return route.fulfill({ json: { revision, items: saved ? [saved] : [] } });
  });
  await page.route("**/api/notifications/unread", (route) =>
    route.fulfill({ json: { unread: false } }),
  );
  await page.route(
    (url) => url.pathname === "/api/notifications",
    (route) => route.fulfill({ json: { items: [], next: null } }),
  );

  await page.goto("/-/notifications");
  await page.getByRole("button", { name: "Manage filters" }).click();
  const dialog = page.getByRole("dialog", {
    name: "Saved notification filters",
  });
  await dialog.getByRole("button", { name: "New filter" }).click();
  await expect(dialog.getByLabel("Filter name")).toBeFocused();
  await dialog.getByLabel("Filter name").fill("Platform PR reviews");
  await chooseSelectOption(dialog.getByLabel("View", { exact: true }), "read");
  await chooseSelectOption(dialog.getByLabel("Organization", { exact: true }), {
    label: "Platform",
  });
  await chooseSelectOption(
    dialog.getByLabel("Reason", { exact: true }),
    "review_requested",
  );
  await chooseSelectOption(dialog.getByLabel("Notification type"), "pull");
  await dialog.getByRole("button", { name: "Me", exact: true }).click();
  await expectNoAccessibilityViolations(page);
  const filteredQuery = page.waitForRequest((request) => {
    const { pathname, searchParams } = new URL(request.url());
    return (
      pathname === "/api/notifications" &&
      searchParams.get("organization") === organization &&
      searchParams.get("read") === "true" &&
      searchParams.get("kind") === "pull" &&
      searchParams.get("author") === "me" &&
      searchParams.get("reason") === "review_requested"
    );
  });
  await dialog
    .getByRole("button", { name: "Save filter", exact: true })
    .click();
  await filteredQuery;
  await expect(dialog).toHaveCount(0);
  await expect(page.getByLabel("Saved filter", { exact: true })).toHaveText(
    "Platform PR reviews",
  );

  await page.getByRole("button", { name: "Manage filters" }).click();
  await dialog
    .getByRole("button", { name: "Edit Platform PR reviews" })
    .click();
  saved = { ...saved!, name: "Shared review queue" };
  revision += 1;
  await dialog.getByLabel("Filter name").fill("Local edit");
  await dialog
    .getByRole("button", { name: "Save filter", exact: true })
    .click();
  await expect(dialog.getByRole("alert")).toHaveText("The record changed.");
  await dialog.getByRole("button", { name: "Reload filters" }).click();
  await expect(
    dialog.getByRole("button", { name: "Edit Shared review queue" }),
  ).toBeVisible();
});

for (const width of [1740, 375])
  test(`notification filters stay grouped, clear individually, and preserve the inbox view at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const { lifecycle } = await mockPullRequest(page);
    const requests: URL[] = [];
    await page.route(
      (url) => url.pathname === "/api/notifications",
      (route) => {
        requests.push(new URL(route.request().url()));
        return route.fulfill({ json: { items: [], next: null } });
      },
    );
    await page.goto(
      `/-/notifications?tab=all&repository=${lifecycle.repositoryId}&kind=issue&reason=mention&author=me`,
    );
    const active = page.getByRole("group", {
      name: "Active notification filters",
    });
    await expect(
      active.getByRole("link", { name: "Clear filters", exact: true }),
    ).toBeVisible();
    await expect(
      active.getByRole("link", {
        name: "Clear type filter (Issues)",
        exact: true,
      }),
    ).toContainText("Issues");
    await expectNoAccessibilityViolations(page);
    await page.screenshot({
      path: test.info().outputPath(`notification-filters-${width}.png`),
      fullPage: true,
    });
    await active
      .getByRole("link", { name: "Clear type filter (Issues)", exact: true })
      .click();
    await expect
      .poll(() => requests.at(-1)?.searchParams.has("kind"))
      .toBe(false);
    expect(requests.at(-1)?.searchParams.get("repository")).toBe(
      lifecycle.repositoryId,
    );
    expect(requests.at(-1)?.searchParams.get("reason")).toBe("mention");
    expect(requests.at(-1)?.searchParams.get("author")).toBe("me");
    expect(new URL(page.url()).searchParams.get("tab")).toBe("all");
    await active
      .getByRole("link", { name: "Clear filters", exact: true })
      .click();
    await expect(active).toHaveCount(0);
    await expect
      .poll(() => requests.at(-1)?.searchParams.toString())
      .toBe("unread=false");
    expect(new URL(page.url()).searchParams.get("tab")).toBe("all");
    await expect(page.getByLabel("Repository", { exact: true })).toContainText(
      "All repositories",
    );
    await expect(page.getByLabel("Reason", { exact: true })).toContainText(
      "All reasons",
    );
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await expectNoAccessibilityViolations(page);
  });
