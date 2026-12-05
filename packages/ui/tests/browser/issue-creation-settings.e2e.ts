import { expect, test, type Page } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import { mockDiscussionCreation } from "./discussion-creation-fixture";

async function chooseIssueSettings(page: Page) {
  await page
    .getByRole("button", { name: "Choose projects", exact: true })
    .click();
  await page
    .getByRole("checkbox", { name: "Release planning", exact: true })
    .check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page
    .getByRole("button", { name: "Choose issue type", exact: true })
    .click();
  await page.getByRole("radio", { name: "Bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
}

test("new issues apply the selected issue type and project before opening their detail", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.goto("/team/project/issues/new?initial_milestone=1");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Configured issue");
  await chooseIssueSettings(page);
  await expectNoAccessibilityViolations(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  const metadata = page.getByRole("complementary", {
    name: "Metadata",
    exact: true,
  });
  await expect(metadata).toContainText("Release planning");
  await expect(
    page.getByRole("combobox", { name: "Issue type", exact: true }),
  ).toContainText("Bug");
  expect(state.writes).toHaveLength(1);
  expect(state.writes[0].metadata.milestone).toBe(1);
  expect(state.typeWrites).toEqual([
    { expected_version: 0, type_id: state.issueType.id },
  ]);
  expect(state.projectWrites).toHaveLength(1);
  await page.reload();
  await expect(metadata).toContainText("Release planning");
});

test("failed issue type settings retry on the created issue without creating a duplicate", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let fail = true;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/2/type",
    (route) =>
      fail
        ? route.fulfill({
            status: 503,
            json: {
              error: { message: "Issue types are temporarily unavailable" },
            },
          })
        : route.fallback(),
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Retry settings");
  await chooseIssueSettings(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toContainText(
    "Issue types are temporarily unavailable",
  );
  await expect(
    page.getByRole("link", { name: "View created issue", exact: true }),
  ).toHaveAttribute("href", "/team/project/issues/2");
  expect(state.writes).toHaveLength(1);
  fail = false;
  await page
    .getByRole("button", { name: "Retry remaining settings", exact: true })
    .click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes).toHaveLength(1);
  expect(state.projectWrites).toHaveLength(1);
});

test("a lost project reply uses the existing saved submission recovery", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  const commands: unknown[] = [];
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/projects/commands",
    async (route) => {
      commands.push(route.request().postDataJSON());
      if (commands.length === 1) return route.abort("failed");
      return route.fallback();
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Recover project settings");
  await chooseIssueSettings(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await page
    .getByRole("button", { name: "Retry submission", exact: true })
    .click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(commands).toHaveLength(2);
  expect(commands[1]).toEqual(commands[0]);
  expect(state.writes).toHaveLength(1);
  expect(state.typeWrites).toHaveLength(1);
});

test("retrying a rejected second project keeps the issue type and first membership", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  const second = {
    ...state.project,
    id: "00000000-0000-4000-8000-000000000021",
    definition: { ...state.project.definition, name: "Follow-up planning" },
  };
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/projects",
    (route) =>
      route.fulfill({
        json: { items: [state.project, second], next: null, can_manage: true },
      }),
  );
  const attempts: string[] = [];
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/projects/commands",
    (route) => {
      const id = route.request().postDataJSON().command.project as string;
      attempts.push(id);
      return route.fulfill({
        json:
          attempts.length === 2
            ? { outcome: "rejected", reason: "The project was archived" }
            : { outcome: "applied", project: id, version: 1 },
      });
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Finish two projects");
  await chooseIssueSettings(page);
  await page
    .getByRole("button", { name: "Choose projects", exact: true })
    .click();
  await page
    .getByRole("checkbox", { name: "Follow-up planning", exact: true })
    .check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Retry remaining settings", exact: true })
    .click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(attempts).toEqual([state.project.id, second.id, second.id]);
  expect(state.typeWrites).toHaveLength(1);
  expect(state.writes).toHaveLength(1);
});

test("project choices paginate, retain selections, and disable archived projects", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  const archived = {
    ...state.project,
    id: "00000000-0000-4000-8000-000000000021",
    archived: true,
    definition: { ...state.project.definition, name: "Archived planning" },
  };
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/projects",
    (route) => {
      const later = new URL(route.request().url()).searchParams.has("after");
      return route.fulfill({
        json: {
          items: later ? [archived] : [state.project],
          next: later ? null : state.project.id,
          can_manage: true,
        },
      });
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("button", { name: "Choose projects", exact: true })
    .click();
  await page
    .getByRole("checkbox", { name: "Release planning", exact: true })
    .check();
  await page
    .getByRole("button", { name: "More projects", exact: true })
    .click();
  await expect(
    page.getByRole("checkbox", { name: "Archived planning", exact: true }),
  ).toBeDisabled();
  await expect(
    page.getByRole("checkbox", { name: "Release planning", exact: true }),
  ).toBeChecked();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await expect(
    page.getByRole("complementary", { name: "Initial metadata" }),
  ).toContainText("Release planning");
});

test("reload retains the created issue and finishes remaining settings without repeating creation", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let fail = true;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/2/type",
    (route) =>
      fail
        ? route.fulfill({
            status: 503,
            json: { error: { message: "Settings unavailable" } },
          })
        : route.fallback(),
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Retain remaining settings");
  await chooseIssueSettings(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("Settings unavailable");
  await page.reload();
  await expect(
    page.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toContainText(
    "creation will not be repeated",
  );
  expect(state.writes).toHaveLength(1);
  fail = false;
  await page
    .getByRole("button", { name: "Retry remaining settings", exact: true })
    .click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes).toHaveLength(1);
  expect(state.typeWrites).toHaveLength(1);
  expect(state.projectWrites).toHaveLength(1);
});

test("leaving created-issue settings cancels its reads before a delayed unauthorized reply", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "issues", "none");
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "fixture",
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
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let started = false;
  let settled = false;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/2",
    async (route) => {
      started = true;
      await held;
      await route.fulfill({
        status: 401,
        json: { error: { message: "Old issue read expired" } },
      });
      settled = true;
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Alice's created issue");
  await chooseIssueSettings(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect.poll(() => started).toBe(true);
  subject = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("");
  release();
  await expect.poll(() => settled).toBe(true);
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect(page.locator("html")).toHaveAttribute("data-expired", "1");
});

test("a delayed project-setting reply cannot expire another active account", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "issues", "none");
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "fixture",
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
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let started = false;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/projects/commands",
    async (route) => {
      started = true;
      await held;
      await route.fulfill({
        status: 401,
        json: { error: { message: "Old project session expired" } },
      });
    },
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Alice's project settings");
  await chooseIssueSettings(page);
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
      new URL(response.url()).pathname ===
        "/api/repos/team/project/projects/commands" &&
      response.status() === 401,
  );
  release();
  await (await oldReply).finished();
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect(page.locator("html")).toHaveAttribute("data-expired", "1");
});

