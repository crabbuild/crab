import { expect, test, type Page } from "@playwright/test";
import { mockDiscussionCreation } from "./discussion-creation-fixture";
import { chooseSelectOption } from "./select";

async function mockSecondHead(page: Page) {
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: "a".repeat(40) },
          refs: [
            { name: "refs/heads/main", oid: "a".repeat(40) },
            { name: "refs/heads/feature/docs", oid: "b".repeat(40) },
            { name: "refs/heads/other", oid: "c".repeat(40) },
          ],
          generation: 2,
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/changes",
    (route) =>
      route.fulfill({
        json: {
          base: "f".repeat(40),
          base_tip: "a".repeat(40),
          commit: "c".repeat(40),
          generation: 2,
          changes: [],
        },
      }),
  );
}

async function openSavedDraft(page: Page) {
  await page
    .getByRole("button", { name: /Saved discussion drafts and submissions/ })
    .click();
  await page
    .getByRole("link", { name: "Open saved draft", exact: true })
    .click();
}

for (const kind of ["issues", "pulls"] as const) {
  test(`${kind}: qualified references replay their original prepared bytes after reload`, async ({
    page,
  }) => {
    const state = await mockDiscussionCreation(page, kind, "lost");
    let readable = true;
    let lookups = 0;
    await page.route(
      (url) =>
        url.pathname ===
        "/api/repos/other/project/discussion-search/references",
      (route) => {
        lookups++;
        return readable
          ? route.fulfill({
              json: {
                repository_id: "reference-repository",
                items: [
                  {
                    subject: { kind: "issue", number: 7 },
                    title: "Related",
                    state: "open",
                  },
                ],
              },
            })
          : route.fulfill({
              status: 403,
              json: { error: { message: "Reference is no longer readable" } },
            });
      },
    );
    await page.goto(
      `/team/project/${kind === "issues" ? "issues/new" : "compare"}`,
    );
    await page
      .getByRole("textbox", { name: "Title", exact: true })
      .fill("Bound reference");
    await page
      .getByRole("textbox", { name: "Description", exact: true })
      .fill("Related to other/project#7.");
    await page
      .getByRole("button", {
        name: kind === "issues" ? "Create issue" : "Create pull request",
        exact: true,
      })
      .click();
    await expect(
      page.getByRole("button", {
        name: "Retry original submission",
        exact: true,
      }),
    ).toBeVisible();
    expect(state.writes[0].body).toBe(
      "Related to [other/project#7](/api/discussion-references/reference-repository/issue/7).",
    );
    expect(lookups).toBeGreaterThan(0);
    readable = false;
    await page.reload();
    const beforeRetry = lookups;
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(
      page
        .getByRole("alert")
        .filter({ hasText: "Current context is unavailable" }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "Retry original submission", exact: true })
      .click();
    await expect(page).toHaveURL(/\/2$/);
    expect(state.writes[1]).toEqual(state.writes[0]);
    expect(state.writes[2]).toEqual(state.writes[0]);
    expect(lookups).toBe(beforeRetry);
    expect(state.effects()).toBe(1);
  });
}

test("a pull draft retains its chosen head when refs reorder after reload", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "pulls", "none");
  await page.goto("/team/project/compare");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Retain comparison");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: "a".repeat(40) },
          refs: [
            { name: "refs/heads/main", oid: "a".repeat(40) },
            { name: "refs/heads/other", oid: "c".repeat(40) },
            { name: "refs/heads/feature/docs", oid: "b".repeat(40) },
          ],
          generation: 3,
        },
      }),
  );
  await page.reload();
  await expect(
    page.getByRole("combobox", { name: "compare:", exact: true }),
  ).toContainText("feature/docs");
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Retain comparison");
});

test("a comparison link shows its own branches beside a draft for another comparison", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "pulls", "none");
  await mockSecondHead(page);
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  const compare = page.getByRole("combobox", { name: "compare:", exact: true });
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await title.fill("Draft for the documentation");

  await page.goto(
    "/team/project/compare/main...other?title=Other+title&body=Other+text",
  );
  await expect(compare).toHaveText("other");
  await expect(title).toHaveValue("Other title");
  await expect(
    page.getByRole("textbox", { name: "Description", exact: true }),
  ).toHaveValue("Other text");

  await openSavedDraft(page);
  await expect(compare).toHaveText("feature/docs");
  await expect(title).toHaveValue("Draft for the documentation");
});

