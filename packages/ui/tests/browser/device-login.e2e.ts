import { test, expect } from "@playwright/test";
import { expectNoAccessibilityViolations } from "./accessibility";

const session = {
  authenticated: true,
  mode: "oidc",
  csrf: "fixture",
  sign_in_id: "first",
};
const path = "/-/login/device";

test("terminal approval recovers from a session error and limits the decision to the previewed code", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 620 });
  await page.route("**/api/session", (r) => r.fulfill({ json: session }));
  await page.route("**/api/session", (r) => r.fulfill({ status: 503 }), {
    times: 1,
  });
  await page.goto(path);
  await page.getByRole("button", { name: "Try again" }).click();
  const code = page.getByLabel("Code from your terminal");
  await code.fill("abcde-fghjk");
  await page.route("**/api/cli/device/preview", (r) =>
    r.fulfill({
      json: {
        origin: new URL(page.url()).origin,
        account: "a-long-account-name-for-narrow-device-approval-screens",
        scopes: ["repo"],
        expires_in_days: 1,
        confirmation: "preview",
      },
    }),
  );
  await page.route("**/api/cli/device/decision", (r) =>
    r.fulfill({ status: 204 }),
  );
  await code.press("Enter");
  await expect(page.getByText("ABCDE-FGHJK")).toBeVisible();
  await expectNoAccessibilityViolations(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  const decision = page.waitForRequest("**/api/cli/device/decision");
  await page.getByRole("button", { name: "Deny" }).click();
  expect((await decision).postDataJSON()).toEqual({
    user_code: "ABCDE-FGHJK",
    confirmation: "preview",
    approve: false,
  });
  await expect(page.getByRole("status")).toContainText("Access denied");
});

test("foreign previews never expose approval actions", async ({ page }) => {
  await page.route("**/api/session", (r) => r.fulfill({ json: session }));
  await page.route("**/api/cli/device/preview", (r) =>
    r.fulfill({
      json: { origin: "https://other.test", confirmation: "wrong" },
    }),
  );
  await page.goto(path);
  const code = page.getByLabel("Code from your terminal");
  await code.fill("ABCDE-FGHJK");
  await code.press("Enter");
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Approve sign-in" }),
  ).toHaveCount(0);
  await code.clear();
  await expect(page.getByRole("alert")).toHaveCount(0);
});