test("a transferred creation replay retains incomplete settings without applying them elsewhere", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Transferred before recovery");
  await chooseIssueSettings(page);
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(
    page.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toBeVisible();
  await page.reload();
  let replay: unknown;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues",
    (route) => {
      replay = route.request().postDataJSON();
      return route.fulfill({ json: { number: 2, transferred: true } });
    },
  );
  await page
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toContainText(
    "The issue was transferred",
  );
  expect(replay).toEqual(state.writes[0]);
  expect(state.typeWrites).toHaveLength(0);
  expect(state.projectWrites).toHaveLength(0);
  await page.reload();
  await expect(page.getByRole("alert")).toContainText(
    "The issue was transferred",
  );
  await page
    .getByRole("button", { name: /Saved discussion drafts and submissions/ })
    .click();
  await expect(
    page.getByRole("link", { name: "Export saved discussion", exact: true }),
  ).toHaveAttribute("href", /Release%20planning/);
  await page
    .getByRole("button", { name: "Discard remaining settings", exact: true })
    .click();
  await expect(page).toHaveURL(/\/issues\/2$/);
  expect(state.writes).toHaveLength(1);
  expect(state.typeWrites).toHaveLength(0);
  expect(state.projectWrites).toHaveLength(0);
});

test("project-only completion checks for a transferred source before secondary writes", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/2",
    (route) =>
      route.fulfill({
        json: {
          transfer: {
            state: "ready",
            number: 99,
            repository: {
              id: "other-repository",
              owner: "other",
              name: "target",
            },
          },
        },
      }),
  );
  await page.goto("/team/project/issues/new");
  await page
    .getByRole("textbox", { name: "Title", exact: true })
    .fill("Moved source guard");
  await page
    .getByRole("button", { name: "Choose projects", exact: true })
    .click();
  await page
    .getByRole("checkbox", { name: "Release planning", exact: true })
    .check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.getByRole("button", { name: "Create issue", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText(
    "The issue was transferred",
  );
  expect(state.writes).toHaveLength(1);
  expect(state.projectWrites).toHaveLength(0);
  await expect(
    page.getByRole("button", {
      name: "Discard remaining settings",
      exact: true,
    }),
  ).toBeVisible();
});