test("a comparison that nobody edited leaves no draft in the way of the next link", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "pulls", "none");
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  await page.goto("/team/project/compare/main...feature%2Fdocs?title=First");
  await expect(title).toHaveValue("First");
  await expect(
    page.getByRole("button", { name: "Create pull request", exact: true }),
  ).toBeEnabled();

  await page.goto("/team/project/compare/main...feature%2Fdocs?title=Second");
  await expect(title).toHaveValue("Second");
  await expect(
    page.getByRole("button", { name: /Saved discussion drafts/ }),
  ).toHaveCount(0);
});

test("branches picked only to compare survive a reload", async ({ page }) => {
  await mockDiscussionCreation(page, "pulls", "none");
  await mockSecondHead(page);
  const compare = page.getByRole("combobox", { name: "compare:", exact: true });
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await chooseSelectOption(compare, "refs/heads/other");
  await page.reload();
  await expect(compare).toHaveText("other");
});

test("a comparison link opens on its own branches after others were compared", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "pulls", "none");
  await mockSecondHead(page);
  const compare = page.getByRole("combobox", { name: "compare:", exact: true });
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await chooseSelectOption(compare, "refs/heads/other");
  await expect(compare).toHaveText("other");

  await page.goto("/team/project/compare");
  await page.goto("/team/project/compare/main...feature%2Fdocs");
  await expect(compare).toHaveText("feature/docs");
  await expect(
    page.getByRole("button", { name: /Saved discussion drafts/ }),
  ).toHaveCount(0);
});

test("a draft for a stacked pull request reopens on its base", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "pulls", "none");
  await mockSecondHead(page);
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  const base = page.getByRole("combobox", { name: "base:", exact: true });
  await page.goto(
    "/team/project/compare?stack_base=refs%2Fheads%2Ffeature%2Fdocs",
  );
  await chooseSelectOption(
    page.getByRole("combobox", { name: "compare:", exact: true }),
    "refs/heads/other",
  );
  await title.fill("Next in the stack");

  await page.goto("/team/project/compare");
  await expect(base).toHaveText("main");
  await openSavedDraft(page);
  await expect(base).toHaveText("feature/docs");
  await expect(title).toHaveValue("Next in the stack");
});

test("an uncertain pull displays and retries captured refs and commits after their deletion", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "pulls", "lost");
  await page.goto("/team/project/compare");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Original deleted comparison");
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toBeVisible();
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) => route.fulfill({ json: { head: null, refs: [], generation: 3 } }),
  );
  await page.reload();
  await expect(
    page.getByRole("heading", { name: "Saved comparison" }),
  ).toBeVisible();
  const details = page.getByRole("button", { name: "Comparison details" });
  await expect(details).toHaveAttribute("aria-expanded", "false");
  await details.focus();
  await page.keyboard.press("Enter");
  await expect(
    page.getByText("refs/heads/feature/docs", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("b".repeat(40), { exact: true })).toBeVisible();
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  expect(state.writes[1]).toEqual(state.writes[0]);
});

test("global recovery keeps original repository identity after access loss and route reuse", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Original repository submission");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toBeVisible();
  const originalHeader = await page.evaluate(() => {
    const key = Object.keys(sessionStorage).find((key) =>
      key.startsWith("crab.discussions.creation.v1:"),
    );
    const value: unknown = JSON.parse(sessionStorage.getItem(key!)!);
    return (value as { repo: { id: string } }).repo.id;
  });
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => route.fulfill({ json: { repositories: [], next: null } }),
  );
  let replayHeader: string | undefined;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues",
    (route) => {
      replayHeader = route.request().headers()["x-crab-repository-id"];
      return route.fulfill({
        status: 404,
        json: { error: { message: "Original repository is unavailable" } },
      });
    },
  );
  await page.reload();
  await page
    .getByRole("button", { name: /Saved discussion drafts and submissions/ })
    .click();
  await expect(
    page.getByRole("link", { name: "Export saved discussion", exact: true }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Recover saved issue", exact: true })
    .click();
  await expect(
    page
      .getByRole("alert")
      .filter({ hasText: "Original repository is unavailable" }),
  ).toBeVisible();
  expect(replayHeader).toBe(originalHeader);
  expect(state.writes).toHaveLength(1);
});

test("an old account's delayed unauthorized reply does not expire the newly active account", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "issues", "none");
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "session-fixture",
        user: { issuer: "https://identity.example", subject, name: subject },
      },
    }),
  );
  await page.addInitScript(() =>
    window.addEventListener("crab-session-expired", () => {
      document.documentElement.dataset.expired = String(
        Number(document.documentElement.dataset.expired ?? 0) + 1,
      );
    }),
  );
  let release = () => {};
  const response = new Promise<void>((resolve) => {
    release = resolve;
  });
  let started = false;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues",
    async (route) => {
      started = true;
      await response;
      return route.fulfill({
        status: 401,
        json: { error: { message: "Old session expired" } },
      });
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Alice's uncertain input");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect.poll(() => started).toBe(true);
  subject = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("");
  const oldReply = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === "/api/repos/team/project/issues" &&
      response.status() === 401,
  );
  release();
  await (await oldReply).finished();
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect(page.locator("html")).toHaveAttribute("data-expired", "1");
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toBeEditable();
  await expect(
    page.getByRole("button", {
      name: /Saved discussion drafts and submissions/,
    }),
  ).toHaveCount(0);
});

