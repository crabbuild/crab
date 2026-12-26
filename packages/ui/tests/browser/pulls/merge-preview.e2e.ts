import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./fixture";

async function setup(page: Page) {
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
  const { panel, path, start, mergeParent } = await setup(page);
  await page.route(
    (url) => url.pathname === path + "/update-branch",
    (route) => route.fulfill({ json: { update: null, conflicts: [] } }),
  );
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
  await page.route(
    (url) => url.pathname.endsWith("/pulls/1/update-branch"),
    (route) => route.fulfill({ json: { update: null, conflicts: [] } }),
  );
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
