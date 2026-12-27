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
                  conflicts: [
                    { path: "README.md", path_hex: "524541444d452e6d64" },
                  ],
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
      panel.getByRole("button", { name: "Resolve conflicts" }),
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

async function openConflicts(
  page: Page,
  policy: { merge_blocked?: boolean; head_is_default?: boolean } = {},
) {
  const { pull, path } = await setup(page);
  const update = {
    version: pull.version,
    base_oid: pull.base_oid,
    head_oid: pull.head_oid,
    request_id: "019b21da-55c0-7000-8000-000000000130",
  };
  const block =
    "<<<<<<< PR head\nLagoon,3\n=======\nLagoon,4\n>>>>>>> Base branch\n";
  const text =
    "site,count\nHarbour,12\nReef,7\n" +
    block +
    "Port,2\n" +
    block.replaceAll("Lagoon", "Bay");
  const file = {
    path: "observations.csv",
    path_hex: "6f62736572766174696f6e732e637376",
    text: text.replaceAll("\n", "\r\n"),
  };
  const writes: unknown[] = [];
  await page.route(
    (url) => url.pathname === path + "/update-branch",
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: { update, conflicts: [file], ...policy },
        });
      writes.push(route.request().postDataJSON());
      if (writes.length === 1) return route.fulfill({ status: 200, body: "" });
      return route.fulfill({ json: { commit: "d".repeat(40) } });
    },
  );
  await page.goto("/team/project/pull/1");
  const open = page.getByRole("button", { name: "Resolve conflicts" });
  await open.click();
  const dialog = page.getByRole("dialog", { name: "Resolve conflicts" });
  const button = (name: string) =>
    dialog.getByRole("button", { name, exact: true });
  await expect(button("Keep head").first()).toBeVisible();
  return { dialog, open, button, writes, update, file };
}

test("resolves individual conflicts, preserves CRLF and retries the exact protected-head submission", async ({
  page,
}) => {
  const { dialog, open, button, writes, update, file } = await openConflicts(
    page,
    { merge_blocked: true },
  );
  await button("Next conflict").click();
  await expect(dialog).toContainText("Conflict 2 of 2");
  await button("Previous conflict").click();
  await expect(dialog).toContainText("Conflict 1 of 2");
  await button("Keep head").first().click();
  await expect(button("Mark as resolved")).toBeDisabled();
  await button("Keep base").click();
  await button("Close").click();
  await expect(dialog).toBeHidden();
  await open.click();
  await button("Undo").click();
  await expect(dialog).toContainText("Conflict 1 of 1");
  await button("Redo").click();
  await button("Undo").click();
  await button("Keep both").click();
  await button("Mark as resolved").click();
  await expect(dialog.getByRole("checkbox")).toBeChecked();
  await expect(dialog.getByRole("checkbox")).toBeDisabled();
  await button("Create branch and update PR").click();
  await expect(dialog.getByRole("alert")).toContainText("The reply was lost");
  await expect(
    dialog.getByRole("textbox", { name: file.path }),
  ).toHaveAttribute("contenteditable", "false");
  await button("Retry commit").click();
  await expect(dialog).toBeHidden();
  const input = {
    ...update,
    new_branch: "resolve-pr-1",
    resolutions: [
      {
        path_hex: file.path_hex,
        text: "site,count\r\nHarbour,12\r\nReef,7\r\nLagoon,3\r\nPort,2\r\nBay,3\r\nBay,4\r\n",
      },
    ],
  };
  expect(writes).toEqual([input, input]);
});

test("default-head choice is explicit and later edits invalidate resolution on a narrow screen", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 760 });
  await page.emulateMedia({ colorScheme: "dark" });
  const { dialog, button, file } = await openConflicts(page, {
    head_is_default: true,
  });
  const editor = dialog.getByRole("textbox", { name: file.path });
  const mark = button("Mark as resolved");
  await editor.fill("manual\n    >>>>>>>\n");
  await expect(mark).toBeDisabled();
  await editor.fill("manual");
  await mark.click();
  await expect(dialog.getByRole("checkbox")).toBeChecked();
  await expect(dialog.getByText(/is the default branch/)).toBeInViewport();
  await expect(button("Create branch and update PR")).toBeInViewport();
  await dialog.getByRole("checkbox").click();
  await expect(button("Commit merge")).toBeEnabled();
  await editor.fill("changed");
  await expect(button("Commit merge")).toBeDisabled();
  await expect(dialog).toContainText("0 of 1 resolved");
});

test("a moved branch leaves resolved text available to copy and blocks another commit", async ({
  page,
}) => {
  const { dialog, button, file } = await openConflicts(page);
  await page.route(
    (url) => url.pathname.endsWith("/pulls/1/update-branch"),
    (route) =>
      route.fulfill({
        status: 409,
        json: {
          error: {
            code: "branch_update_changed",
            message: "The head branch changed.",
          },
        },
      }),
  );
  await button("Keep head").first().press("Enter");
  await button("Keep base").press("Enter");
  await button("Mark as resolved").click();
  await button("Commit merge").click();
  await expect(dialog.getByRole("alert")).toContainText(
    "The head branch changed.",
  );
  await expect(button("Commit merge")).toBeDisabled();
  await expect(
    dialog.getByRole("textbox", { name: file.path }).locator(".cm-line"),
  ).toHaveText([
    "site,count",
    "Harbour,12",
    "Reef,7",
    "Lagoon,3",
    "Port,2",
    "Bay,4",
    "",
  ]);
  page.once("dialog", (prompt) => prompt.dismiss());
  await button("Refresh comparison").click();
  await expect(dialog).toBeVisible();
  await expect(button("Undo")).toBeDisabled();
});
