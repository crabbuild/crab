import { expect, test, type Page, type Route } from "@playwright/test";
import type {
  TenantSsoRequest,
  TenantSsoRevoke,
  TenantSsoStatus,
} from "../../src/lib/contracts";
import { expectNoAccessibilityViolations } from "./accessibility";

const account = "01900000-0000-7000-8000-000000000001";
const tenant = "01900000-0000-7000-8000-000000000101";
const secondTenant = "01900000-0000-7000-8000-000000000102";
const binding = "01900000-0000-7000-8000-000000000201";
const request = "01900000-0000-7000-8000-000000000301";
const authorization = "01900000-0000-7000-8000-000000000401";
const cursor = "01900000-0000-7000-8000-000000000501";
const root = `/api/tenants/${tenant}/sso`;
const url = `/-/settings/account?tenant=${tenant}`;
const expires = () => Math.floor(Date.now() / 1000) + 3600;
function session(csrf = "first-parent", id = account) {
  return {
    authenticated: true,
    mode: "account",
    account: id,
    csrf,
    user: {
      issuer: "https://github.com",
      subject: "4242",
      name: "Signed-in account",
    },
  };
}
function choice(name = "Work identity") {
  return {
    id: binding,
    connection: "01900000-0000-7000-8000-000000000601",
    name,
    protocol: "oidc",
  };
}
function current() {
  return {
    authorization: {
      authorization,
      request_id: request,
      revocation_revision: 7,
      revision: 3,
      expires_at: expires(),
    },
  };
}
function recorded(): TenantSsoStatus {
  return {
    state: "recorded",
    authorization,
    revision: 3,
    revocation_revision: 7,
    expires_at: expires(),
    revoked: false,
    current: true,
  };
}
async function base(page: Page, readSession: () => object = session) {
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/session")
      return route.fulfill({ json: readSession() });
    if (pathname === "/api/notifications/unread")
      return route.fulfill({ json: { unread: false } });
    if (pathname === "/api/repos")
      return route.fulfill({ json: { repositories: [] } });
    if (pathname === "/api/account/identities")
      return route.fulfill({ json: { items: [], next: null } });
    if (/\/sso\/session$/.test(pathname))
      return route.fulfill({ json: { authorization: null } });
    if (/\/sso\/connections$/.test(pathname))
      return route.fulfill({ json: { items: [choice()], next: null } });
    return route.fulfill({ status: 404, json: {} });
  });
}
async function choose(page: Page, name = "Work identity") {
  await page
    .getByRole("combobox", { name: "Organization sign-in method" })
    .click();
  await page.getByRole("option", { name, exact: true }).click();
}

test("only an explicit valid account scope performs organization reads", async ({
  page,
}) => {
  let local = false;
  await base(page, () =>
    local
      ? {
          authenticated: true,
          mode: "local",
          account: null,
          csrf: null,
          user: null,
        }
      : session(),
  );
  let calls = 0;
  await page.route("**/api/tenants/**", (route) => {
    calls++;
    return route.fulfill({ status: 500 });
  });
  await page.goto("/-/settings/account");
  await expect(
    page.getByRole("heading", { name: "Account", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Organization sign-in", exact: true }),
  ).toHaveCount(0);
  await page.goto("/-/settings/account?tenant=invalid&tenant_sso=invalid");
  await expect(
    page.getByText(
      "This organization confirmation link is incomplete or invalid. Ask your administrator for a new link.",
    ),
  ).toBeVisible();
  local = true;
  await page.goto(url);
  await expect(
    page.getByText(
      "Local installation access does not use organization sign-in confirmation.",
    ),
  ).toBeVisible();
  expect(calls).toBe(0);
});

test("empty scanned pages remain pageable and only an explicit approved method starts a handoff", async ({
  page,
}, testInfo) => {
  await base(page);
  await page.route(`**${root}/connections*`, (route) =>
    route.fulfill({
      json: new URL(route.request().url()).searchParams.has("after")
        ? { items: [choice()], next: null }
        : { items: [], next: cursor },
    }),
  );
  await page.route(`**${root}/requests`, (route) => {
    const input = route.request().postDataJSON() as TenantSsoRequest;
    expect(Object.keys(input).sort()).toEqual(["binding", "request_id"]);
    expect(input.binding).toBe(binding);
    expect(route.request().headers()["x-csrf-token"]).toBe("first-parent");
    return route.fulfill({
      json: {
        request_id: input.request_id,
        authorization_url: new URL("/provider-handoff", route.request().url())
          .href,
        expires_at: expires(),
      },
    });
  });
  await page.route("**/provider-handoff", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<h1>Organization provider handoff</h1>",
    }),
  );
  await page.goto(url);
  await expect(
    page.getByRole("button", {
      name: "Confirm organization sign-in",
      exact: true,
    }),
  ).toBeDisabled();
  await page
    .getByRole("button", { name: "Load more organization methods" })
    .click();
  await choose(page);
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(
    page.getByRole("heading", { name: "Organization sign-in", exact: true }),
  ).toBeVisible();
  await page.screenshot({
    path: testInfo.outputPath("organization-confirmation-mobile.png"),
    fullPage: true,
  });
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    ),
  ).toBe(true);
  await page
    .getByRole("button", { name: "Confirm organization sign-in", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Organization provider handoff" }),
  ).toBeVisible();
});

