import { chooseSelectOption } from "./select";
import { expect, test } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
} from "./accessibility";

test("Personal access tokens show their secret once and revoke from the list", async ({
  page,
}) => {
  const id = "0190f3c1-0000-7000-8000-000000000001";
  const tokens: object[] = [];
  let created: unknown;
  let revoked = 0;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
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
    if (request.method() === "GET") {
      expect(path).toBe("/api/personal-access-tokens");
      return route.fulfill({
        json: { state: "ready", items: tokens, pending: [] },
      });
    }
    expect(request.headers()["x-csrf-token"]).toBe("test-csrf");
    if (request.method() === "POST") {
      expect(path).toBe("/api/personal-access-tokens");
      created = request.postDataJSON();
      const summary = {
        id,
        name: "GitHub CLI",
        scopes: ["repo", "read:org", "gist"],
        created_at: 1795000000,
        expires_at: 1797592000,
        expired: false,
      };
      tokens.push(summary);
      return route.fulfill({
        status: 201,
        json: {
          state: "issued",
          credential: { ...summary, token: "crab_pat_fixture" },
        },
      });
    }
    expect(request.method()).toBe("DELETE");
    expect(path).toBe(`/api/personal-access-tokens/${id}`);
    revoked++;
    tokens.length = 0;
    return route.fulfill({ status: 204 });
  });

  await page.goto("/-/settings/tokens");
  await expect(
    page.getByRole("heading", { name: "Personal access tokens", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("You have no personal access tokens.", { exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await chooseSelectOption(
    page.getByRole("combobox", { name: "Expiration", exact: true }),
    "90",
  );
  await page
    .getByRole("button", { name: "Generate token", exact: true })
    .click();
  const token = page.getByLabel("Personal access token", { exact: true });
  await expect(token).toHaveValue("crab_pat_fixture");
  await expect(token).toHaveAttribute("type", "password");
  expect(created).toEqual({
    name: "GitHub CLI",
    scopes: ["repo", "read:org", "gist"],
    expires_in_days: 90,
    request_id: expect.any(String),
    expected_sign_in_id: "01900000-0000-7000-8000-000000000090",
  });
  const host = new URL(page.url()).host;
  await expect(
    page.getByText(`gh auth setup-git --hostname ${host}`, { exact: false }),
  ).toBeVisible();
  await expect(
    page.getByText("repo, read:org, gist", { exact: false }),
  ).toBeVisible();
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await page.getByRole("button", { name: "Revoke", exact: true }).click();
  await expect(page.getByRole("status")).toHaveText("Revoked “GitHub CLI”.");
  await expect(token).toHaveCount(0);
  expect(
    await page.evaluate(() =>
      Object.keys(sessionStorage).some((key) =>
        key.startsWith("crab.personal-tokens.submission."),
      ),
    ),
  ).toBe(false);
  await expect(
    page.getByText("You have no personal access tokens.", { exact: true }),
  ).toBeVisible();
  expect(revoked).toBe(1);
});

for (const boundary of ["sign-in", "view"] as const)
  test(`a token body from an earlier ${boundary} stays hidden without reissuing the credential`, async ({
    page,
  }) => {
    let signIn = "01900000-0000-7000-8000-000000000090";
    let issues = 0;
    const tokens: object[] = [];
    await page.route("**/api/**", async (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === "/api/session")
        return route.fulfill({
          json: {
            authenticated: true,
            mode: "oidc",
            csrf: "csrf",
            sign_in_id: signIn,
            user: { issuer: "test", subject: "alice", name: "Alice" },
          },
        });
      if (path === "/api/notifications/unread")
        return route.fulfill({ json: { unread: false } });
      if (path === "/api/profile")
        return route.fulfill({ json: { profile: null } });
      if (path === "/api/personal-access-tokens") {
        if (route.request().method() === "GET")
          return route.fulfill({
            json: { state: "ready", items: tokens, pending: [] },
          });
        issues += 1;
        const summary = {
          id: "01900000-0000-7000-8000-000000000092",
          name: "GitHub CLI",
          scopes: ["repo"],
          created_at: 1795000000,
          expires_at: 1797592000,
          expired: false,
        };
        tokens.push(summary);
        return route.fulfill({
          status: 201,
          json: {
            state: "issued",
            credential: { ...summary, token: "crab_pat_old_signin" },
          },
        });
      }
      return route.fulfill({ json: {} });
    });
    await page.goto("/-/settings/tokens");
    await page.evaluate((boundary) => {
      const state = window as Window & { releaseTokenBody?: () => void };
      const original = window.fetch;
      window.fetch = async (...args: Parameters<typeof fetch>) => {
        const response = await original(...args);
        if (
          args[0] === "/api/personal-access-tokens" &&
          args[1]?.method === "POST"
        ) {
          const read = response.json.bind(response);
          response.json = async () => {
            const body: unknown = await read();
            if (boundary === "view") {
              if (typeof body !== "object" || body === null)
                throw new Error("Invalid token fixture");
              let settlements = 0;
              return new Proxy(body, {
                get(target, key, receiver) {
                  if (key === "then" && ++settlements === 2) {
                    history.pushState(
                      null,
                      "",
                      location.pathname + "#new-view",
                    );
                    window.dispatchEvent(new PopStateEvent("popstate"));
                  }
                  return Reflect.get(target, key, receiver);
                },
              });
            }
            await new Promise<void>((resolve) => {
              state.releaseTokenBody = resolve;
            });
            return body;
          };
        }
        return response;
      };
    }, boundary);
    await page
      .getByRole("button", { name: "Generate token", exact: true })
      .click();
    await expect.poll(() => issues).toBe(1);
    if (boundary === "sign-in") {
      await expect
        .poll(() =>
          page.evaluate(
            () =>
              !!(window as Window & { releaseTokenBody?: () => void })
                .releaseTokenBody,
          ),
        )
        .toBe(true);
      signIn = "01900000-0000-7000-8000-000000000091";
      await page.evaluate(() =>
        window.dispatchEvent(new Event("crab-session-expired")),
      );
      await expect(
        page.getByRole("button", { name: "Generate token", exact: true }),
      ).toBeDisabled();
      await page.evaluate(() =>
        (
          window as Window & { releaseTokenBody?: () => void }
        ).releaseTokenBody?.(),
      );
    } else {
      await expect(page).toHaveURL(/#new-view$/);
      await expect(
        page.getByRole("button", { name: "Generate token", exact: true }),
      ).toBeDisabled();
    }
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
    );
    await expect(
      page.getByLabel("Personal access token", { exact: true }),
    ).toHaveCount(0);
    expect(issues).toBe(1);
    expect(
      await page.evaluate(() =>
        [...Object.values(sessionStorage), ...Object.values(localStorage)].some(
          (value) => value.includes("crab_pat_old_signin"),
        ),
      ),
    ).toBe(false);
  });
