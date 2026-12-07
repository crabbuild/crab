import { expect, test, type Page } from "@playwright/test";
import { openRecovery } from "./recovery";
const account = JSON.stringify(["test", "alice"]);
const key = `crab.personal-tokens.submission.v1:${account}`;
const originalSignIn = "01900000-0000-7000-8000-000000000090";
const credential = "01900000-0000-8000-8000-000000000092";
const families = [
  {
    family: "personal-access-tokens",
    route: "tokens",
    generate: "Generate token",
    secret: "Personal access token",
    recovery: "Saved token request",
    key: `crab.personal-tokens.submission.v1:${account}`,
  },
  {
    family: "s3-access-keys",
    route: "s3-keys",
    generate: "Generate key",
    secret: "Secret access key",
    recovery: "Saved S3 key request",
    key: `crab.s3-keys.submission.v1:${account}`,
  },
] as const;
async function setup(
  page: Page,
  family: (typeof families)[number],
  initial: "absent" | "pending" | "active" = "active",
) {
  const posts: { path: string; raw: string }[] = [];
  let signIn = originalSignIn;
  let state: "absent" | "pending" | "active" | "revoked" | "cancelled" =
    initial;
  let missing = false;
  let item: Record<string, unknown> | undefined;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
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
    if (path === "/api/profile")
      return route.fulfill({ json: { profile: null } });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === `/api/${family.family}` && request.method() === "GET")
      return route.fulfill({
        json: missing
          ? family.family === "s3-access-keys"
            ? { state: "missing", enabled: true }
            : { state: "missing" }
          : family.family === "personal-access-tokens"
            ? {
                state: "ready",
                items: item && state === "active" ? [item] : [],
                pending: item && state === "pending" ? [item] : [],
              }
            : {
                state: "ready",
                enabled: true,
                endpoint: null,
                region: "us-east-1",
                keys: item && state === "active" ? [item] : [],
                pending: item && state === "pending" ? [item] : [],
              },
      });
    if (
      path.startsWith(`/api/${family.family}`) &&
      request.method() === "POST"
    ) {
      posts.push({ path, raw: request.postData()! });
      const input = request.postDataJSON();
      if (path === `/api/${family.family}`) {
        item = {
          name: input.name,
          created_at: 1795000000,
          expires_at: 1797592000,
          expired: false,
          ...(family.family === "personal-access-tokens"
            ? { id: credential, scopes: input.scopes }
            : {
                access_key_id: `CRAB${credential.replaceAll("-", "").toUpperCase()}`,
                scope: input.scope,
              }),
        };
        return route.abort("failed");
      }
      if (path.endsWith("/cancel"))
        state =
          state === "active"
            ? "revoked"
            : state === "absent" || state === "pending"
              ? "cancelled"
              : state;
      return route.fulfill({
        json: {
          request_id: input.request_id,
          credential_id: credential,
          state,
        },
      });
    }
    return route.fulfill({ json: {} });
  });
  return {
    posts,
    newSignIn: () => {
      signIn = "01900000-0000-7000-8000-000000000091";
    },
    missing: () => {
      missing = true;
    },
  };
}
for (const family of families) {
  test(`${family.family} lost reply reloads without issuance replay and a new sign-in can cancel exact original input`, async ({
    page,
  }) => {
    const server = await setup(page, family);
    await page.goto(`/-/settings/${family.route}`);
    await page
      .getByRole("button", { name: family.generate, exact: true })
      .click();
    const recovery = await openRecovery(page, family.recovery);
    await expect(recovery).toBeVisible();
    await expect(
      recovery.getByRole("button", {
        name: "Inspect original credential request",
      }),
    ).toBeEnabled();
    await expect(recovery.getByRole("alert")).toHaveText(
      "The issuance outcome is uncertain. Inspect the original credential request, then cancel or revoke it if its secret was not saved. Do not submit issuance again.",
    );
    expect(server.posts).toHaveLength(1);
    const original = server.posts[0].raw;
    const saved = await page.evaluate(
      (key) => sessionStorage.getItem(key),
      family.key,
    );
    expect(JSON.parse(saved!).intent.prepared).toBe(original);
    server.newSignIn();
    await page.reload();
    await expect(
      page.getByRole("button", { name: family.generate, exact: true }),
    ).toBeDisabled();
    expect(server.posts).toHaveLength(1);
    await expect(
      page.getByRole("button", { name: "Revoke", exact: true }),
    ).toHaveCount(1);
    await openRecovery(page, family.recovery);
    await recovery
      .getByRole("button", { name: "Inspect original credential request" })
      .click();
    await expect(recovery.getByRole("status")).toContainText(
      "Original request: active",
    );
    await recovery
      .getByRole("button", { name: "Cancel or revoke original credential" })
      .click();
    await expect(recovery.getByRole("status")).toContainText(
      "Original request: revoked",
    );
    await expect(
      page.getByRole("button", { name: "Revoke", exact: true }),
    ).toHaveCount(0);
    await expect(
      page.getByText(
        family.family === "personal-access-tokens"
          ? "You have no personal access tokens."
          : "You have no S3 access keys.",
        { exact: true },
      ),
    ).toBeVisible();
    expect(server.posts.map(({ raw }) => raw)).toEqual([
      original,
      original,
      original,
    ]);
    expect(JSON.parse(original).expected_sign_in_id).toBe(originalSignIn);
    await expect(page.getByLabel(family.secret, { exact: true })).toHaveCount(
      0,
    );
    const exported = await recovery
      .getByRole("link", { name: "Export credential request" })
      .getAttribute("href");
    expect(decodeURIComponent(exported!.split(",", 2)[1])).toBe(saved);
    expect(Object.keys(JSON.parse(original))).not.toContain("csrf");
    await recovery
      .getByRole("button", { name: "Discard credential request", exact: true })
      .click();
    await recovery
      .getByRole("button", { name: "Confirm discard credential request" })
      .click();
    await expect(
      page.getByRole("button", { name: family.generate, exact: true }),
    ).toBeEnabled();
  });
  test(`${family.family} storage denial prevents issuance and preserves public input for export`, async ({
    page,
  }) => {
    const server = await setup(page, family);
    await page.addInitScript(() => {
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key, value) {
        if (/^crab\.(personal-tokens|s3-keys)\.submission/.test(key))
          throw new DOMException("quota", "QuotaExceededError");
        return set.call(this, key, value);
      };
    });
    await page.goto(`/-/settings/${family.route}`);
    await page
      .getByRole("button", { name: family.generate, exact: true })
      .click();
    await openRecovery(page, family.recovery);
    await expect(
      page.getByText(
        "The checkpoint could not be saved; no issuance request was sent.",
      ),
    ).toBeVisible();
    expect(server.posts).toHaveLength(0);
    await expect(
      page.getByRole("link", { name: "Export credential request" }),
    ).toBeVisible();
  });
}
test("unreadable credential requests stay exportable and account bound outside profile routes", async ({
  page,
}) => {
  const server = await setup(page, families[0]);
  const raw = JSON.stringify({
    format: 99,
    original: "unreadable public request",
  });
  await page.addInitScript(({ key, raw }) => sessionStorage.setItem(key, raw), {
    key,
    raw,
  });
  await page.goto("/-/settings/tokens");
  await expect(
    page.getByRole("button", { name: "Generate token", exact: true }),
  ).toBeDisabled();
  await page.evaluate(() => {
    history.pushState(null, "", "/-/settings/appearance");
    dispatchEvent(new PopStateEvent("popstate"));
  });
  await openRecovery(page, "Saved token request");
  const exported = page.getByRole("link", {
    name: "Export credential request",
  });
  await expect(exported).toBeVisible();
  expect(
    decodeURIComponent((await exported.getAttribute("href"))!.split(",", 2)[1]),
  ).toBe(raw);
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    raw,
  );
  expect(server.posts).toHaveLength(0);
});
test("absent status requires a durable cancellation before a replacement is offered", async ({
  page,
}) => {
  const server = await setup(page, families[0], "absent");
  await page.goto("/-/settings/tokens");
  await page
    .getByRole("button", { name: "Generate token", exact: true })
    .click();
  const recovery = await openRecovery(page, "Saved token request");
  await recovery
    .getByRole("button", { name: "Inspect original credential request" })
    .click();
  await expect(recovery.getByRole("status")).toContainText(
    "Issuance can still complete later.",
  );
  await expect(
    page.getByRole("button", { name: "Generate token", exact: true }),
  ).toBeDisabled();
  await recovery
    .getByRole("button", { name: "Cancel or revoke original credential" })
    .click();
  await expect(recovery.getByRole("status")).toContainText(
    "Original request: cancelled",
  );
  expect(server.posts.map(({ raw }) => raw)).toEqual(
    Array(3).fill(server.posts[0].raw),
  );
});
test("missing inventory is distinct from a ready empty credential list", async ({
  page,
}) => {
  const server = await setup(page, families[1]);
  server.missing();
  await page.goto("/-/settings/s3-keys");
  await expect(
    page.getByText(
      "The key inventory is not initialized. This is not a confirmed empty inventory.",
    ),
  ).toBeVisible();
  await expect(page.getByText("You have no S3 access keys.")).toHaveCount(0);
});

