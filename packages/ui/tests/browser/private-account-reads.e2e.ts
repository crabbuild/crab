import { expect, test, type Page } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";

const firstAccount = "01900000-0000-7000-8000-000000000501";
const secondAccount = "01900000-0000-7000-8000-000000000502";

async function accounts(page: Page) {
  await mockPullRequest(page);
  let account = firstAccount;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: `fixture-${account}`,
        sign_in_id: account,
        user: {
          issuer: "https://identity.test",
          subject: account === firstAccount ? "alice" : "bob",
          name: account === firstAccount ? "First account" : "Second account",
        },
      },
    }),
  );
  await page.route("**/api/profile", (route) =>
    route.fulfill({ json: { profile: null } }),
  );
  return {
    first: () => account === firstAccount,
    async switchAccount() {
      account = secondAccount;
      await page.evaluate(() =>
        window.dispatchEvent(new Event("crab-session-expired")),
      );
      await expect(
        page.getByRole("button", { name: "Open user menu" }),
      ).toHaveAttribute("title", "Second account");
    },
  };
}

for (const surface of [
  "saved replies",
  "notification filters",
  "inbox",
] as const) {
  test(`${surface} cannot display a previous account's delayed private response`, async ({
    page,
  }) => {
    const session = await accounts(page);
    let releaseFirst: (() => Promise<void>) | undefined;
    const replies = surface === "saved replies";
    const inbox = surface === "inbox";
    const path = replies
      ? "/api/profile/saved-replies"
      : inbox
        ? "/api/notifications"
        : "/api/notifications/filters";
    const name = (first: boolean) =>
      first ? "First account private entry" : "Second account entry";
    const data = (first: boolean) => {
      const id = first ? firstAccount : secondAccount;
      return inbox
        ? {
            items: [
              {
                id,
                title: name(first),
                sender: "Controlled sender",
                repository: {
                  id: "00000000-0000-4000-8000-000000000099",
                  owner: "team",
                  name: "project",
                },
                subject: { kind: "issue", number: 1 },
                href: "/team/project/issues/1",
                updated: { id, created_at_ms: 1795000000000 },
                reason: "mention",
                read: false,
                saved: false,
                done: false,
              },
            ],
            next: null,
          }
        : replies
          ? {
              items: [
                {
                  id,
                  title: name(first),
                  body: "Private Markdown",
                  version: 1,
                },
              ],
            }
          : {
              revision: 1,
              items: [{ id, name: name(first), criteria: { view: "all" } }],
            };
    };
    await page.route(
      (url) => url.pathname === "/api/notifications",
      (route) => route.fulfill({ json: { items: [], next: null } }),
    );
    await page.route(
      (url) => url.pathname === path,
      (route) => {
        if (session.first()) {
          releaseFirst = () => route.fulfill({ json: data(true) });
          return;
        }
        return route.fulfill({ json: data(false) });
      },
    );
    await page.goto(replies ? "/-/settings/saved-replies" : "/-/notifications");
    await expect.poll(() => !!releaseFirst).toBe(true);
    await session.switchAccount();
    if (replies) {
      await expect(
        page.getByRole("heading", {
          name: "Second account entry",
          exact: true,
        }),
      ).toBeVisible();
    } else if (inbox) {
      await expect(
        page.getByText("Second account entry", { exact: true }),
      ).toBeVisible();
    } else {
      await page
        .getByRole("combobox", { name: "Saved filter", exact: true })
        .click();
      await expect(
        page.getByRole("option", { name: "Second account entry", exact: true }),
      ).toBeVisible();
    }
    // Deliver the old response last, after the new account has rendered.
    await releaseFirst!();
    await page.evaluate(
      () =>
        new Promise<void>((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
        ),
    );
    await expect(
      page.getByText("Second account entry", { exact: true }),
    ).toBeVisible();
    await expect(
      page.getByText("First account private entry", { exact: true }),
    ).toHaveCount(0);
  });
}

test("switching accounts disposes a revealed credential and its unsaved form", async ({
  page,
}) => {
  const session = await accounts(page);
  await page.route("**/api/personal-access-tokens", (route) => {
    if (route.request().method() === "GET")
      return route.fulfill({
        json: { state: "ready", items: [], pending: [] },
      });
    expect(session.first()).toBe(true);
    return route.fulfill({
      status: 201,
      json: {
        state: "issued",
        credential: {
          id: firstAccount,
          name: "First account private note",
          scopes: ["repo"],
          created_at: 1795000000,
          expires_at: 1797592000,
          expired: false,
          token: "crab_pat_controlled_fixture_only",
        },
      },
    });
  });
  await page.goto("/-/settings/tokens");
  await page
    .getByLabel("Note", { exact: true })
    .fill("First account private note");
  await page
    .getByRole("button", { name: "Generate token", exact: true })
    .click();
  await page.getByRole("button", { name: "Reveal", exact: true }).click();
  await expect(
    page.getByLabel("Personal access token", { exact: true }),
  ).toHaveValue("crab_pat_controlled_fixture_only");
  await page
    .getByLabel("Note", { exact: true })
    .fill("Unsaved first account note");
  await session.switchAccount();
  await expect(
    page.getByLabel("Personal access token", { exact: true }),
  ).toHaveCount(0);
  await expect(page.getByLabel("Note", { exact: true })).toHaveValue(
    "GitHub CLI",
  );
  await expect(
    page.getByText("First account private note", { exact: false }),
  ).toHaveCount(0);
});