test("lost start retries the identical request and rejects an invalid returned destination", async ({
  page,
}) => {
  await base(page);
  const inputs: TenantSsoRequest[] = [];
  await page.route(`**${root}/requests`, (route) => {
    const input = route.request().postDataJSON() as TenantSsoRequest;
    inputs.push(input);
    if (inputs.length === 1) return route.abort("failed");
    return route.fulfill({
      json: {
        request_id: input.request_id,
        authorization_url: "javascript:alert(1)",
        expires_at: expires(),
      },
    });
  });
  await page.goto(url);
  await choose(page);
  await page
    .getByRole("button", { name: "Confirm organization sign-in", exact: true })
    .click();
  await expect(
    page.getByText(
      "The response was lost. Retry this submission to recover a possible completed write.",
    ),
  ).toBeVisible();
  await expect(
    page.getByRole("combobox", { name: "Organization sign-in method" }),
  ).toBeDisabled();
  await page
    .getByRole("button", {
      name: "Retry organization confirmation",
      exact: true,
    })
    .click();
  await expect(
    page.getByText(
      "The server returned an invalid confirmation destination. Retry the same request or contact your administrator.",
    ),
  ).toBeVisible();
  expect(inputs).toHaveLength(2);
  expect(inputs[1]).toEqual(inputs[0]);
  await expect(page).toHaveURL(new RegExp(`tenant=${tenant}`));
});

test("a recorded pointer and query locator do not imply usable confirmation", async ({
  page,
}) => {
  await base(page);
  await page.route(`**${root}/requests/${request}`, (route) =>
    route.fulfill({ json: recorded() }),
  );
  await page.goto(`${url}&tenant_sso=${request}`);
  await expect(
    page.getByText(
      "This request was recorded. Current-session availability is checked separately above.",
    ),
  ).toBeVisible();
  await expect(
    page.getByText(
      "No current organization confirmation for this browser session.",
    ),
  ).toBeVisible();
  await expect(
    page.getByText("Confirmation available for this browser session", {
      exact: true,
    }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", {
      name: "Remove recorded confirmation",
      exact: true,
    }),
  ).toBeVisible();
});

test("only a committing request offers exact completion recovery then refetches usable session", async ({
  page,
}) => {
  await base(page);
  let usable = false;
  let resumes = 0;
  await page.route(`**${root}/session`, (route) =>
    route.fulfill({ json: usable ? current() : { authorization: null } }),
  );
  await page.route(`**${root}/requests/${request}`, (route) => {
    if (route.request().method() === "POST") {
      resumes++;
      expect(route.request().postDataJSON()).toEqual({});
      usable = true;
      return route.fulfill({ json: recorded() });
    }
    return route.fulfill({
      json: { state: "committing", expires_at: expires() },
    });
  });
  await page.goto(`${url}&tenant_sso=${request}`);
  await page
    .getByRole("button", { name: "Retry completion", exact: true })
    .click();
  await expect(
    page.getByText("Confirmation available for this browser session", {
      exact: true,
    }),
  ).toBeVisible();
  expect(resumes).toBe(1);
});

test("current proof removal uses actual request and revision and preserves a 512-character uncertain intent", async ({
  page,
}) => {
  await base(page);
  let removed = false;
  await page.route(`**${root}/session`, (route) =>
    route.fulfill({ json: removed ? { authorization: null } : current() }),
  );
  const inputs: TenantSsoRevoke[] = [];
  await page.route(
    `**${root}/authorizations/${authorization}/revoke`,
    (route) => {
      const input = route.request().postDataJSON() as TenantSsoRevoke;
      inputs.push(input);
      expect(input.request_id).toBe(request);
      expect(input.revocation_revision).toBe(7);
      if (inputs.length === 1) return route.abort("failed");
      removed = true;
      return route.fulfill({
        json: { authorization, revocation_revision: 8, revoked: true },
      });
    },
  );
  await page.goto(url);
  const form = page.getByRole("form", { name: "Remove current confirmation" });
  await form.getByLabel("Removal reason").fill("🦀".repeat(512));
  await form
    .getByRole("button", { name: "Remove current confirmation", exact: true })
    .click();
  await expect(
    form.getByText(
      "The response was lost. Retry this submission to recover a possible completed write.",
    ),
  ).toBeVisible();
  await form
    .getByRole("button", { name: "Retry removal", exact: true })
    .click();
  await expect(
    page.getByText(
      "No current organization confirmation for this browser session.",
    ),
  ).toBeVisible();
  expect(inputs).toHaveLength(2);
  expect(inputs[1]).toEqual(inputs[0]);
  expect(Array.from(inputs[0].reason)).toHaveLength(512);
});