test("retrying storage does not replace newly typed input with an older checkpoint", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Earlier saved input");
  await page.addInitScript(() => {
    const get = Storage.prototype.getItem;
    Storage.prototype.getItem = function (key) {
      if (
        key.startsWith("crab.discussions.creation.v1:") &&
        !document.documentElement.dataset.storageAllowed
      )
        throw new DOMException("Draft read denied", "SecurityError");
      return get.call(this, key);
    };
  });
  await page.reload();
  const title = page.getByRole("textbox", { name: "Title", exact: true });
  await title.fill("New input typed while storage was unavailable");
  await page.evaluate(() => {
    document.documentElement.dataset.storageAllowed = "yes";
  });
  await page
    .getByRole("button", { name: "Retry draft storage", exact: true })
    .click();
  await expect(title).toHaveValue(
    "New input typed while storage was unavailable",
  );
  await expect(
    page
      .getByRole("alert")
      .filter({ hasText: "An earlier saved draft was found" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Export discussion draft", exact: true }),
  ).toHaveAttribute("href", /New%20input%20typed/);
  await expect(
    page.getByRole("link", {
      name: "Export earlier saved record",
      exact: true,
    }),
  ).toHaveAttribute("href", /Earlier%20saved%20input/);
  expect(state.writes).toHaveLength(0);
});

test("an unsubmitted pull draft requires review before adopting changed comparison commits", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "pulls", "none");
  await page.goto("/team/project/compare");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Review new commits");
  await expect
    .poll(() =>
      page.evaluate(() => {
        const key = Object.keys(sessionStorage).find((key) =>
          key.startsWith("crab.discussions.creation.v1:"),
        );
        const value: unknown = key && JSON.parse(sessionStorage.getItem(key)!);
        return (
          value as
            | { draft?: { pull?: { expected?: { head_oid?: string } } } }
            | undefined
        )?.draft?.pull?.expected?.head_oid;
      }),
    )
    .toBe("b".repeat(40));
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/changes",
    (route) =>
      route.fulfill({
        json: {
          base: "f".repeat(40),
          base_tip: "a".repeat(40),
          commit: "c".repeat(40),
          generation: 3,
          changes: [],
        },
      }),
  );
  await page.reload();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Review new commits");
  await expect(
    page.getByRole("button", { name: "Create pull request", exact: true }),
  ).toBeDisabled();
  await expect(
    page
      .getByRole("status")
      .filter({ hasText: "The comparison changed since this draft was saved" }),
  ).toBeVisible();
  expect(state.writes).toHaveLength(0);
  await page
    .getByRole("button", { name: "Use reviewed comparison", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Create pull request", exact: true })
    .click();
  await expect(page).toHaveURL(/\/pull\/2$/);
  expect(state.writes[0]).toMatchObject({
    expected: { base_oid: "a".repeat(40), head_oid: "c".repeat(40) },
  });
});

test("a fork-origin draft reopens the exact initial fork comparison from global recovery", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "pulls", "none");
  const upstream = {
    id: "00000000-0000-4000-8000-000000000099",
    owner: "team",
    name: "project",
    description: "Upstream",
    access: "write",
    can_admin: true,
    archived: false,
    archive_version: 0,
    protection_version: 0,
    protected_branches: [],
  };
  const fork = {
    ...upstream,
    id: "00000000-0000-4000-8000-000000000098",
    owner: "alice",
    name: "fork",
    fork: true,
    forked_from: {
      id: upstream.id,
      owner: upstream.owner,
      name: upstream.name,
    },
  };
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => {
      const owner = new URL(route.request().url()).searchParams.get("owner");
      return route.fulfill({
        json: {
          repositories:
            owner === "alice"
              ? [fork]
              : owner === "team"
                ? [upstream]
                : [fork, upstream],
          next: null,
        },
      });
    },
  );
  await page.goto("/alice/fork/fork-compare/feature%2Fdocs");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Resume initial fork draft");
  await page
    .getByRole("textbox", { name: "Description", exact: true })
    .fill("Fork source remains captured");
  await page.goto("/-/repositories");
  await page
    .getByRole("button", { name: /Saved discussion drafts and submissions/ })
    .click();
  await expect(
    page.getByRole("link", { name: "Open saved draft", exact: true }),
  ).toHaveAttribute(
    "href",
    `/alice/fork/fork-compare/feature%2Fdocs?repository_id=${fork.id}`,
  );
  await page
    .getByRole("link", { name: "Open saved draft", exact: true })
    .click();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Resume initial fork draft");
  await expect(
    page.getByRole("textbox", { name: "Description", exact: true }),
  ).toHaveValue("Fork source remains captured");
  await expect(
    page.getByRole("combobox", { name: "Fork branch", exact: true }),
  ).toContainText("fork:feature/docs");
  expect(state.writes).toHaveLength(0);
});

