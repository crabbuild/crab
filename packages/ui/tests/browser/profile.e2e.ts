import { chooseSelectOption } from "./select";
import { expect, test, type Page } from "@playwright/test";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
  contrastRatio,
} from "./accessibility";

const id = "01900000-0000-7000-8000-000000000001";
interface Profile {
  id: string;
  handle: string;
  name: string;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
}
async function fixture(page: Page, suggestedHandle?: string) {
  const state: {
    profile: Profile | null;
    ready: boolean;
    loseReply: boolean;
    writes: unknown[];
    reads: string[];
  } = { profile: null, ready: true, loseReply: false, writes: [], reads: [] };
  await page.route("**/api/**", async (route) => {
    const request = route.request(),
      path = new URL(request.url()).pathname;
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (
      path === "/api/notifications" ||
      path === "/api/organizations" ||
      path === "/api/discussion-search" ||
      path === "/api/personal-work"
    )
      return route.fulfill({ json: { items: [], next: null } });
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: suggestedHandle ? "github" : "oidc",
          csrf: "csrf",
          user: { issuer: "fixture", subject: "alice", name: "Alice" },
        },
      });
    if (path === "/api/repos") {
      state.reads.push(request.url());
      return route.fulfill({ json: { repositories: [] } });
    }
    if (path === `/api/actors/${id}`)
      return route.fulfill({ json: state.profile });
    if (path === `/api/actors/${id}/repositories`) {
      state.reads.push(request.url());
      return route.fulfill({ json: { repositories: [], next: null } });
    }
    if (path === "/api/profile/review-availability")
      return route.fulfill({
        json: { version: 0, busy: false, expires_at_ms: null },
      });
    expect(path).toBe("/api/profile");
    if (!state.ready)
      return route.fulfill({
        status: 503,
        json: {
          error: {
            code: "directory_unavailable",
            message:
              "Profiles are not ready. Contact your server administrator.",
          },
        },
      });
    if (request.method() === "GET")
      return route.fulfill({
        headers: { "Server-Timing": "directory;dur=2" },
        json: {
          profile: state.profile,
          suggested_handle: state.profile ? undefined : suggestedHandle,
        },
      });
    expect(request.headers()["x-csrf-token"]).toBe("csrf");
    const input = request.postDataJSON() as {
      request_id?: string;
      handle: string;
      name: string;
      version?: number;
    };
    state.writes.push(input);
    if (input.handle === "taken")
      return route.fulfill({
        status: 409,
        json: {
          error: {
            code: "handle_taken",
            message: "This username is already taken",
          },
        },
      });
    if (
      request.method() === "PATCH" &&
      input.version !== state.profile?.version
    )
      return route.fulfill({
        status: 409,
        json: {
          error: {
            code: "conflict",
            message: "This content changed; reload before saving your draft",
          },
        },
      });
    state.profile = {
      id,
      handle: input.handle,
      name: input.name,
      version:
        request.method() === "POST" ? 1 : (state.profile?.version ?? 0) + 1,
      created_at_ms: 1700000000000,
      updated_at_ms: 1700000000000,
    };
    if (state.loseReply) {
      state.loseReply = false;
      return route.abort("failed");
    }
    return route.fulfill({
      status: request.method() === "POST" ? 201 : 200,
      json: state.profile,
    });
  });
  return state;
}

test("the suggested GitHub username is editable and the saved username can be changed later", async ({
  page,
}) => {
  const state = await fixture(page, "octocat");
  await page.goto("/-/profile");
  const username = page.getByLabel("Username", { exact: true });
  await expect(username).toHaveValue("octocat");
  expect(state.writes).toEqual([]);
  await username.fill("crab-cat");
  await page.getByRole("button", { name: "Create profile" }).click();
  await expect(page.getByRole("status")).toHaveText("Profile created.");
  await page.reload();
  await expect(username).toHaveValue("crab-cat");
  await username.fill("renamed-cat");
  await page.getByRole("button", { name: "Update profile" }).click();
  await expect(page.getByRole("status")).toHaveText("Profile updated.");
  await page.reload();
  await expect(username).toHaveValue("renamed-cat");
});