for (const transition of ["account", "parent"] as const) {
  test(`${transition} change cannot adopt a previous owner's delayed private method list`, async ({
    page,
  }) => {
    let version = 0;
    await base(page, () =>
      session(
        version ? "next-parent" : "first-parent",
        transition === "account" && version
          ? "01900000-0000-7000-8000-000000000002"
          : account,
      ),
    );
    const first: Route[] = [];
    await page.route(`**${root}/connections`, (route) => {
      if (!version) {
        first.push(route);
        return;
      }
      return route.fulfill({
        json: { items: [choice("New parent method")], next: null },
      });
    });
    await page.goto(url);
    await expect.poll(() => first.length).toBeGreaterThan(0);
    version = 1;
    await page.evaluate(() =>
      window.dispatchEvent(new Event("crab-session-expired")),
    );
    await expect(
      page.getByRole("combobox", { name: "Organization sign-in method" }),
    ).toBeVisible();
    await Promise.all(
      first.map((route) =>
        route.fulfill({
          json: { items: [choice("Previous private method")], next: null },
        }),
      ),
    );
    await choose(page, "New parent method");
    await expect(
      page.getByText("Previous private method", { exact: true }),
    ).toHaveCount(0);
  });
}

test("Tenant change suppresses obsolete start navigation and clears captured controls", async ({
  page,
}) => {
  await base(page);
  const pending: Route[] = [];
  await page.route(`**${root}/requests`, (route) => {
    pending.push(route);
  });
  await page.goto(url);
  await choose(page);
  await page
    .getByRole("button", { name: "Confirm organization sign-in", exact: true })
    .click();
  await expect.poll(() => pending.length).toBe(1);
  await page.evaluate((next) => {
    window.history.pushState(null, "", `/-/settings/account?tenant=${next}`);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, secondTenant);
  await expect(
    page.getByText(`Organization ID: ${secondTenant}`),
  ).toBeVisible();
  const input = pending[0].request().postDataJSON() as TenantSsoRequest;
  await pending[0].fulfill({
    json: {
      request_id: input.request_id,
      authorization_url: "https://old-provider.invalid/authorize",
      expires_at: expires(),
    },
  });
  await expect(
    page.getByRole("button", {
      name: "Confirm organization sign-in",
      exact: true,
    }),
  ).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`tenant=${secondTenant}`));
});

test("definite denial and authority outage stay visible without inventing anonymous or usable state", async ({
  page,
}) => {
  await base(page);
  await page.route(`**${root}/session`, (route) =>
    route.fulfill({
      status: 503,
      json: {
        error: {
          code: "identity_authority_unavailable",
          message: "Identity authority is temporarily unavailable.",
        },
      },
    }),
  );
  await page.route(`**${root}/connections`, (route) =>
    route.fulfill({
      status: 403,
      json: {
        error: {
          code: "tenant_access_denied",
          message: "This account cannot access this tenant.",
        },
      },
    }),
  );
  await page.goto(url);
  await expect(
    page.getByText("Identity authority is temporarily unavailable."),
  ).toBeVisible();
  await expect(
    page.getByText("This account cannot access this tenant."),
  ).toBeVisible();
  await expect(
    page.getByText("Confirmation available for this browser session", {
      exact: true,
    }),
  ).toHaveCount(0);
  await expect(
    page.getByText(
      "No current organization confirmation for this browser session.",
    ),
  ).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Open user menu", exact: true }),
  ).toBeVisible();
});

for (const status of [
  { state: "not_found" },
  { state: "awaiting_provider", expires_at: expires() },
  { state: "verifying", expires_at: expires() },
  { state: "expired" },
  { state: "failed" },
] satisfies TenantSsoStatus[]) {
  test(`${status.state} offers refresh without a committing mutation or usable-state claim`, async ({
    page,
  }) => {
    await base(page);
    let writes = 0;
    await page.route(`**${root}/requests/${request}`, (route) => {
      if (route.request().method() !== "GET") writes++;
      return route.fulfill({ json: status });
    });
    await page.goto(`${url}&tenant_sso=${request}`);
    await expect(
      page.getByRole("button", { name: "Refresh request status", exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Retry completion", exact: true }),
    ).toHaveCount(0);
    await expect(
      page.getByText("Confirmation available for this browser session", {
        exact: true,
      }),
    ).toHaveCount(0);
    await page
      .getByRole("button", { name: "Refresh request status", exact: true })
      .click();
    expect(writes).toBe(0);
  });
}
