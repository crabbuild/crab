import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";
const first = "01900000-0000-7000-8000-000000000501";
const second = "01900000-0000-7000-8000-000000000502";
test("an unchanged verified session preserves unsaved controls", async ({
  page,
}) => {
  await mockPullRequest(page);
  let reads = 0;
  await page.route("**/api/session", (route) => {
    reads++;
    return route.fulfill({
      json: {
        authenticated: true,
        account: first,
        mode: "account",
        csrf: "stable-session",
        user: {
          issuer: "https://identity.test",
          subject: "alice",
          name: "Alice",
        },
      },
    });
  });
  await page.route("**/api/personal-access-tokens", (route) =>
    route.fulfill({ json: [] }),
  );
  await page.goto("/-/settings/tokens");
  await page.getByLabel("Note", { exact: true }).fill("Keep unsaved note");
  const before = reads;
  const refreshed = page.waitForResponse(
    (response) => new URL(response.url()).pathname === "/api/session",
  );
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await (await refreshed).finished();
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await expect.poll(() => reads).toBe(before + 1);
  await expect(page.getByLabel("Note", { exact: true })).toHaveValue(
    "Keep unsaved note",
  );
});

test("an unchanged active session keeps a denied view visible without refresh loops", async ({
  page,
}) => {
  await mockPullRequest(page);
  let sessions = 0;
  let denied = 0;
  let sessionsBeforeDenial = 0;
  await page.route("**/api/session", (route) => {
    sessions++;
    return route.fulfill({
      json: {
        authenticated: true,
        account: first,
        mode: "account",
        csrf: "stable-session",
        user: {
          issuer: "https://identity.test",
          subject: "alice",
          name: "Alice",
        },
      },
    });
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/issues/1",
    (route) => {
      denied++;
      sessionsBeforeDenial = sessions;
      return route.fulfill({
        status: 401,
        json: { error: { message: "This session cannot view issue" } },
      });
    },
  );
  await page.goto("/team/project/issues/1");
  await expect(
    page.getByText("This session cannot view issue", { exact: true }),
  ).toBeVisible();
  await expect.poll(() => sessions).toBe(sessionsBeforeDenial + 1);
  await expect(
    page.getByText("This session cannot view issue", { exact: true }),
  ).toBeVisible();
  expect(denied).toBe(1);
});

test("an older cancelled session response cannot roll back the accepted snapshot or reset its form", async ({
  page,
}) => {
  await mockPullRequest(page);
  let reads = 0;
  let phase: "initial" | "delayed" | "current" = "initial";
  let release: (() => Promise<void>) | undefined;
  await page.route("**/api/session", (route) => {
    reads++;
    const captured = phase;
    const account = captured === "current" ? second : first;
    const json = {
      authenticated: true,
      account,
      mode: "account",
      csrf: `session-${captured}`,
      user: {
        issuer: "https://identity.test",
        subject: "same-subject",
        name: captured === "current" ? "Current session" : "Earlier session",
      },
    };
    if (captured === "delayed") {
      release = () => route.fulfill({ json });
      return;
    }
    return route.fulfill({ json });
  });
  await page.route("**/api/personal-access-tokens", (route) =>
    route.fulfill({ json: [] }),
  );
  await page.goto("/-/settings/tokens");
  await page.getByLabel("Note", { exact: true }).fill("Old form");
  const before = reads;
  phase = "delayed";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect.poll(() => !!release).toBe(true);
  phase = "current";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Current session");
  await page.getByLabel("Note", { exact: true }).fill("Current unsaved form");
  await release!();
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Current session");
  await expect(page.getByLabel("Note", { exact: true })).toHaveValue(
    "Current unsaved form",
  );
  expect(reads).toBe(before + 2);
});
