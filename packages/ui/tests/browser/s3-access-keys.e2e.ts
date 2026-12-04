import { expect, test, type Page, type Route } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";
import { chooseSelectOption } from "./select";

const ACCESS_KEY_ID = "CRAB0190F3C1000070008000000000000001";

/// Signs Alice in and answers S3 key requests with `keys`.
async function routeApi(page: Page, keys: (route: Route) => Promise<void>) {
  await page.route("**/api/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/profile")
      return route.fulfill({ json: { profile: null } });
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: "test-csrf",
          sign_in_id: "01900000-0000-7000-8000-000000000090",
          user: { issuer: "test", subject: "alice", name: "Alice" },
        },
      });
    return keys(route);
  });
}

test("S3 access keys show their secret once and revoke from the list", async ({
  page,
}) => {
  const keys: object[] = [];
  let created: unknown;
  let revoked = 0;
  await routeApi(page, async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === "GET") {
      expect(path).toBe("/api/s3-access-keys");
      return route.fulfill({
        json: {
          state: "ready",
          enabled: true,
          pending: [],
          endpoint: "https://s3.crab.example.com",
          region: "us-east-1",
          keys,
        },
      });
    }
    expect(request.headers()["x-csrf-token"]).toBe("test-csrf");
    if (request.method() === "POST") {
      expect(path).toBe("/api/s3-access-keys");
      created = request.postDataJSON();
      const summary = {
        access_key_id: ACCESS_KEY_ID,
        name: "Notebook",
        scope: "write",
        created_at: 1795000000,
        expires_at: 1797592000,
        expired: false,
      };
      keys.push(summary);
      return route.fulfill({
        status: 201,
        json: {
          state: "issued",
          credential: { ...summary, secret_access_key: "f".repeat(40) },
        },
      });
    }
    expect(request.method()).toBe("DELETE");
    expect(path).toBe(`/api/s3-access-keys/${ACCESS_KEY_ID}`);
    revoked++;
    keys.length = 0;
    return route.fulfill({ status: 204 });
  });

  await page.goto("/-/settings/s3-keys");
  await expect(
    page.getByRole("heading", { name: "S3 access keys", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("You have no S3 access keys.", { exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await page.getByLabel("Note", { exact: true }).fill("Notebook");
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Access", exact: true }),
    "write",
  );
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Expiration", exact: true }),
    "60",
  );
  await page.getByRole("button", { name: "Generate key", exact: true }).click();
  const secret = page.getByLabel("Secret access key", { exact: true });
  await expect(secret).toHaveValue("f".repeat(40));
  await expect(secret).toHaveAttribute("type", "password");
  await expect(page.getByLabel("Access key ID", { exact: true })).toHaveValue(
    ACCESS_KEY_ID,
  );
  expect(created).toEqual({
    name: "Notebook",
    scope: "write",
    expires_in_days: 60,
    request_id: expect.any(String),
    expected_sign_in_id: "01900000-0000-7000-8000-000000000090",
  });
  await expect(
    page.getByText("endpoint_url = https://s3.crab.example.com", {
      exact: false,
    }),
  ).toBeVisible();
  await expect(
    page.getByText("Read and write · Created", { exact: false }),
  ).toBeVisible();
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await page.getByRole("button", { name: "Revoke", exact: true }).click();
  await expect(page.getByRole("status")).toHaveText("Revoked “Notebook”.");
  await expect(secret).toHaveCount(0);
  expect(
    await page.evaluate(() =>
      Object.keys(sessionStorage).some((key) =>
        key.startsWith("crab.s3-keys.submission."),
      ),
    ),
  ).toBe(false);
  await expect(
    page.getByText("You have no S3 access keys.", { exact: true }),
  ).toBeVisible();
  expect(revoked).toBe(1);
});

test("S3 access keys explain when the server does not serve S3", async ({
  page,
}) => {
  await routeApi(page, (route) =>
    route.fulfill({ json: { state: "missing", enabled: false } }),
  );
  await page.goto("/-/settings/s3-keys");
  await expect(
    page.getByText(
      "S3 access is not enabled on this server. You can still inspect, cancel or revoke existing requests and credentials.",
      {
        exact: true,
      },
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Generate key", exact: true }),
  ).toBeDisabled();
});
