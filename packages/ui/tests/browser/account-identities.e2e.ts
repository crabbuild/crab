import { expect, test, type Page, type Route } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";
import type { LinkRequest } from "../../src/lib/contracts";

const firstAccount = "01900000-0000-7000-8000-000000000501";
const secondAccount = "01900000-0000-7000-8000-000000000502";
const target = "01900000-0000-7000-8000-000000000201";
const linkRequest = "01900000-0000-7000-8000-000000000301";
const cursor = "01900000-0000-7000-8000-000000000050";

function session(account = firstAccount) {
  return {
    authenticated: true,
    account,
    mode: "account",
    csrf: `fixture-${account}`,
    user: {
      issuer: "https://github.com",
      subject: "4242",
      name: account === firstAccount ? "First account" : "Second account",
    },
  };
}
function identity(
  id: number,
  name: string,
  active = true,
  connectionActive = true,
  current = false,
) {
  return {
    id: `01900000-0000-7000-8000-${String(id).padStart(12, "0")}`,
    connection: {
      id: `01900000-0000-7000-8000-${String(id + 100).padStart(12, "0")}`,
      name,
      protocol: "oidc",
      active: connectionActive,
    },
    active,
    current,
    version: 1,
    incarnation: 1,
  };
}
async function base(page: Page, readSession: () => object = session) {
  await page.route("**/auth/connections*", (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: target,
            name: "New sign-in provider",
            protocol: "github",
            can_sign_up: false,
          },
        ],
        next: null,
      },
    }),
  );
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/session")
      return route.fulfill({ json: readSession() });
    if (pathname === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (pathname === "/api/repos")
      return route.fulfill({ json: { repositories: [] } });
    return route.fulfill({ status: 404, json: {} });
  });
}

