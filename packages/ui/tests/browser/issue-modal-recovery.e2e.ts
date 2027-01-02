import { expect, test, type Page } from "@playwright/test";
import { mockDiscussionCreation } from "./discussion-creation-fixture";

async function openModal(page: Page) {
  await page.getByRole("button", { name: "Create new", exact: true }).click();
  await page.getByRole("menuitem", { name: "New issue", exact: true }).click();
  const chooser = page.getByRole("dialog", { name: "New issue", exact: true });
  if (await chooser.isVisible())
    await chooser.getByRole("button", { name: /team \/ project/ }).click();
  const modal = page.getByRole("dialog", {
    name: "Create new issue in team/project",
  });
  await expect(modal).toBeVisible();
  return modal;
}

async function start(page: Page) {
  await page.goto("/team/project/pull/1");
  await expect(
    page.getByRole("heading", { name: /Improve the README/ }),
  ).toBeVisible();
  return openModal(page);
}

test("modal draft and selections survive reload and open in the full form", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let modal = await start(page);
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Saved modal draft");
  await modal
    .getByRole("textbox", { name: "Add a description", exact: true })
    .fill("Original description");
  await modal
    .getByRole("button", { name: "Choose issue type", exact: true })
    .click();
  await page.getByRole("radio", { name: "Bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.reload();
  modal = await openModal(page);
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "Saved modal draft",
  );
  await expect(
    modal.getByRole("textbox", { name: "Add a description", exact: true }),
  ).toHaveValue("Original description");
  await expect(
    modal.getByRole("button", { name: "Choose issue type", exact: true }),
  ).toContainText("Bug");
  await modal
    .getByRole("link", { name: "Open full form", exact: true })
    .click();
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Saved modal draft");
  await expect(
    page.getByRole("textbox", { name: "Description", exact: true }),
  ).toHaveValue("Original description");
  expect(state.writes).toHaveLength(0);
});

test("modal lost reply reload and denied retry retain exact bytes before confirmed Create more", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "lost");
  const wire: Array<{ body: string | null; repository: string }> = [];
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues",
    (route) => {
      wire.push({
        body: route.request().postData(),
        repository: route.request().headers()["x-crab-repository-id"],
      });
      return route.fallback();
    },
  );
  let modal = await start(page);
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Original modal submission");
  await modal
    .getByRole("textbox", { name: "Add a description", exact: true })
    .fill("Retained body");
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect(
    modal.getByRole("button", {
      name: "Retry original submission",
      exact: true,
    }),
  ).toBeVisible();
  const original = await modal
    .getByRole("link", { name: "Export discussion draft", exact: true })
    .getAttribute("href");
  await page.reload();
  modal = await openModal(page);
  await expect(
    modal.getByRole("textbox", { name: /Add a title/ }),
  ).toBeDisabled();
  await expect(
    modal.getByRole("link", { name: "Export discussion draft", exact: true }),
  ).toHaveAttribute("href", original!);
  await modal.getByLabel("Create more", { exact: true }).check();
  await modal
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    modal
      .getByRole("alert")
      .filter({ hasText: "Current context is unavailable" }),
  ).toBeVisible();
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "Original modal submission",
  );
  await modal
    .getByRole("button", { name: "Retry original submission", exact: true })
    .click();
  await expect(
    modal.getByText("Created #2: Original modal submission"),
  ).toBeVisible();
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "",
  );
  await expect(
    modal.getByRole("textbox", { name: /Add a title/ }),
  ).toBeEditable();
  expect(state.writes).toHaveLength(3);
  expect(state.writes[1]).toEqual(state.writes[0]);
  expect(state.writes[2]).toEqual(state.writes[0]);
  expect(state.effects()).toBe(1);
  expect(wire).toHaveLength(3);
  expect(wire[1]).toEqual(wire[0]);
  expect(wire[2]).toEqual(wire[0]);
  expect(wire[0].repository).toBe("00000000-0000-4000-8000-000000000099");
  const fresh = await page.evaluate(() =>
    Object.keys(sessionStorage)
      .filter((key) => key.startsWith("crab.discussions.creation.v1:"))
      .map((key) => JSON.parse(sessionStorage.getItem(key)!)),
  );
  expect(fresh).toHaveLength(1);
  expect(fresh[0].attempt).toBeUndefined();
  expect(fresh[0].draft.title).toBe("");
});

