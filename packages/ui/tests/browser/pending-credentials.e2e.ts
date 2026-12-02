import { expect, test, type Page } from "@playwright/test";
const cid = "01900000-0000-8000-8000-000000000092";
const families = [
  {
    path: "personal-access-tokens",
    route: "tokens",
    id: cid,
    section: "Unfinished token requests",
    generate: "Generate token",
    secret: "Personal access token",
  },
  {
    path: "s3-access-keys",
    route: "s3-keys",
    id: `CRAB${cid.replaceAll("-", "").toUpperCase()}`,
    section: "Unfinished S3 key requests",
    generate: "Generate key",
    secret: "Secret access key",
  },
] as const;
async function setup(
  page: Page,
  family: (typeof families)[number],
  options: { enabled?: boolean; activate?: boolean; hold?: boolean } = {},
) {
  let account = "alice";
  let state: "pending" | "active" | "fenced" = "pending";
  let release: (() => void) | undefined;
  let activated = false;
  const deletes: string[] = [];
  let posts = 0;
  let bobReads = 0;
  const item = {
    name: "Lost checkpoint",
    created_at: 1795000000,
    expires_at: 1797592000,
    expired: false,
    ...(family.path === "personal-access-tokens"
      ? { id: family.id, scopes: ["repo"] }
      : { access_key_id: family.id, scope: "read" }),
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "oidc",
          csrf: `${account}-csrf`,
          sign_in_id:
            account === "alice"
              ? "01900000-0000-7000-8000-000000000090"
              : "01900000-0000-7000-8000-000000000091",
          user: { issuer: "test", subject: account, name: account },
        },
      });
    if (path === "/api/profile")
      return route.fulfill({ json: { profile: null } });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === `/api/${family.path}` && request.method() === "GET") {
      if (account === "bob") bobReads++;
      const active = account === "alice" && state === "active" ? [item] : [];
      const pending = account === "alice" && state === "pending" ? [item] : [];
      return route.fulfill({
        json:
          family.path === "personal-access-tokens"
            ? { state: "ready", items: active, pending }
            : {
                state: "ready",
                enabled: options.enabled ?? true,
                endpoint: null,
                region: "us-east-1",
                keys: active,
                pending,
              },
      });
    }
    if (request.method() === "POST") {
      posts++;
      return route.abort();
    }
    if (request.method() === "DELETE") {
      expect(request.headers()["x-csrf-token"]).toBe("alice-csrf");
      expect(request.postData()).toBeNull();
      deletes.push(path);
      if (options.activate) {
        state = "active";
        activated = true;
      }
      if (options.hold)
        await new Promise<void>((resolve) => {
          release = resolve;
        });
      state = "fenced";
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ json: {} });
  });
  return {
    deletes,
    posts: () => posts,
    activated: () => activated,
    bobReads: () => bobReads,
    canRelease: () => !!release,
    release: () => release?.(),
    switchAccount: () => {
      account = "bob";
    },
  };
}
for (const family of families) {
  for (const activate of [false, true])
    test(`${family.path} recovers an indexed pending credential without local intent${activate ? " when activation wins first" : ""}`, async ({
      page,
    }) => {
      const server = await setup(page, family, { activate });
      await page.goto(`/-/settings/${family.route}`);
      const unfinished = page.getByRole("region", { name: family.section });
      await expect(unfinished).toBeVisible();
      await expect(
        unfinished.getByText("Unfinished issuance", { exact: true }),
      ).toBeVisible();
      await expect(
        unfinished.getByText(family.id, { exact: true }),
      ).toBeVisible();
      await expect(unfinished).toContainText("Requested");
      expect(
        await page.evaluate(() =>
          Object.keys(sessionStorage).some((key) =>
            /crab\.(personal-tokens|s3-keys)\.submission/.test(key),
          ),
        ),
      ).toBe(false);
      await expect(page.getByLabel(family.secret, { exact: true })).toHaveCount(
        0,
      );
      await unfinished
        .getByRole("button", { name: "Cancel or revoke", exact: true })
        .click();
      await expect(page.getByRole("status")).toHaveText(
        "Cancelled or revoked “Lost checkpoint”.",
      );
      await expect(unfinished).toHaveCount(0);
      await expect(
        page.getByRole("button", { name: "Revoke", exact: true }),
      ).toHaveCount(0);
      expect(server.deletes).toEqual([`/api/${family.path}/${family.id}`]);
      expect(server.activated()).toBe(activate);
      expect(server.posts()).toBe(0);
      await expect(page.getByLabel(family.secret, { exact: true })).toHaveCount(
        0,
      );
    });
  test(`${family.path} ignores an earlier account's negative response and list refresh`, async ({
    page,
  }) => {
    const server = await setup(page, family, { hold: true });
    await page.goto(`/-/settings/${family.route}`);
    const unfinished = page.getByRole("region", { name: family.section });
    await unfinished
      .getByRole("button", { name: "Cancel or revoke", exact: true })
      .click();
    await expect.poll(server.canRelease).toBe(true);
    server.switchAccount();
    await page.evaluate(() => dispatchEvent(new Event("crab-session-expired")));
    await expect(unfinished).toHaveCount(0);
    await expect.poll(server.bobReads).toBeGreaterThan(0);
    const reads = server.bobReads();
    server.release();
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
    );
    await expect(
      page.getByText("Cancelled or revoked “Lost checkpoint”.", {
        exact: true,
      }),
    ).toHaveCount(0);
    expect(server.bobReads()).toBe(reads);
    expect(server.posts()).toBe(0);
    await expect(
      page.getByRole("button", { name: family.generate, exact: true }),
    ).toBeEnabled();
  });
}
test("disabled S3 listener blocks issuance and retains pending credential cancellation", async ({
  page,
}) => {
  const family = families[1];
  const server = await setup(page, family, { enabled: false, activate: true });
  await page.goto("/-/settings/s3-keys");
  await expect(
    page.getByText(
      "S3 access is not enabled on this server. You can still inspect, cancel or revoke existing requests and credentials.",
      { exact: true },
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Generate key", exact: true }),
  ).toBeDisabled();
  const unfinished = page.getByRole("region", { name: family.section });
  await unfinished
    .getByRole("button", { name: "Cancel or revoke", exact: true })
    .click();
  await expect(page.getByRole("status")).toHaveText(
    "Cancelled or revoked “Lost checkpoint”.",
  );
  await expect(unfinished).toHaveCount(0);
  expect(server.deletes).toEqual([`/api/s3-access-keys/${family.id}`]);
  expect(server.posts()).toBe(0);
});