test("own identities keep filtered empty pages pageable and show current, retired and unavailable methods", async ({
  page,
}) => {
  await base(page);
  await page.route("**/api/account/identities?*", (route) => {
    expect(new URL(route.request().url()).searchParams.get("after")).toBe(
      cursor,
    );
    return route.fulfill({
      json: {
        items: [
          identity(51, "Corporate SSO", true, true, true),
          identity(52, "Retired identity", false),
          identity(53, "Stopped connection", true, false),
        ],
        next: null,
      },
    });
  });
  await page.route("**/api/account/identities", (route) =>
    route.fulfill({ json: { items: [], next: cursor } }),
  );
  await page.goto("/-/settings/account");
  await expect(
    page.getByRole("button", { name: "Load more identities" }),
  ).toBeVisible();
  await expect(
    page.getByText(
      "No platform sign-in identities are connected to this account.",
    ),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Load more identities" }).click();
  const list = page.getByRole("list", { name: "Your sign-in identities" });
  await expect(list.getByText("Corporate SSO", { exact: true })).toBeVisible();
  await expect(
    list.getByText("Current sign-in", { exact: true }),
  ).toBeVisible();
  await expect(
    list.getByText("Connection unavailable", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Load more identities" }),
  ).toHaveCount(0);
  await page.setViewportSize({ width: 390, height: 844 });
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
});

test("directory errors stay visible and retry fetches current identities", async ({
  page,
}) => {
  await base(page);
  let calls = 0;
  let unavailable = true;
  await page.route("**/api/account/identities", (route) => {
    calls += 1;
    return unavailable
      ? route.fulfill({
          status: 503,
          json: { error: { message: "Identity directory is unavailable" } },
        })
      : route.fulfill({ json: { items: [], next: null } });
  });
  await page.goto("/-/settings/account");
  await expect(page.getByRole("alert")).toContainText(
    "Identity directory is unavailable",
  );
  const before = calls;
  unavailable = false;
  await page.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(
    page.getByText(
      "No platform sign-in identities are connected to this account.",
    ),
  ).toBeVisible();
  expect(calls).toBe(before + 1);
});

test("local installation settings do not request interactive account identities", async ({
  page,
}) => {
  await base(page, () => ({
    authenticated: true,
    account: null,
    mode: "local",
    user: null,
    csrf: null,
  }));
  let calls = 0;
  await page.route("**/api/account/identities*", (route) => {
    calls += 1;
    return route.fulfill({ json: { items: [], next: null } });
  });
  await page.goto("/-/settings/account");
  await expect(
    page.getByText(
      "Local installation access does not use connected sign-in identities.",
    ),
  ).toBeVisible();
  expect(calls).toBe(0);
});

test("account switch cannot join or display the previous account's pending identity response", async ({
  page,
}) => {
  let current = firstAccount;
  await base(page, () => session(current));
  const first: Route[] = [];
  let secondCalls = 0;
  await page.route("**/api/account/identities", (route) => {
    if (current === firstAccount) {
      first.push(route);
      return;
    }
    secondCalls += 1;
    return route.fulfill({
      json: { items: [identity(2, "Second account identity")], next: null },
    });
  });
  await page.goto("/-/settings/account");
  await expect.poll(() => first.length).toBeGreaterThan(0);
  current = secondAccount;
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByRole("list", { name: "Your sign-in identities" }),
  ).toContainText("Second account identity");
  await Promise.all(
    first.map((route) =>
      route.fulfill({
        json: {
          items: [identity(1, "First account private identity")],
          next: null,
        },
      }),
    ),
  );
  await expect(page.getByText("First account private identity")).toHaveCount(0);
  expect(secondCalls).toBeGreaterThan(0);
});

async function chooseMethods(page: Page) {
  await page
    .getByRole("combobox", { name: "Confirm your existing account with" })
    .click();
  await page
    .getByRole("option", { name: /Existing corporate identity/ })
    .click();
  await page
    .getByRole("combobox", { name: "Connect an identity from" })
    .click();
  await page
    .getByRole("option", { name: "New sign-in provider", exact: true })
    .click();
}

test("a GitHub session may confirm through an existing OIDC identity and lost-start retry preserves its intent", async ({
  page,
}) => {
  await base(page);
  const payloads: LinkRequest[] = [];
  await page.route("**/api/account/identities", (route) => {
    if (route.request().method() === "GET")
      return route.fulfill({
        json: {
          items: [identity(1, "Existing corporate identity")],
          next: null,
        },
      });
    const input = route.request().postDataJSON() as LinkRequest;
    expect(route.request().headers()["x-csrf-token"]).toBe(
      `fixture-${firstAccount}`,
    );
    expect(Object.keys(input).sort()).toEqual([
      "request_id",
      "source_binding",
      "target_connection",
    ]);
    expect(input.source_binding).toBe(identity(1, "").id);
    expect(input.target_connection).toBe(target);
    payloads.push(input);
    if (payloads.length === 1) return route.abort("failed");
    return route.fulfill({
      json: {
        request_id: input.request_id,
        authorization_url: new URL(
          "/fixture-source-confirmation",
          route.request().url(),
        ).href,
        expires_at: Math.floor(Date.now() / 1000) + 300,
      },
    });
  });
  await page.route("**/fixture-source-confirmation", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<h1>Existing identity confirmation</h1>",
    }),
  );
  await page.goto("/-/settings/account");
  await chooseMethods(page);
  await page
    .getByRole("button", { name: "Confirm and connect identity" })
    .evaluate((button) => {
      const form = (button as HTMLButtonElement).form!;
      form.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
      form.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
    });
  await expect(page.getByRole("alert")).toContainText("The response was lost");
  await expect(
    page.getByRole("combobox", { name: "Confirm your existing account with" }),
  ).toBeDisabled();
  await page
    .getByRole("button", { name: "Retry confirmation", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Existing identity confirmation" }),
  ).toBeVisible();
  expect(payloads).toHaveLength(2);
  expect(payloads[1]).toEqual(payloads[0]);
});

