import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

const oidc = "01900000-0000-7000-8000-000000000001";
const github = "01900000-0000-7000-8000-000000000002";
const work = {
  id: oidc,
  name: "Work SSO",
  protocol: "oidc",
  can_sign_up: false,
};

async function session(page: Page, authenticated = false) {
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated,
        mode: "account",
        account: authenticated ? "01900000-0000-7000-8000-000000000501" : null,
        user: authenticated
          ? { issuer: "fixture", subject: "alice", name: "Alice" }
          : null,
        csrf: authenticated ? "csrf" : null,
      },
    }),
  );
  await page.route("**/api/repos*", (route) =>
    route.fulfill({ json: { repositories: [] } }),
  );
}

async function connections(page: Page, items = [work]) {
  await page.route(/\/auth\/connections(?:\?.*)?$/, (route) =>
    route.fulfill({ json: { items, next: null } }),
  );
  await page.route(/\/auth\/connections\/[^/]+\/login(?:\?.*)?$/, (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<h1>Provider selected</h1>",
    }),
  );
}

test("OIDC choice preserves the destination on retry and explains provider registration", async ({
  page,
}) => {
  await session(page);
  await connections(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(
    "/demo/parity/issues?state=closed&auth_error=sign_in_failed#issuecomment-7",
  );
  await expect(
    page.getByRole("heading", { name: "Sign in to Crab" }),
  ).toBeVisible();
  await expect(page).toHaveTitle("Sign in to Crab");
  await expect(page.getByRole("banner")).toHaveCount(0);
  await expect(page.locator(".sign-in-logo img")).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("Try again");
  await expect(
    page.getByText(/if your provider offers registration/i),
  ).toBeVisible();
  await expect(page.getByRole("link", { name: /Sign up/ })).toHaveCount(0);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
  const requested = page.waitForRequest(
    (request) =>
      new URL(request.url()).pathname === `/auth/connections/${oidc}/login`,
  );
  const signIn = page.getByRole("link", {
    name: "Continue with Work SSO",
    exact: true,
  });
  await signIn.focus();
  await signIn.press("Enter");
  expect(new URL((await requested).url()).searchParams.get("return_to")).toBe(
    "/demo/parity/issues?state=closed#issuecomment-7",
  );
  await expect(
    page.getByRole("heading", { name: "Provider selected" }),
  ).toBeVisible();
});

test("multiple connections use their tested registration capabilities without choosing a default", async ({
  page,
}) => {
  await session(page);
  await connections(page, [
    { ...work, can_sign_up: true },
    { id: github, name: "GitHub", protocol: "github", can_sign_up: false },
  ]);
  await page.goto("/demo/parity?tab=issues");
  await expect(
    page.getByRole("link", { name: "Continue with Work SSO", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Continue with GitHub", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Sign up with GitHub", exact: true }),
  ).toHaveAttribute("href", "https://github.com/signup");
  await expectNoAccessibilityViolations(page);
  const requested = page.waitForRequest(
    (request) =>
      new URL(request.url()).pathname === `/auth/connections/${oidc}/login`,
  );
  await page
    .getByRole("link", { name: "Sign up with Work SSO", exact: true })
    .click();
  const query = new URL((await requested).url()).searchParams;
  expect(query.get("sign_up")).toBe("true");
  expect(query.get("return_to")).toBe("/demo/parity?tab=issues");
});

test("an empty intermediate page offers continuation before terminal unavailability", async ({
  page,
}) => {
  await session(page);
  await page.route(/\/auth\/connections(?:\?.*)?$/, (route) => {
    const after = new URL(route.request().url()).searchParams.get("after");
    return route.fulfill({
      json: after ? { items: [work], next: null } : { items: [], next: github },
    });
  });
  await page.goto("/-/sign-in?return_to=%2F-%2Fnotifications");
  await expect(
    page.getByText("No sign-in connections are available.", { exact: false }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Load more sign-in options" }).click();
  await expect(
    page.getByRole("link", { name: "Continue with Work SSO" }),
  ).toHaveAttribute(
    "href",
    `/auth/connections/${oidc}/login?return_to=%2F-%2Fnotifications`,
  );
});

test("terminal empty and failed reads support explicit retry", async ({
  page,
}) => {
  await session(page);
  let requests = 0;
  await page.route(/\/auth\/connections(?:\?.*)?$/, (route) => {
    requests++;
    if (requests === 1)
      return route.fulfill({
        status: 503,
        json: {
          error: { message: "Connection choices are temporarily unavailable" },
        },
      });
    return route.fulfill({
      json: { items: requests === 2 ? [] : [work], next: null },
    });
  });
  await page.goto("/-/sign-in");
  await expect(page.getByRole("alert")).toContainText(
    "Connection choices are temporarily unavailable",
  );
  await page.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(
    page
      .getByRole("status")
      .filter({ hasText: "No sign-in connections are available" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Reload sign-in options" }).click();
  await expect(
    page.getByRole("link", { name: "Continue with Work SSO" }),
  ).toBeVisible();
});

test("authenticated reauthentication choices refuse unsafe return destinations and show disabled outcomes", async ({
  page,
}) => {
  await session(page, true);
  await connections(page);
  await page.goto(
    "/-/sign-in?return_to=https%3A%2F%2Fexternal.example%2F&auth_error=connection_unavailable",
  );
  await expect(
    page.getByRole("heading", { name: "Sign in to Crab" }),
  ).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("no longer available");
  await expect(
    page.getByRole("link", { name: "Continue with Work SSO" }),
  ).toHaveAttribute("href", `/auth/connections/${oidc}/login?return_to=%2F`);
  await expect(page.locator('a[href^="https://external.example"]')).toHaveCount(
    0,
  );
});

test("a valid long connection name stays readable without overflowing the mobile chooser", async ({
  page,
}) => {
  await session(page);
  const name = "A".repeat(100);
  await connections(page, [{ ...work, name }]);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/-/sign-in");
  await expect(page.getByRole("heading", { name, exact: true })).toBeVisible();
  await expect(
    page.getByRole("link", { name: `Continue with ${name}`, exact: true }),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    ),
  ).toBe(true);
});
