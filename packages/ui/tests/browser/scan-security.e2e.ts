import { expect, test } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import { mockPullRequest } from "./pulls/fixture";
import { chooseSelectOption } from "./select";

test("Security settings recover a stale history page on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await mockPullRequest(page);
  await page.route(
    (url) => url.pathname.endsWith("/code-scanning/history"),
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      if (params.has("cursor")) {
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "page_changed",
              message: "Start at the latest commits.",
            },
          },
        });
      }
      const branch = params.get("branch") ?? "refs/heads/main";
      return route.fulfill({
        json: {
          branch,
          tip: (branch === "refs/heads/main" ? "a" : "b").repeat(40),
          tip_reports: 0,
          commits_examined: 30,
          items: [],
          next: "next-history-page",
        },
      });
    },
  );

  await page.goto("/team/project/settings/security");
  await expect(
    page.getByRole("heading", { name: "Security", exact: true }),
  ).toBeVisible();
  await expect(
    page
      .getByRole("navigation", { name: "Repository", exact: true })
      .getByRole("link", { name: "Security", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("combobox", { name: "Repository settings section" }),
  ).toHaveText("Security");
  await expect(
    page.getByText("No scan reports in the 30 commits on this page."),
  ).toBeVisible();
  await page.getByRole("link", { name: "Older commits" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Start at the latest commits.",
  );
  await page.getByRole("link", { name: "Latest commits" }).click();
  await expect(page).not.toHaveURL(/scan_page/);
  await expect(page.getByRole("link", { name: "aaaaaaa" })).toBeVisible();
  await chooseSelectOption(
    page.getByLabel("Branch"),
    "refs/heads/feature/docs",
  );
  await expect(page.getByRole("link", { name: "bbbbbbb" })).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.screenshot({
    path: test.info().outputPath("security-settings-mobile.png"),
  });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
});

for (const access of ["admin", "maintain", "read"] as const)
  test(`repository settings retain ${access} navigation with consistent decorative icons`, async ({
    page,
  }) => {
    await mockPullRequest(page);
    await page.route(
      (url) => url.pathname === "/api/repos",
      (route) =>
        route.fulfill({
          json: {
            repositories: [
              {
                id: "00000000-0000-4000-8000-000000000099",
                owner: "team",
                name: "project",
                description: "",
                access,
                can_admin: access === "admin",
                can_maintain: access !== "read",
                archived: false,
                archive_version: 0,
                protection_version: 0,
                protected_branches: [],
              },
            ],
          },
        }),
    );
    await page.goto("/team/project/settings/security");
    const nav = page.getByRole("navigation", {
      name: "Repository settings",
      exact: true,
    });
    const expected =
      access === "admin"
        ? [
            "General",
            "Security",
            "Activity",
            "Branches",
            "Rulesets",
            "Members",
            "Integrations",
            "Webhooks",
            "Team mentions",
          ]
        : access === "maintain"
          ? ["General", "Security", "Activity"]
          : ["Security", "Activity"];
    await expect(nav.getByRole("link")).toHaveText(expected);
    await page.setViewportSize({ width: 1740, height: 1000 });
    const icons = await nav.locator("a > svg").evaluateAll((nodes) =>
      nodes.map((node) => ({
        width: node.getBoundingClientRect().width,
        height: node.getBoundingClientRect().height,
        hidden: node.getAttribute("aria-hidden"),
      })),
    );
    expect(icons).toEqual(
      expected.map(() => ({ width: 16, height: 16, hidden: "true" })),
    );
    await page.setViewportSize({ width: 375, height: 1000 });
    const sections = page.getByRole("combobox", {
      name: "Repository settings section",
    });
    const triggerBox = await sections.boundingBox();
    expect(triggerBox).not.toBeNull();
    await sections.click();
    const listbox = page.getByRole("listbox");
    await expect(listbox).toBeVisible();
    const listboxBox = await listbox.boundingBox();
    expect(listboxBox).not.toBeNull();
    expect(listboxBox!.y).toBeGreaterThanOrEqual(
      triggerBox!.y + triggerBox!.height - 1,
    );
    expect(Math.abs(listboxBox!.width - triggerBox!.width)).toBeLessThanOrEqual(
      4,
    );
    expect(listboxBox!.x).toBeGreaterThanOrEqual(0);
    expect(listboxBox!.x + listboxBox!.width).toBeLessThanOrEqual(375);
    await expect(listbox.getByRole("option")).toHaveText(expected);
    if (access !== "read") {
      await listbox
        .getByRole("option", { name: "General", exact: true })
        .click();
      await expect(page).toHaveURL("/team/project/settings");
    } else {
      await page.keyboard.press("Escape");
    }
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBe(375);
  });