test("review availability is reachable from account settings and persists on mobile", async ({
  page,
}) => {
  await fixture(page);
  const until = Date.now() + 3_600_000;
  let value = {
    version: 0,
    busy: false,
    expires_at_ms: null as number | null,
  };
  await page.route("**/api/profile/review-availability", async (route) => {
    const request = route.request();
    if (request.method() === "PUT") {
      expect(request.headers()["x-csrf-token"]).toBe("csrf");
      expect(request.postDataJSON()).toEqual({
        version: 0,
        choice: "one_hour",
      });
      value = { version: 1, busy: true, expires_at_ms: until };
    }
    return route.fulfill({ json: value });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/-/profile");
  await page.getByRole("link", { name: "Review availability" }).click();
  const status = page.getByLabel("Set status");
  await chooseSelectOption(status, "one_hour");
  await page.getByRole("button", { name: "Save availability" }).click();
  await expect(page.getByRole("status")).toContainText(
    "Review availability saved.",
  );
  await page.reload();
  await expect(page.getByText("Current status Busy")).toBeVisible();
  await expect(page.locator("time")).toHaveAttribute(
    "datetime",
    new Date(until).toISOString(),
  );
  await expectNoAccessibilityViolations(page);
});

test("the session check shows progress until the signed-in app replaces it", async ({
  page,
}) => {
  await fixture(page);
  let release = () => {};
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/session", async (route) => {
    await pending;
    return route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "csrf",
        user: { issuer: "fixture", subject: "alice", name: "Alice" },
      },
    });
  });
  try {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/-/profile");
    const checking = page.getByText("Checking your session…", { exact: true });
    await expect(checking).toBeVisible();
    release();
    await expect(
      page.getByRole("button", { name: "Open user menu", exact: true }),
    ).toBeVisible();
    await expect(page.getByLabel("Username", { exact: true })).toBeVisible();
    await expect(checking).toHaveCount(0);
  } finally {
    release();
  }
});

test("shared form tokens align controls, preserve contrast in both themes and follow user font scaling", async ({
  page,
}) => {
  await fixture(page);
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/-/profile");
  const username = page.getByLabel("Username", { exact: true });
  const name = page.getByLabel("Display name", { exact: true });
  const submit = page.getByRole("button", {
    name: "Create profile",
    exact: true,
  });
  await expect(username).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Public profile", exact: true }),
  ).toHaveCSS("margin-bottom", "12px");
  await expect(page.locator(".account-settings")).toHaveCSS(
    "padding-left",
    "24px",
  );

  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    const background = await page
      .locator("body")
      .evaluate((node) => getComputedStyle(node).backgroundColor);
    await expect(page.locator('meta[name="theme-color"]')).toHaveAttribute(
      "content",
      background,
    );
    const control = await username.evaluate((node) => ({
      border: getComputedStyle(node).borderTopColor,
      background: getComputedStyle(document.body).backgroundColor,
      font: getComputedStyle(node).fontSize,
    }));
    expect(
      contrastRatio(control.border, control.background),
    ).toBeGreaterThanOrEqual(3);
    expect(control.font).toBe("14px");
    const radii = await Promise.all(
      [username, name, submit].map((control) =>
        control.evaluate((node) => getComputedStyle(node).borderTopLeftRadius),
      ),
    );
    expect(new Set(radii).size).toBe(1);
    await expectNoAccessibilityViolations(page);
  }
  const bounds = await Promise.all([
    username.boundingBox(),
    name.boundingBox(),
    submit.boundingBox(),
  ]);
  expect(new Set(bounds.map((rect) => rect!.x)).size).toBe(1);
  expect(new Set(bounds.map((rect) => rect!.height)).size).toBe(1);

  await page.evaluate(() => {
    document.documentElement.style.fontSize = "20px";
  });
  await expect(username).toHaveCSS("font-size", "17.5px");
  await page.evaluate(() => {
    document.documentElement.style.removeProperty("font-size");
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator(".account-settings")).toHaveCSS(
    "padding-left",
    "16px",
  );
  await expect(username).toHaveCSS("font-size", "16px");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
  await expectNoAccessibilityViolations(page);
});

