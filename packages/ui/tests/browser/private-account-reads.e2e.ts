import { expect, test } from "@playwright/test";
import { mockPullRequest } from "./pulls/fixture";

for (const surface of [
  "saved replies",
  "notification filters",
  "inbox",
] as const) {
  test(`${surface} cannot display a previous account's delayed private response`, async ({
    page,
  }) => {
    await mockPullRequest(page);
    const firstAccount = "01900000-0000-7000-8000-000000000501";
    const secondAccount = "01900000-0000-7000-8000-000000000502";
    let account = firstAccount;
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
    await page.route("**/api/session", (route) =>
      route.fulfill({
        json: {
          authenticated: true,
          account,
          mode: "account",
          csrf: `fixture-${account}`,
          user: {
            issuer: "https://identity.test",
            subject: "same-subject",
            name: account === firstAccount ? "First account" : "Second account",
          },
        },
      }),
    );
    await page.route("**/api/profile", (route) =>
      route.fulfill({ json: { profile: null } }),
    );
    await page.route(
      (url) => url.pathname === "/api/notifications",
      (route) => route.fulfill({ json: { items: [], next: null } }),
    );
    await page.route(
      (url) => url.pathname === path,
      (route) => {
        if (account === firstAccount) {
          releaseFirst = () => route.fulfill({ json: data(true) });
          return;
        }
        return route.fulfill({ json: data(false) });
      },
    );
    await page.goto(replies ? "/-/settings/saved-replies" : "/-/notifications");
    await expect.poll(() => !!releaseFirst).toBe(true);
    account = secondAccount;
    await page.evaluate(() =>
      window.dispatchEvent(new Event("crab-session-expired")),
    );
    await expect(
      page.getByRole("button", { name: "Open user menu" }),
    ).toHaveAttribute("title", "Second account");
    await page.evaluate(
      () =>
        new Promise((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(resolve)),
        ),
    );
    await releaseFirst!();
    if (replies) {
      await expect(
        page.getByRole("heading", {
          name: "Second account entry",
          exact: true,
        }),
      ).toBeVisible();
    } else if (inbox) {
      await expect(
        page.getByText(/^(First account private entry|Second account entry)$/),
      ).toBeVisible();
      await expect(
        page.getByText("First account private entry", { exact: true }),
      ).toHaveCount(0);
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
    await expect(
      page.getByText("First account private entry", { exact: true }),
    ).toHaveCount(0);
  });
}

test("switching accounts disposes a revealed credential and its unsaved form", async ({
  page,
}) => {
  await mockPullRequest(page);
  const firstAccount = "01900000-0000-7000-8000-000000000501";
  const secondAccount = "01900000-0000-7000-8000-000000000502";
  let account = firstAccount;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        account,
        mode: "account",
        csrf: `fixture-${account}`,
        user: {
          issuer: "https://identity.test",
          subject: "same-subject",
          name: account === firstAccount ? "First account" : "Second account",
        },
      },
    }),
  );
  await page.route("**/api/personal-access-tokens", (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: [] });
    expect(account).toBe(firstAccount);
    return route.fulfill({
      status: 201,
      json: {
        id: firstAccount,
        name: "First account private note",
        scopes: ["repo"],
        created_at: 1795000000,
        expires_at: 1797592000,
        expired: false,
        token: "crab_pat_controlled_fixture_only",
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
  account = secondAccount;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("button", { name: "Open user menu" }),
  ).toHaveAttribute("title", "Second account");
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