test("modal recovered completion waits for explicit remaining-settings retry", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
  let allow = false;
  let attempts = 0;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/2/type",
    (route) => {
      attempts++;
      return allow
        ? route.fallback()
        : route.fulfill({
            status: 503,
            json: { error: { message: "Type storage is unavailable" } },
          });
    },
  );
  let modal = await start(page);
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Created with remaining settings");
  await modal
    .getByRole("button", { name: "Choose issue type", exact: true })
    .click();
  await page.getByRole("radio", { name: "Bug", exact: true }).check();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await modal.getByRole("button", { name: /^Create/ }).click();
  // In development the button also shows for an instant before the first
  // attempt, because StrictMode mounts the form twice.
  await expect.poll(() => attempts).toBe(1);
  await expect(
    modal.getByRole("button", {
      name: "Retry remaining settings",
      exact: true,
    }),
  ).toBeVisible();
  await page.reload();
  modal = await openModal(page);
  await expect(
    modal.getByRole("heading", { name: "Issue #2 created", exact: true }),
  ).toBeVisible();
  await expect(
    modal.getByText(/Review and finish the retained issue type/),
  ).toBeVisible();
  expect(attempts).toBe(1);
  expect(state.writes).toHaveLength(1);
  allow = true;
  await modal
    .getByRole("button", { name: "Retry remaining settings", exact: true })
    .click();
  await expect(page).toHaveURL(/\/team\/project\/issues\/2$/);
  expect(state.writes).toHaveLength(1);
  expect(state.typeWrites).toHaveLength(1);
});

test("modal account replacement retains the old attempt and ignores its delayed reply", async ({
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
  let modal = await start(page);
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Alice's original intent");
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect.poll(() => started).toBe(true);
  const before = await page.evaluate(() =>
    Object.keys(sessionStorage)
      .filter((key) => key.startsWith("crab.discussions.creation.v1:"))
      .map((key) => sessionStorage.getItem(key)),
  );
  subject = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(modal).toHaveCount(0);
  modal = await openModal(page);
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "",
  );
  const oldReply = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === "/api/repos/team/project/issues" &&
      response.status() === 401,
  );
  release();
  await (await oldReply).finished();
  await expect(
    modal.getByRole("textbox", { name: /Add a title/ }),
  ).toBeEditable();
  const after = await page.evaluate(() =>
    Object.keys(sessionStorage)
      .filter((key) => key.startsWith("crab.discussions.creation.v1:"))
      .map((key) => sessionStorage.getItem(key)),
  );
  expect(after).toEqual(before);
});

test("confirmed Create more cannot erase a concurrently replaced recovery record", async ({
  page,
}) => {
  const state = await mockDiscussionCreation(page, "issues", "none");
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
      return route.fallback();
    },
  );
  const modal = await start(page);
  await modal
    .getByRole("textbox", { name: /Add a title/ })
    .fill("Original in-flight draft");
  await modal.getByLabel("Create more", { exact: true }).check();
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect.poll(() => started).toBe(true);
  const replacement = await page.evaluate(() => {
    const key = Object.keys(sessionStorage).find((key) =>
      key.startsWith("crab.discussions.creation.v1:"),
    )!;
    const value = JSON.parse(sessionStorage.getItem(key)!);
    delete value.attempt;
    delete value.prepared;
    value.draft.title = "Newer saved draft";
    const raw = JSON.stringify(value);
    sessionStorage.setItem(key, raw);
    return { key, raw };
  });
  release();
  await expect(
    modal.getByRole("alert").filter({ hasText: "Reload before clearing it" }),
  ).toBeVisible();
  await expect(modal.getByRole("textbox", { name: /Add a title/ })).toHaveValue(
    "Original in-flight draft",
  );
  expect(
    await page.evaluate((key) => sessionStorage.getItem(key), replacement.key),
  ).toBe(replacement.raw);
  expect(state.effects()).toBe(1);
  expect(state.writes).toHaveLength(1);
});

test("Create more preserves focus chosen as soon as the next draft appears", async ({
  page,
}) => {
  await mockDiscussionCreation(page, "issues", "none");
  const modal = await start(page);
  await modal.getByRole("textbox", { name: /Add a title/ }).fill("First issue");
  await modal.getByLabel("Create more", { exact: true }).check();
  const editor = modal.getByRole("textbox", {
    name: "Add a description",
    exact: true,
  });

  // Move focus after the reset commits, before the next animation frame.
  await editor.evaluate((field) => {
    const form = field.closest("form")!;
    const observer = new MutationObserver(() => {
      if (!form.textContent?.includes("Created #2: First issue")) return;
      observer.disconnect();
      field.focus();
    });
    observer.observe(form, { childList: true, subtree: true });
  });
  await modal.getByRole("button", { name: /^Create/ }).click();
  await expect(modal.getByText("Created #2: First issue")).toBeVisible();
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(resolve)),
  );
  await expect(editor).toBeFocused();
});
