import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import { chooseSelectOption } from "./select";

test("personal work filters, pages, and recovers a changed access scope on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const id = "00000000-0000-4000-8000-00000000000a";
  await page.route(
    (url) => url.pathname === "/api/session",
    (route) =>
      route.fulfill({
        json: {
          authenticated: true,
          mode: "local",
          user: null,
          csrf: "fixture",
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/personal-work",
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      if (params.get("after")) {
        return route.fulfill({
          status: 409,
          json: {
            error: { code: "page_changed", message: "This list changed" },
          },
        });
      }
      const kind = params.get("kind");
      const relation = params.get("relation");
      return route.fulfill({
        json: {
          items: [
            {
              repository: { id, owner: "team", name: "service" },
              kind,
              title:
                kind === "issue"
                  ? "Update the runbook"
                  : relation === "review_requested"
                    ? "Review the deployment"
                    : "Deploy the service",
              number: 7,
              draft: false,
              state: "open",
              created_at: 1_700_000_000_000,
              updated_at: 1_700_000_000_000,
            },
          ],
          next: "fixture-cursor",
        },
      });
    },
  );

  await page.goto("/-/work");
  await expect(page.getByRole("heading", { name: "My work" })).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Deploy the service" }),
  ).toHaveAttribute("href", `/team/service/pull/7?repository_id=${id}`);
  await page.getByRole("link", { name: "Review requests" }).click();
  await expect(page).toHaveURL(/relation=review_requested/);
  await expect(
    page.getByRole("link", { name: "Review the deployment" }),
  ).toBeVisible();
  await expect(
    page.getByRole("navigation", { name: "Work state" }),
  ).toHaveCount(0);
  const filter = page.getByRole("searchbox", {
    name: "Filter requests on this page",
  });
  await filter.fill("unknown");
  await expect(page.getByText("No requests match this filter.")).toBeVisible();
  await filter.fill("#7");
  await expect(
    page.getByRole("link", { name: "Review files" }),
  ).toHaveAttribute("href", "/team/service/pull/7/files?repository_id=" + id);
  await expect(
    page.getByRole("link", { name: "Unread review requests" }),
  ).toHaveAttribute("href", /reason=review_requested/);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page.getByRole("alert")).toContainText("This list changed");
  await page.getByRole("link", { name: "First page" }).click();
  await expect(
    page.getByRole("link", { name: "Review the deployment" }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Issues", exact: true }).click();
  await expect(page).toHaveURL(/kind=issue&relation=authored/);
  await expect(
    page.getByRole("link", { name: "Update the runbook" }),
  ).toHaveAttribute("href", `/team/service/issues/7?repository_id=${id}`);
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
  await page.route(
    (url) => url.pathname === "/api/discussion-search",
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      expect(params.get("q")).toBe("is:open assignee:@me is:ready");
      expect(params.get("kind")).toBe("issue");
      return route.fulfill({
        json: { items: [], next: params.has("after") ? null : "another" },
      });
    },
  );
  await page.getByRole("link", { name: "Assigned to me" }).click();
  await page.getByRole("link", { name: "Ready", exact: true }).click();
  await expect(page.getByText("No matching issues.")).toBeVisible();
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(page.getByRole("link", { name: "First page" })).toHaveAttribute(
    "href",
    /queue=is%3Aready/,
  );
  await page.getByRole("link", { name: "All open" }).click();
  await expect(
    page.getByRole("link", { name: "Update the runbook" }),
  ).toBeVisible();
});

