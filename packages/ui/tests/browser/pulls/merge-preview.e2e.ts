import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./fixture";

async function setup(page: Page, methods?: string[]) {
  const fixture = await mockPullRequest(page);
  const pull = fixture.pull();
  const root = "/api/repos/team/project";
  const path = root + "/pulls/1";
  let merged = false;
  await page.route(
    (url) => url.pathname === path,
    (route) =>
      route.fulfill({
        json: {
          ...pull,
          merge_methods: methods ?? pull.merge_methods,
          base_ref: "refs/heads/docs",
          can_merge: true,
          can_update_branch: true,
          can_change_base: true,
          merge_requirements: {
            ...pull.merge_requirements,
            required_approvals: 0,
            checks: [],
            satisfied: true,
          },
        },
      }),
  );
  await page.route(
    (url) => url.pathname === root + "/branches/deletion",
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      expect(query.get("name")).toBe("docs");
      expect(query.get("expected_oid")).toBe(pull.base_oid);
      return route.fulfill({
        json: {
          retarget: merged
            ? {
                pull: 7,
                base_ref: "refs/heads/main",
                pulls: [1],
                token: "matched",
              }
            : null,
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === path + "/update-branch",
    (route) => route.fulfill({ json: { update: null, conflicts: [] } }),
  );
  const panel = page.getByRole("region", { name: "Merge status" });
  return {
    panel,
    pull,
    path,
    mergeParent: () => {
      merged = true;
    },
    start: panel.getByRole("button", {
      name: "Merge pull request",
      exact: true,
    }),
  };
}

test("confirmation rechecks a parent merged in another tab and requires an explicit target", async ({
  page,
}) => {
  const { panel, start, mergeParent } = await setup(page);
  const checked = page.waitForResponse((r) =>
    new URL(r.url()).pathname.endsWith("/branches/deletion"),
  );
  await page.goto("/team/project/pull/1");
  await checked;
  await expect(start).toBeEnabled();
  mergeParent();
  await start.click();
  const confirm = panel.getByRole("button", { name: "Confirm merge" });
  await expect(panel.getByRole("alert")).toContainText(
    "#7 merged into main. This merge will only update docs.",
  );
  await expect(confirm).toBeDisabled();
  await panel.getByRole("checkbox", { name: "Merge into docs anyway" }).check();
  await expect(confirm).toBeEnabled();
  await panel.getByRole("button", { name: "Cancel", exact: true }).click();
  await start.click();
  await expect(panel.getByRole("checkbox")).not.toBeChecked();
  await expect(confirm).toBeDisabled();
});

for (const editable of [true, false]) {
  test(`warns before merging a ${editable ? "text" : "structural"} conflict`, async ({
    page,
  }) => {
    const { panel, pull, path, start } = await setup(page);
    await page.route(
      (url) => url.pathname === path + "/update-branch",
      (route) => {
        expect(route.request().method()).toBe("GET");
        expect(
          new URL(route.request().url()).searchParams.get("conflicts"),
        ).toBe("true");
        return route.fulfill(
          editable
            ? {
                json: {
                  update: {
                    version: pull.version,
                    base_oid: pull.base_oid,
                    head_oid: pull.head_oid,
                    request_id: "preview",
                  },
                  conflicts: [{ path: "README.md" }],
                },
              }
            : {
                status: 409,
                json: {
                  error: {
                    code: "branch_update_conflict",
                    message: "Cannot preview this conflict",
                  },
                },
              },
        );
      },
    );
    await page.goto("/team/project/pull/1");
    await expect(
      page.getByRole("region", { name: "Pull request status summary" }),
    ).toContainText("Merge conflicts");
    await expect(panel).toContainText(
      editable ? "README.md" : "Resolve the conflicts with Git",
    );
    await expect(start).toBeDisabled();
    await expect(
      page.getByRole("button", { name: "Resolve conflicts" }),
    ).toHaveCount(editable ? 1 : 0);
  });
}

test("merge confirmation describes the selected method and shows both branch tips", async ({
  page,
}) => {
  const { panel, start, pull } = await setup(page);
  await page.goto("/team/project/pull/1");
  await expect(start).toBeEnabled();
  await panel.getByRole("button", { name: "Select merge method" }).click();
  await page.getByRole("menuitemradio", { name: /^Squash and merge/ }).click();
  await panel
    .getByRole("button", { name: "Squash and merge", exact: true })
    .click();
  await expect(panel.locator(".merge-route code")).toHaveText([
    "feature/docs" + pull.head_oid.slice(0, 7),
    "docs" + pull.base_oid.slice(0, 7),
  ]);
  await expect(panel.locator("form")).toContainText(
    "Squash and merge into docs",
  );
  await expect(panel.locator("form")).toContainText("one commit");
  await panel.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(panel.locator("form")).toHaveCount(0);
});

test("inspecting commits loads one bounded page at the reviewed tips on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 800 });
  const { panel, pull, start } = await setup(page);
  const queries: URLSearchParams[] = [];
  const subject = "a".repeat(150);
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/commits",
    (route) => {
      queries.push(new URL(route.request().url()).searchParams);
      return route.fulfill({
        json: {
          items: [{ oid: pull.head_oid, message: subject + "\n\nBody" }],
          next: "older",
        },
      });
    },
  );
  await page.goto("/team/project/pull/1");
  await expect(start).toBeEnabled();
  expect(queries).toHaveLength(0);
  await panel.getByRole("button", { name: "Inspect commits" }).click();
  await expect(panel.getByText(subject, { exact: true })).toBeVisible();
  await expect(
    panel.getByRole("link", { name: "View all commits" }),
  ).toHaveAttribute("href", /\/pull\/1\/commits$/);
  expect(await panel.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0);
  await start.click();
  await expect(
    panel.getByRole("button", { name: "Confirm merge" }),
  ).toBeEnabled();
  expect(queries.map((q) => Object.fromEntries(q))).toEqual([
    { rev: pull.head_oid, base: pull.base_oid, limit: "5" },
  ]);
});

test("the composer keeps separate drafts and counts Unicode characters", async ({
  page,
}) => {
  const { panel, pull, start } = await setup(page);
  await page.goto("/team/project/pull/1");
  await start.click();
  const message = panel.getByRole("textbox", { name: "Merge commit message" });
  const confirm = panel.getByRole("button", { name: "Confirm merge" });
  const cancel = panel.getByRole("button", { name: "Cancel", exact: true });
  await panel.getByRole("button", { name: "Use PR title" }).click();
  await expect(message).toHaveValue(pull.title + " (#1)");
  await panel.getByRole("button", { name: "Reset message" }).click();
  await expect(message).toHaveValue("Merge pull request #1 from feature/docs");
  await message.fill("  ");
  await expect(confirm).toBeDisabled();
  await message.fill("🦀".repeat(257));
  await expect(confirm).toBeDisabled();
  await message.fill("🦀".repeat(256));
  await expect(confirm).toBeEnabled();
  const draft = "Update docs\n\nExplain the new workflow.";
  await message.fill(draft);
  await cancel.click();
  const choose = panel.getByRole("button", { name: "Select merge method" });
  await choose.click();
  await page.getByRole("menuitemradio", { name: /^Squash/ }).click();
  await panel
    .getByRole("button", { name: "Squash and merge", exact: true })
    .click();
  await expect(
    panel.getByRole("textbox", { name: "Squash commit message" }),
  ).toHaveValue(pull.title + " (#1)");
  await cancel.click();
  await choose.click();
  await page
    .getByRole("menuitemradio", { name: /^Create a merge commit/ })
    .click();
  await start.click();
  await expect(message).toHaveValue(draft);
});

for (const only of [true, false]) {
  test(`a behind branch blocks fast-forward ${only ? "as the only method" : "without blocking merge commits"}`, async ({
    page,
  }) => {
    const { panel, path, pull, start } = await setup(
      page,
      only ? ["fast_forward"] : undefined,
    );
    await page.route(
      (url) => url.pathname === path + "/update-branch",
      (route) =>
        route.fulfill({
          json: {
            update: {
              base_oid: pull.base_oid,
              head_oid: pull.head_oid,
              version: pull.version,
              request_id: "preview",
            },
            conflicts: [],
          },
        }),
    );
    await page.goto("/team/project/pull/1");
    await expect(
      panel.getByRole("button", { name: "Update branch", exact: true }),
    ).toBeEnabled();
    if (only) {
      await expect(
        page.getByRole("region", { name: "Pull request status summary" }),
      ).toContainText("Update required");
      await expect(panel).toContainText("Fast-forward needs an updated branch");
      await expect(start).toBeDisabled();
    } else {
      await expect(start).toBeEnabled();
      await panel.getByRole("button", { name: "Select merge method" }).click();
      await expect(
        page.getByRole("menuitemradio", { name: /^Fast-forward only/ }),
      ).toBeDisabled();
    }
  });
}