test("a stale secret body cannot display or clear a newer credential attempt", async ({
  page,
}) => {
  let signIn = originalSignIn;
  const bodies: string[] = [];
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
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
    if (path === "/api/profile")
      return route.fulfill({ json: { profile: null } });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/personal-access-tokens") {
      if (request.method() === "GET")
        return route.fulfill({
          json: { state: "ready", items: [], pending: [] },
        });
      bodies.push(request.postData()!);
      return route.fulfill({
        status: 201,
        json: {
          state: "issued",
          credential: {
            id: credential,
            name: "GitHub CLI",
            scopes: ["repo"],
            created_at: 1,
            expires_at: 2,
            expired: false,
            token:
              bodies.length === 1
                ? "secret-old-signin"
                : "secret-current-signin",
          },
        },
      });
    }
    return route.fulfill({ json: {} });
  });
  await page.goto("/-/settings/tokens");
  await page.evaluate(() => {
    const state = window as Window & { releaseOldCredential?: () => void };
    const original = window.fetch;
    let first = true;
    window.fetch = async (...args: Parameters<typeof fetch>) => {
      const response = await original(...args);
      if (
        first &&
        args[0] === "/api/personal-access-tokens" &&
        args[1]?.method === "POST"
      ) {
        first = false;
        const read = response.json.bind(response);
        response.json = async () => {
          const result: unknown = await read();
          await new Promise<void>((resolve) => {
            state.releaseOldCredential = resolve;
          });
          return result;
        };
      }
      return response;
    };
  });
  await page
    .getByRole("button", { name: "Generate token", exact: true })
    .click();
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          !!(window as Window & { releaseOldCredential?: () => void })
            .releaseOldCredential,
      ),
    )
    .toBe(true);
  signIn = "01900000-0000-7000-8000-000000000091";
  await page.evaluate(() => dispatchEvent(new Event("crab-session-expired")));
  const recovery = await openRecovery(page, "Saved token request");
  await expect(
    recovery.getByRole("button", {
      name: "Discard credential request",
      exact: true,
    }),
  ).toBeEnabled();
  await recovery
    .getByRole("button", { name: "Discard credential request", exact: true })
    .click();
  await recovery
    .getByRole("button", { name: "Confirm discard credential request" })
    .click();
  await page
    .getByRole("button", { name: "Generate token", exact: true })
    .click();
  await expect(
    page.getByLabel("Personal access token", { exact: true }),
  ).toHaveValue("secret-current-signin");
  const newer = await page.evaluate((key) => sessionStorage.getItem(key), key);
  await page.evaluate(() =>
    (
      window as Window & { releaseOldCredential?: () => void }
    ).releaseOldCredential?.(),
  );
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => requestAnimationFrame(() => resolve())),
  );
  await expect(
    page.getByLabel("Personal access token", { exact: true }),
  ).toHaveValue("secret-current-signin");
  expect(await page.evaluate((key) => sessionStorage.getItem(key), key)).toBe(
    newer,
  );
  expect(bodies).toHaveLength(2);
  expect(JSON.parse(bodies[0]).request_id).not.toBe(
    JSON.parse(bodies[1]).request_id,
  );
  expect(newer).not.toContain("secret-");
  await openRecovery(page, "Saved token request");
  expect(
    await recovery
      .getByRole("link", { name: "Export credential request" })
      .getAttribute("href"),
  ).not.toContain("secret-");
});