test("workspace search shares its query, sort, and scope across pages", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const expression = "release is:open updated:>=2025-01-01";
  const id = "00000000-0000-4000-8000-00000000000a";
  await page.route(
    (url) => url.pathname === "/api/session",
    (route) =>
      route.fulfill({
        json: { authenticated: true, mode: "local", user: null, csrf: null },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/discussion-search",
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      expect(query.get("q")).toBe(expression);
      const issue = {
        repository: { id, owner: "team", name: "service" },
        kind: "issue",
        title: "Release checklist",
        number: 1,
        draft: false,
        state: "open",
        created_at: 1_700_000_000_000,
        updated_at: 1_710_000_000_000,
        sort_value: query.has("after") ? 3 : 1,
      };
      const later = query.has("after");
      return route.fulfill({
        json: {
          items: later
            ? [
                {
                  ...issue,
                  kind: "pull",
                  title: "Release script",
                  draft: true,
                },
              ]
            : [issue],
          next: later ? null : "next-release-page",
        },
      });
    },
  );
  await page.goto("/-/discussion-search");
  await page.getByRole("searchbox").fill(expression);
  await page.getByLabel("Repository scope").fill("team/service");
  await chooseSelectOption(page.getByLabel("Sort"), "comments-asc");
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await expect(page).toHaveURL(
    (url) =>
      url.searchParams.get("q") === expression &&
      url.searchParams.get("scope") === "team/service" &&
      url.searchParams.get("sort") === "comments" &&
      url.searchParams.get("direction") === "asc",
  );
  await expect(
    page.getByRole("link", { name: "Release checklist" }),
  ).toHaveAttribute("href", `/team/service/issues/1?repository_id=${id}`);
  await expect(
    page.getByText("Open · 1 comment", { exact: true }),
  ).toBeVisible();
  await page.getByRole("link", { name: "Next page" }).click();
  await expect(
    page.getByRole("link", { name: "Release script" }),
  ).toHaveAttribute("href", `/team/service/pull/1?repository_id=${id}`);
  await page.reload();
  await expect(page.getByRole("searchbox")).toHaveValue(expression);
  await expect(page.getByLabel("Repository scope")).toHaveValue("team/service");
  await expect(page.getByLabel("Sort")).toHaveText("Fewest comments");
  await expect(
    page.getByText("Draft · 3 comments", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Release script" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
});

test("review queues remember pins and wake snoozed requests on the next PR update", async ({
  page,
}) => {
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: { authenticated: true, mode: "local", user: null, csrf: "fixture" },
    }),
  );
  let updated = 1_700_000_000_000;
  let head = "a".repeat(40);
  let reads = 0;
  let unavailable = false;
  await page.route("**/api/repos/team/demo/pulls/*/reviews?**", (route) => {
    expect(new URL(route.request().url()).searchParams.get("limit")).toBe("1");
    expect(route.request().url()).toContain("/pulls/2/");
    reads++;
    if (unavailable)
      return route.fulfill({
        status: 503,
        json: { error: { message: "Unavailable" } },
      });
    return route.fulfill({ json: { head_oid: head, items: [], next: null } });
  });
  await page.route("**/api/personal-work?**", (route) =>
    route.fulfill({
      json: {
        items: ["First", "Second"].map((title, index) => ({
          repository: {
            id: "00000000-0000-4000-8000-00000000000a",
            owner: "team",
            name: "demo",
          },
          kind: "pull",
          title,
          number: index + 1,
          draft: false,
          state: "open",
          created_at: 1_700_000_000_000,
          updated_at: updated + index,
        })),
        next: null,
      },
    }),
  );
  await page.goto("/-/work?kind=pull&relation=review_requested&state=open");
  const rows = page
    .getByRole("list", { name: "Matching work" })
    .getByRole("listitem");
  await expect(rows.first()).toContainText("Second");
  await page.getByRole("button", { name: "Pin First" }).click();
  await page.reload();
  await expect(rows.first()).toContainText("First");
  expect(reads).toBe(0);
  await page
    .getByRole("button", { name: "Snooze until updated Second" })
    .click();
  await expect(rows).toHaveCount(1);
  await page.reload();
  await page.getByRole("button", { name: "Snoozed 1" }).click();
  await expect(rows.first()).toContainText("Second");
  await page.getByRole("button", { name: "Restore Second" }).click();
  await page.getByRole("button", { name: "Active 2" }).click();
  await page
    .getByRole("button", { name: "Snooze until updated Second" })
    .click();
  await expect(rows).toHaveCount(1);
  head = "b".repeat(40);
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(rows).toHaveCount(2);
  await expect(page.getByRole("button", { name: "Snoozed 0" })).toBeVisible();
  expect(reads).toBe(4);
  await page
    .getByRole("button", { name: "Snooze until updated Second" })
    .click();
  await expect(rows).toHaveCount(1);
  updated += 1000;
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(rows).toHaveCount(2);
  expect(reads).toBe(5);
  unavailable = true;
  await page
    .getByRole("button", { name: "Snooze until updated Second" })
    .click();
  await expect(page.getByText(/Could not check team\/demo#2/)).toBeVisible();
  await expect(rows).toHaveCount(2);
  await page.getByRole("button", { name: "Pinned 1" }).click();
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("First");
});