test("GitHub-only recovery is shown only after all own methods have been reviewed", async ({
  page,
}) => {
  await base(page);
  const github = {
    ...identity(1, "GitHub method"),
    connection: {
      ...identity(1, "GitHub method").connection,
      protocol: "github",
    },
  };
  await page.route("**/api/account/identities", (route) =>
    route.fulfill({ json: { items: [github], next: cursor } }),
  );
  await page.route("**/api/account/identities?*", (route) =>
    route.fulfill({
      json: {
        items: [
          identity(51, "Retired SSO", false),
          identity(52, "Replaced SSO", true, false),
        ],
        next: null,
      },
    }),
  );
  await page.goto("/-/settings/account");
  await expect(
    page.getByText(
      /Contact your server administrator for audited account recovery/,
    ),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Load more identities" }).click();
  await expect(
    page.getByText(
      /Contact your server administrator for audited account recovery/,
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Confirm and connect identity" }),
  ).toHaveCount(0);
});

test("saved committing request recovers exact native intent and success refreshes the actual own list", async ({
  page,
}) => {
  await base(page);
  let linked = false;
  let resumes = 0;
  await page.route("**/api/account/identities", (route) =>
    route.fulfill({
      json: {
        items: [
          identity(1, "Existing corporate identity"),
          ...(linked ? [identity(2, "Newly connected identity")] : []),
        ],
        next: null,
      },
    }),
  );
  await page.route(
    `**/api/account/identities/requests/${linkRequest}`,
    (route) => {
      if (route.request().method() === "POST") {
        expect(route.request().headers()["x-csrf-token"]).toBe(
          `fixture-${firstAccount}`,
        );
        expect(route.request().postDataJSON()).toEqual({});
        resumes += 1;
        linked = true;
        return route.fulfill({
          json: { state: "linked", identity: identity(2, "").id },
        });
      }
      return route.fulfill({
        json: {
          state: "committing",
          expires_at: Math.floor(Date.now() / 1000) + 300,
        },
      });
    },
  );
  await page.goto(`/-/settings/account?identity_link=${linkRequest}`);
  await expect(
    page.getByText("Sign-in identity connected to your account."),
  ).toHaveCount(0);
  await page
    .getByRole("button", { name: "Retry completion", exact: true })
    .click();
  await expect(
    page.getByText("Sign-in identity connected to your account."),
  ).toBeVisible();
  await expect(
    page.getByRole("list", { name: "Your sign-in identities" }),
  ).toContainText("Newly connected identity");
  expect(resumes).toBe(1);
});

test("a callback UUID alone does not claim success and changing it clears the preceding result", async ({
  page,
}) => {
  await base(page);
  const other = "01900000-0000-7000-8000-000000000302";
  await page.route("**/api/account/identities", (route) =>
    route.fulfill({
      json: { items: [identity(1, "Existing corporate identity")], next: null },
    }),
  );
  await page.route("**/api/account/identities/requests/*", (route) =>
    route.fulfill({
      json: route.request().url().endsWith(linkRequest)
        ? { state: "linked", identity: identity(1, "").id }
        : {
            state: "awaiting_target",
            expires_at: Math.floor(Date.now() / 1000) + 300,
          },
    }),
  );
  await page.goto(`/-/settings/account?identity_link=${linkRequest}`);
  await expect(
    page.getByText("Sign-in identity connected to your account."),
  ).toBeVisible();
  await page.evaluate((request) => {
    history.pushState(null, "", `/-/settings/account?identity_link=${request}`);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, other);
  await expect(
    page.getByText(
      "Complete verification with the identity you want to connect.",
    ),
  ).toBeVisible();
  await expect(
    page.getByText("Sign-in identity connected to your account."),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Retry completion", exact: true }),
  ).toHaveCount(0);
});

for (const [status, message] of [
  [
    { state: "identity_unavailable" },
    "This identity cannot be connected to this account.",
  ],
  [{ state: "expired" }, "This identity confirmation expired."],
  [
    { state: "failed", reason: "account_changed" },
    "Your account or sign-in authority changed.",
  ],
  [
    { state: "failed", reason: "oidc_authentication_required" },
    "Complete a fresh authentication with an existing OpenID Connect sign-in identity",
  ],
] as const) {
  test(`link refusal ${status.state}${"reason" in status ? `:${status.reason}` : ""} is visible without optimistic success`, async ({
    page,
  }) => {
    await base(page);
    await page.route("**/api/account/identities", (route) =>
      route.fulfill({ json: { items: [], next: null } }),
    );
    await page.route(
      `**/api/account/identities/requests/${linkRequest}`,
      (route) => route.fulfill({ json: status }),
    );
    await page.goto(`/-/settings/account?identity_link=${linkRequest}`);
    await expect(page.getByText(message, { exact: false })).toBeVisible();
    await expect(
      page.getByText("Sign-in identity connected to your account."),
    ).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Retry completion", exact: true }),
    ).toHaveCount(0);
  });
}

test("a null identity response remains an error instead of an empty or successful result", async ({
  page,
}) => {
  await base(page);
  await page.route("**/api/account/identities", (route) =>
    route.fulfill({ json: null }),
  );
  await page.goto("/-/settings/account");
  await expect(page.getByRole("alert")).toContainText(
    "The server returned an invalid identity response.",
  );
  await expect(
    page.getByText(
      "No platform sign-in identities are connected to this account.",
    ),
  ).toHaveCount(0);
  await expect(
    page.getByText("Sign-in identity connected to your account."),
  ).toHaveCount(0);
});