test("profile enrollment retains a lost reply, reloads native identity and opens its stable profile route", async ({
  page,
}) => {
  const state = await fixture(page);
  state.loseReply = true;
  await page.goto("/?powerbar=1");
  await page
    .getByRole("button", { name: "Open user menu", exact: true })
    .click();
  await page
    .getByRole("menuitem", { name: "Your profile", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Public profile", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("menuitem", { name: "Your profile", exact: true }),
  ).toHaveCount(0);
  expect(
    state.reads.every((url) => !new URL(url).searchParams.has("owner")),
  ).toBe(true);
  await page.getByLabel("Username", { exact: true }).fill("alice");
  await page.getByLabel("Display name", { exact: true }).fill("阿丽絲 🦀");
  await expectNoAccessibilityViolations(page);
  await page
    .getByRole("button", { name: "Create profile", exact: true })
    .click();
  await expect(page.getByRole("alert")).toContainText("response was lost");
  await expect(page.getByLabel("Username", { exact: true })).toHaveValue(
    "alice",
  );
  await page
    .getByRole("button", { name: "Create profile", exact: true })
    .click();
  await expect(page.getByRole("status")).toHaveText("Profile created.");
  expect(state.writes[0]).toEqual(state.writes[1]);
  await page.reload();
  await expect(page.getByLabel("Display name", { exact: true })).toHaveValue(
    "阿丽絲 🦀",
  );
  await page.getByLabel("Username", { exact: true }).fill("alice-renamed");
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(page.getByRole("status")).toHaveText("Profile updated.");
  await selectDarkTheme(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await expectNoAccessibilityViolations(page);
  await page.getByRole("link", { name: "View profile", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/-/users/${id}\\?powerbar=1$`));
  await expect(
    page.getByRole("heading", { name: "阿丽絲 🦀", exact: true }),
  ).toBeVisible();
  await expect(page.getByText("@alice-renamed", { exact: true })).toBeVisible();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
});

test("profile conflicts keep the draft until a saved version is explicitly chosen", async ({
  page,
}) => {
  const state = await fixture(page);
  state.profile = {
    id,
    handle: "alice",
    name: "Alice",
    version: 1,
    created_at_ms: 1700000000000,
    updated_at_ms: 1700000000000,
  };
  await page.goto("/-/profile");
  await page.getByLabel("Display name", { exact: true }).fill("My draft");
  state.profile = { ...state.profile, name: "Newer saved name", version: 2 };
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  const conflict = page.getByRole("region", {
    name: "Review saved profile",
    exact: true,
  });
  await expect(conflict).toContainText("Newer saved name");
  await expect(page.getByLabel("Display name", { exact: true })).toHaveValue(
    "My draft",
  );
  await conflict
    .getByRole("button", { name: "Keep my draft", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(page.getByRole("status")).toHaveText("Profile updated.");
  expect(state.writes.at(-1)).toMatchObject({ version: 2, name: "My draft" });
  await page.getByLabel("Username", { exact: true }).fill("taken");
  await page
    .getByRole("button", { name: "Update profile", exact: true })
    .click();
  await expect(page.getByRole("alert")).toContainText(
    "username is already taken",
  );
  expect(state.profile.name).toBe("My draft");
  await expectNoAccessibilityViolations(page);
});

test("profile preparation errors can be retried without claiming an enrollment", async ({
  page,
}) => {
  const state = await fixture(page);
  state.ready = false;
  await page.goto("/-/profile");
  await expect(page.getByRole("alert")).toContainText("Profiles are not ready");
  await expect(
    page.getByRole("button", { name: "Create profile", exact: true }),
  ).toHaveCount(0);
  state.ready = true;
  await page.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Create profile", exact: true }),
  ).toBeVisible();
  expect(state.writes).toEqual([]);
});

test("account menu keeps sign-out failures recoverable and clears the session after success", async ({
  page,
}) => {
  await fixture(page);
  let authenticated = true;
  let fail = true;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated,
        mode: "oidc",
        csrf: authenticated ? "csrf" : null,
        user: authenticated
          ? { issuer: "fixture", subject: "alice", name: "Alice" }
          : null,
      },
    }),
  );
  await page.route("**/auth/logout", (route) => {
    expect(route.request().method()).toBe("POST");
    expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
    if (fail) return route.fulfill({ status: 403 });
    authenticated = false;
    return route.fulfill({ status: 204 });
  });
  await page.goto("/");
  const account = page.getByRole("button", {
    name: "Open user menu",
    exact: true,
  });
  await account.focus();
  await account.press("Enter");
  await expect(
    page.getByRole("menuitem", { name: "Your profile", exact: true }),
  ).toBeFocused();
  await expect(page.getByText("Signed in as", { exact: true })).toBeVisible();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Sign-out failed");
  await expect(account).toBeEnabled();
  fail = false;
  await page.setViewportSize({ width: 390, height: 844 });
  await selectDarkTheme(page);
  await account.click();
  await expectNoAccessibilityViolations(page);
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(
    page.getByRole("link", { name: "Continue to sign in", exact: true }),
  ).toBeVisible();
  await expect(account).toHaveCount(0);
});

test("local sessions retain profile access without presenting SSO sign-out or Git tokens", async ({
  page,
}) => {
  await fixture(page);
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: { authenticated: true, mode: "local", csrf: null, user: null },
    }),
  );
  await page.goto("/");
  await page
    .getByRole("button", { name: "Open user menu", exact: true })
    .click();
  await expect(page.getByText("Local session", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("menuitem", { name: "Sign out", exact: true }),
  ).toHaveCount(0);
  await expect(page.getByText("Git access", { exact: true })).toHaveCount(0);
  await page
    .getByRole("menuitem", { name: "Your profile", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Public profile", exact: true }),
  ).toBeVisible();
});

test("personal home page resolves /{handle}/ with popular repositories, contribution heatmap, and organizations", async ({
  page,
}) => {
  const actorId = "01900000-0000-7000-8000-000000000099";
  const orgId = "01900000-0000-7000-8000-0000000000aa";
  const now = Date.now();
  const profile: Profile = {
    id: actorId,
    handle: "forhappy",
    name: "Haiping Fu",
    version: 1,
    created_at_ms: now - 30 * 86_400_000,
    updated_at_ms: now - 86_400_000,
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "github",
          csrf: "csrf",
          user: {
            issuer: "https://github.com",
            subject: "42",
            name: "Haiping Fu",
          },
        },
      });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/organizations/by-handle/forhappy")
      return route.fulfill({ status: 404 });
    if (path === "/api/actors/by-handle/forhappy")
      return route.fulfill({ json: profile });
    if (path === "/api/profile") return route.fulfill({ json: { profile } });
    if (path === `/api/actors/${actorId}/repositories`)
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "01900000-0000-7000-8000-0000000000r1",
              owner: "forhappy",
              name: "crab",
              description: "Git for any file at any scale",
              visibility: "public",
              archived: false,
              fork: false,
              topics: ["rust", "git"],
              metadata_updated_at_ms: now - 3_600_000,
            },
          ],
          next: null,
        },
      });
    if (path === "/api/organizations")
      return route.fulfill({
        json: {
          items: [
            {
              kind: "member",
              role: "owner",
              organization: {
                id: orgId,
                handle: "crabbuild",
                name: "Crab Build",
                description: "",
                version: 1,
                created_at_ms: now,
                updated_at_ms: now,
              },
            },
          ],
          next: null,
        },
      });
    if (path === "/api/profile/review-availability")
      return route.fulfill({
        json: { version: 0, busy: false, expires_at_ms: null },
      });
    if (path === "/api/personal-work") {
      const kind = url.searchParams.get("kind");
      return route.fulfill({
        json: {
          items:
            kind === "pull"
              ? [
                  {
                    repository: { id: "r1", owner: "forhappy", name: "crab" },
                    kind: "pull",
                    number: 7,
                    title: "Add personal home page",
                    state: "merged",
                    draft: false,
                    created_at: now - 86_400_000,
                    updated_at: now - 86_400_000,
                    sort_value: 1,
                  },
                ]
              : [],
          next: null,
        },
      });
    }
    return route.fulfill({ json: { items: [], next: null } });
  });

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/forhappy/");
  await expect(
    page.getByRole("heading", { name: "Haiping Fu", exact: true }),
  ).toBeVisible();
  await expect(page.getByText("@forhappy", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Edit profile", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "crab", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("img", { name: /2 contributions in the last year/ }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Crab Build", exact: true }),
  ).toBeVisible();

  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    await expectNoAccessibilityViolations(page);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    390,
  );
  await expectNoAccessibilityViolations(page);
});

test("personal home page renders unclaimed GitHub handle and allows one-click profile claim", async ({
  page,
}) => {
  const actorId = "01900000-0000-7000-8000-000000000088";
  let claimed: Profile | null = null;
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "github",
          csrf: "csrf",
          user: {
            issuer: "https://github.com",
            subject: "42",
            name: "forhappy",
          },
        },
      });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/organizations/by-handle/forhappy")
      return route.fulfill({ status: 404 });
    if (path === "/api/actors/by-handle/forhappy")
      return claimed
        ? route.fulfill({ json: claimed })
        : route.fulfill({ status: 404 });
    if (path === "/api/profile") {
      if (request.method() === "POST") {
        const body = request.postDataJSON() as { handle: string; name: string };
        claimed = {
          id: actorId,
          handle: body.handle,
          name: body.name,
          version: 1,
          created_at_ms: Date.now(),
          updated_at_ms: Date.now(),
        };
        return route.fulfill({ status: 201, json: claimed });
      }
      return route.fulfill({
        json: {
          profile: claimed,
          suggested_handle: claimed ? undefined : "forhappy",
        },
      });
    }
    if (
      path === "/api/repos/personal" ||
      path === `/api/actors/${actorId}/repositories`
    )
      return route.fulfill({ json: { repositories: [], next: null } });
    if (path === "/api/profile/review-availability")
      return route.fulfill({
        json: { version: 0, busy: false, expires_at_ms: null },
      });
    return route.fulfill({ json: { items: [], next: null } });
  });

  await page.goto("/forhappy/");
  await expect(page.getByText("@forhappy", { exact: true })).toBeVisible();
  const claim = page.getByRole("button", {
    name: "Claim @forhappy",
    exact: true,
  });
  await expect(claim).toBeVisible();
  await claim.click();
  await expect(
    page.getByRole("link", { name: "Edit profile", exact: true }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("personal repository header links owner handle to personal home page", async ({
  page,
}) => {
  const actorId = "01900000-0000-7000-8000-000000000088";
  const repoId = "01900000-0000-7000-8000-000000000099";
  const oid = "a".repeat(40);
  const now = Date.now();
  const profile: Profile = {
    id: actorId,
    handle: "forhappy",
    name: "Haiping Fu",
    version: 1,
    created_at_ms: now,
    updated_at_ms: now,
  };
  const repository = {
    id: repoId,
    owner: "forhappy",
    name: "infino",
    description: "",
    visibility: "private",
    access: "write",
    can_admin: true,
    archive_version: 0,
    archived: false,
    protection_version: 0,
    protected_branches: [],
  };

  await page.route("**/api/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "github",
          csrf: "csrf",
          user: {
            issuer: "https://github.com",
            subject: "42",
            name: "forhappy",
          },
        },
      });
    if (path === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (path === "/api/repos")
      return route.fulfill({ json: { repositories: [repository] } });
    if (path === "/api/organizations/by-handle/forhappy")
      return route.fulfill({ status: 404 });
    if (path === "/api/actors/by-handle/forhappy")
      return route.fulfill({ json: profile });
    if (path === "/api/profile") return route.fulfill({ json: { profile } });
    if (path === `/api/actors/${actorId}/repositories`)
      return route.fulfill({
        json: { repositories: [], next: null },
      });
    if (path === "/api/repos/forhappy/infino/refs")
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid },
          unborn_head: null,
          refs: [{ name: "refs/heads/main", oid }],
          generation: 1,
        },
      });
    if (path === "/api/repos/forhappy/infino/tree")
      return route.fulfill({
        json: {
          items: [],
          next: null,
          commit: oid,
          directory_oid: oid,
          generation: 1,
        },
      });
    if (path === "/api/repos/forhappy/infino/tree-attribution")
      return route.fulfill({
        json: {
          state: "ready",
          items: [],
          commit: oid,
          directory_oid: oid,
          generation: 1,
        },
      });
    if (path === "/api/repos/forhappy/infino/commit")
      return route.fulfill({
        json: {
          oid,
          tree: oid,
          parents: [],
          author: "Haiping Fu",
          author_seconds: 1_710_000_000,
          message: "Initial commit",
        },
      });
    if (path === "/api/repos/forhappy/infino/pulls/recent-pushes")
      return route.fulfill({
        json: { base_ref: "refs/heads/main", items: [] },
      });
    if (path === "/api/repos/forhappy/infino/releases")
      return route.fulfill({ json: { items: [], next: null } });
    if (path === "/api/profile/review-availability")
      return route.fulfill({
        json: { version: 0, busy: false, expires_at_ms: null },
      });
    if (path === "/api/organizations")
      return route.fulfill({ json: { items: [], next: null } });
    return route.fulfill({ json: { items: [], next: null } });
  });

  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/forhappy/infino");
  const header = page.getByRole("banner");
  const ownerLink = header.getByRole("link", {
    name: "forhappy",
    exact: true,
  });
  const repoLink = header.getByRole("link", { name: "infino", exact: true });
  await expect(ownerLink).toHaveAttribute("href", "/forhappy");
  await expect(repoLink).toHaveAttribute("href", `/forhappy/infino`);
  await expect(header.getByText("Private", { exact: true })).toBeVisible();
  expect(
    await ownerLink.evaluate(
      (element) => element.scrollWidth <= element.clientWidth,
    ),
  ).toBe(true);

  await ownerLink.click();
  await expect(page).toHaveURL(/\/forhappy\/?$/);
  await expect(
    page.getByRole("heading", { name: "Haiping Fu", exact: true }),
  ).toBeVisible();
});

test("native Actions photo preview saves square pixels and removes them after reload", async ({
  page,
}) => {
  const state = await fixture(page);
  state.profile = {
    id,
    handle: "alice",
    name: "Alice",
    version: 1,
    created_at_ms: 1,
    updated_at_ms: 1,
  };
  let rgb: string | null = null;
  await page.route("**/api/profile/photo", (route) => {
    if (route.request().method() === "PUT") {
      expect(route.request().headers()["x-csrf-token"]).toBe("csrf");
      rgb = route.request().postDataJSON().rgb;
    }
    return route.fulfill({ json: { rgb } });
  });
  await page.goto("/-/profile");
  const open = page.getByRole("button", { name: "Edit Actions photo" });
  await open.click();
  const dialog = page.getByRole("dialog", { name: "Actions photo" });
  const file = dialog.getByLabel("Choose Actions photo");
  await file.setInputFiles({
    name: "unsafe.svg",
    mimeType: "image/svg+xml",
    buffer: Buffer.from("<svg/>"),
  });
  await expect(dialog.getByRole("alert")).toContainText("Choose a PNG");
  const png = await page.evaluate(() => {
    const c = document.createElement("canvas");
    c.width = 80;
    c.height = 40;
    const ctx = c.getContext("2d")!;
    ctx.fillStyle = "#123456";
    ctx.fillRect(20, 0, 40, 40);
    return c.toDataURL().split(",")[1];
  });
  await file.setInputFiles({
    name: "photo.png",
    mimeType: "image/png",
    buffer: Buffer.from(png, "base64"),
  });
  await expect(dialog.getByRole("img")).toBeVisible();
  expect(rgb).toBeNull();
  await dialog.getByRole("button", { name: "Save photo" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Photo saved.");
  expect(rgb).toBe("EjRW".repeat(1600));
  await page.reload();
  await open.click();
  await expect(dialog.getByRole("img")).toBeVisible();
  await dialog.getByRole("button", { name: "Remove photo" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Photo removed.");
  await expect(dialog.getByRole("img")).toHaveCount(0);
  expect(rgb).toBeNull();
});