test("a saved issue restores before unavailable template and milestone initialization reads", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  await page.goto("/team/project/issues/new?initial_milestone=1");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Retain unavailable initialization");
  await page
    .getByRole("textbox", { name: "Description", exact: true })
    .fill("Retain exact issue intent");
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toBeVisible();
  await page.route(
    (url) =>
      [
        "/api/repos/team/project/issues/templates",
        "/api/repos/team/project/milestones/1",
        "/api/repos/team/project/assignees",
      ].includes(url.pathname),
    (route) =>
      route.fulfill({
        status: 403,
        json: { error: { message: "Initialization is no longer available" } },
      }),
  );
  await page.reload();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Retain unavailable initialization");
  await expect(
    page.getByRole("textbox", { name: "Description", exact: true }),
  ).toHaveValue("Retain exact issue intent");
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page
      .getByRole("alert")
      .filter({ hasText: "Current context is unavailable" }),
  ).toBeVisible();
  expect(state.writes[1]).toEqual(state.writes[0]);
});

test("a failure before prepared bytes are saved reloads as an editable unsent draft", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.route(
    (url) =>
      url.pathname === "/api/repos/other/project/discussion-search/references",
    (route) =>
      route.fulfill({
        json: {
          repository_id: "reference-repository",
          items: [
            {
              subject: { kind: "issue", number: 7 },
              title: "Related",
              state: "open",
            },
          ],
        },
      }),
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Preparation did not send");
  await page
    .getByRole("textbox", { name: "Description", exact: true })
    .fill("Related to other/project#7.");
  await page.evaluate(() => {
    const encode = TextEncoder.prototype.encode;
    TextEncoder.prototype.encode = function (value) {
      if (value?.includes("/api/discussion-references/reference-repository/"))
        throw new Error("Reference preparation failed");
      return encode.call(this, value);
    };
  });
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("alert").filter({ hasText: "Reference preparation failed" }),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toBeEditable();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Preparation did not send");
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toHaveCount(0);
  expect(state.writes).toHaveLength(0);
});

test("an edited issue template remains restorable after the template is removed", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/templates",
    (route) =>
      route.fulfill({
        json: {
          items: [
            {
              file: "request.md",
              name: "Original request",
              description: "Captured template",
              title: "[Request] ",
              content: { format: "markdown", body: "## Original prompt" },
              labels: [],
              assignees: [],
              grant: null,
            },
          ],
          contact_links: [],
          unavailable: [],
          truncated: false,
          blank_allowed: false,
          blank_maintainers_only: true,
          source: null,
        },
      }),
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("link", { name: "Use Original request", exact: true })
    .click();
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Captured request title");
  await page
    .getByRole("textbox", { name: "Description", exact: true })
    .fill("Edited captured template body");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/templates",
    (route) =>
      route.fulfill({
        json: {
          items: [],
          contact_links: [],
          unavailable: [],
          truncated: false,
          blank_allowed: false,
          blank_maintainers_only: true,
          source: null,
        },
      }),
  );
  await page.reload();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Captured request title");
  await expect(
    page.getByRole("textbox", { name: "Description", exact: true }),
  ).toHaveValue("Edited captured template body");
  await expect(
    page.getByText("Restored saved template: Original request.", {
      exact: false,
    }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes).toHaveLength(1);
});

test("global recovery exports an empty malformed record without deleting it", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "issues", "none");
  const key =
    "crab.discussions.creation.v1:local:00000000-0000-4000-8000-000000000099:issues";
  await page.addInitScript((key) => sessionStorage.setItem(key, ""), key);
  await page.goto("/-/repositories");
  await page
    .getByRole("button", { name: /Saved discussion drafts and submissions/ })
    .click();
  await expect(
    page.getByRole("link", { name: "Export saved discussion", exact: true }),
  ).toHaveAttribute("href", "data:application/json;charset=utf-8,");
  await expect(
    page.getByText("A saved discussion record could not be read.", {
      exact: false,
    }),
  ).toBeVisible();
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    "",
  );
});
